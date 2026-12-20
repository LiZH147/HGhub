//! Shared HTTP/2-capable client pool and policy-enforcing DNS cache.
//!
//! All plugins share underlying TCP/TLS/HTTP2 connections per `(proxy_generation, strict)`
//! without sharing cookies: reqwest's built-in cookie store stays disabled, while each
//! plugin's `Network` injects and receives cookies from its own isolated jar.
use crate::{network_policy, PluginError, Result};
use once_cell::sync::Lazy;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

const DNS_TTL: Duration = Duration::from_secs(60);
const DNS_MAX_ENTRIES: usize = 512;

type DnsKey = (u64, String, bool);
static DNS_CACHE: Lazy<Mutex<HashMap<DnsKey, (Instant, Vec<IpAddr>)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

static SHARED_CLIENTS: Lazy<Mutex<HashMap<(u64, bool), reqwest::Client>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// Reference-counted set of origin hostnames currently executing requests after
/// passing `validate_target`. Lets `PolicyDnsResolver` distinguish untrusted origin
/// lookups from OS-discovered fixed system proxies (Windows/macOS) without relaxing
/// origin DNS pinning.
static ACTIVE_ORIGINS: Lazy<Mutex<HashMap<String, usize>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

pub(crate) struct ActiveOriginGuard(Option<String>);

impl ActiveOriginGuard {
    fn enter(host: Option<String>) -> Self {
        if let Some(ref h) = host {
            let mut map = ACTIVE_ORIGINS.lock().unwrap_or_else(|e| e.into_inner());
            *map.entry(h.clone()).or_insert(0) += 1;
        }
        Self(host)
    }
}

impl Drop for ActiveOriginGuard {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            let mut map = ACTIVE_ORIGINS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(count) = map.get_mut(&h) {
                if *count <= 1 {
                    map.remove(&h);
                } else {
                    *count -= 1;
                }
            }
        }
    }
}

fn is_active_origin(host: &str) -> bool {
    ACTIVE_ORIGINS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(host)
}

#[derive(Debug)]
struct PolicyError(String);

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for PolicyError {}

async fn resolve_host_cached(host: &str, strict: bool, gen: u64) -> std::result::Result<Vec<IpAddr>, String> {
    let key = (gen, host.to_string(), strict);
    {
        let mut cache = DNS_CACHE.lock().unwrap();
        if let Some((at, ips)) = cache.get(&key) {
            if at.elapsed() < DNS_TTL && !ips.is_empty() {
                return Ok(ips.clone());
            }
            cache.remove(&key);
        }
    }
    let resolved = network_policy::resolve_host(host, 0, strict).await?;
    let ips: Vec<IpAddr> = resolved.iter().map(SocketAddr::ip).collect();
    {
        let mut cache = DNS_CACHE.lock().unwrap();
        cache.retain(|(g, _, _), (at, _)| *g == gen && at.elapsed() < DNS_TTL);
        if cache.len() >= DNS_MAX_ENTRIES {
            if let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(key, (Instant::now(), ips.clone()));
    }
    Ok(ips)
}

/// Validate and warm DNS cache for an untrusted origin URL on every request/redirect hop.
/// Preserves upstream v0.0.8 SSRF parity across direct and proxy routes: direct hops pin
/// to the validated `DNS_CACHE` IPs via `PolicyDnsResolver`, while HTTP CONNECT / `socks5h`
/// proxies follow the same user-configured proxy trust boundary as upstream `reqwest::Proxy`.
pub(crate) async fn validate_target(
    target: &Url,
    strict: bool,
    cancel: &CancellationToken,
) -> Result<ActiveOriginGuard> {
    let _port = target
        .port_or_known_default()
        .ok_or_else(|| PluginError::new("NETWORK", "目标端口无效"))?;
    match target.host() {
        Some(Host::Ipv4(ip)) => {
            if strict {
                network_policy::check_ip(IpAddr::V4(ip))
                    .map_err(|e| PluginError::new("NETWORK", e))?;
            }
            Ok(ActiveOriginGuard::enter(None))
        }
        Some(Host::Ipv6(ip)) => {
            if strict {
                network_policy::check_ip(IpAddr::V6(ip))
                    .map_err(|e| PluginError::new("NETWORK", e))?;
            }
            Ok(ActiveOriginGuard::enter(None))
        }
        Some(Host::Domain(domain)) => {
            let host = domain.to_ascii_lowercase();
            let gen = crate::proxy::generation();
            tokio::select! {
                _ = cancel.cancelled() => Err(PluginError::cancelled()),
                res = resolve_host_cached(&host, strict, gen) => {
                    res.map(|_| ActiveOriginGuard::enter(Some(host)))
                        .map_err(|e| PluginError::new("NETWORK", e))
                }
            }
        }
        None => Err(PluginError::new("NETWORK", "目标缺少主机名")),
    }
}

struct PolicyDnsResolver {
    strict: bool,
    proxy_hosts: HashSet<String>,
    allow_system_proxy_dns: bool,
}

impl PolicyDnsResolver {
    fn strict_for_host(&self, host: &str) -> bool {
        if !self.strict {
            return false;
        }
        if self.proxy_hosts.contains(host) {
            return false;
        }
        // In `Mode::System`, reqwest may route through an OS-configured fixed proxy
        // (Windows/macOS) whose hostname is not visible in environment variables.
        // Because every untrusted origin passes `validate_target` first and registers
        // in `ACTIVE_ORIGINS`, any host resolved here that is NOT an active origin can
        // only be the system proxy host itself.
        if self.allow_system_proxy_dns && !is_active_origin(host) {
            return false;
        }
        true
    }
}

impl Resolve for PolicyDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_ascii_lowercase();
        let strict = self.strict_for_host(&host);
        let gen = crate::proxy::generation();
        Box::pin(async move {
            let ips = resolve_host_cached(&host, strict, gen)
                .await
                .map_err(|e| Box::new(PolicyError(e)) as Box<dyn std::error::Error + Send + Sync>)?;
            let iter = ips.into_iter().map(|ip| SocketAddr::new(ip, 0));
            Ok(Box::new(iter) as Addrs)
        })
    }
}

/// Return a shared HTTP/2-enabled client bound to the current proxy generation and
/// SSRF policy mode. Never holds a lock across network I/O or DNS resolution.
pub(crate) fn shared_client(strict: bool) -> Result<reqwest::Client> {
    let gen = crate::proxy::generation();
    let key = (gen, strict);
    {
        let clients = SHARED_CLIENTS.lock().unwrap();
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
    }
    let config = crate::proxy::snapshot();
    let proxy_hosts = crate::proxy::configured_proxy_hosts(&config);
    let allow_system_proxy_dns = config.mode == crate::proxy::Mode::System;
    let disable_h2 = std::env::var("HGHUB_DISABLE_HTTP2")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"));
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(180))
        .pool_max_idle_per_host(16)
        .tcp_nodelay(true)
        .user_agent("HGhub/HPP-dev")
        .dns_resolver(Arc::new(PolicyDnsResolver {
            strict,
            proxy_hosts,
            allow_system_proxy_dns,
        }));
    builder = if disable_h2 {
        builder.http1_only()
    } else {
        builder
            .http2_adaptive_window(true)
            .http2_keep_alive_interval(Some(Duration::from_secs(30)))
            .http2_keep_alive_while_idle(true)
    };
    let client = crate::proxy::configure(builder, &config)
        .map_err(|e| PluginError::new("NETWORK", e))?
        .build()
        .map_err(|_| PluginError::new("NETWORK", "无法创建 HTTP 客户端"))?;
    let mut clients = SHARED_CLIENTS.lock().unwrap();
    clients.retain(|(g, _), _| *g == gen);
    let entry = clients.entry(key).or_insert_with(|| client.clone());
    Ok(entry.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_client_reuses_same_pool_for_same_policy() {
        let a = shared_client(false).unwrap();
        let b = shared_client(false).unwrap();
        let _ = (a, b);
        assert!(SHARED_CLIENTS.lock().unwrap().contains_key(&(crate::proxy::generation(), false)));
    }

    #[tokio::test]
    async fn validate_target_blocks_private_origins_and_proxy_hosts_are_exempt_in_resolver() {
        let cancel = CancellationToken::new();
        let err = validate_target(&Url::parse("http://127.0.0.1/secret").unwrap(), true, &cancel)
            .await
            .err()
            .unwrap();
        assert_eq!(err.code, "NETWORK");
        let err_meta =
            validate_target(&Url::parse("http://169.254.169.254/latest").unwrap(), true, &cancel)
                .await
                .err()
                .unwrap();
        assert_eq!(err_meta.code, "NETWORK");

        let cfg = crate::proxy::Config::for_test("custom", "http://proxy.lan:8080").unwrap();
        let hosts = crate::proxy::configured_proxy_hosts(&cfg);
        assert!(hosts.contains("proxy.lan"));

        // OS fixed system proxy host (not in ACTIVE_ORIGINS) resolves in Mode::System,
        // while any active origin host stays strictly pinned.
        let resolver = PolicyDnsResolver {
            strict: true,
            proxy_hosts: HashSet::new(),
            allow_system_proxy_dns: true,
        };
        let _guard = ActiveOriginGuard::enter(Some("origin.example".into()));
        assert!(resolver.strict_for_host("origin.example"));
        assert!(!resolver.strict_for_host("system-proxy.lan"));

        let direct_resolver = PolicyDnsResolver {
            strict: true,
            proxy_hosts: HashSet::new(),
            allow_system_proxy_dns: false,
        };
        assert!(direct_resolver.strict_for_host("system-proxy.lan"));

        // Verify actual Resolve::resolve exempts configured localhost proxy under strict=true
        // while still rejecting untrusted localhost origin resolution.
        let localhost_proxy_resolver = PolicyDnsResolver {
            strict: true,
            proxy_hosts: HashSet::from(["localhost".to_string()]),
            allow_system_proxy_dns: false,
        };
        let resolved: Vec<SocketAddr> = localhost_proxy_resolver
            .resolve("localhost".parse::<Name>().unwrap())
            .await
            .expect("configured localhost proxy must resolve even in strict mode")
            .collect();
        assert!(!resolved.is_empty());

        // End-to-end strict=true client routing through a live loopback HTTP proxy.
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = proxy_listener.local_addr().unwrap().port();
        let proxy_router = axum::Router::new().fallback(axum::routing::any(|| async {
            axum::response::Response::builder()
                .status(200)
                .body(axum::body::Body::from("proxied-ok"))
                .unwrap()
        }));
        let proxy_task =
            tokio::spawn(async move { axum::serve(proxy_listener, proxy_router).await.unwrap() });
        let client = reqwest::Client::builder()
            .dns_resolver(Arc::new(PolicyDnsResolver {
                strict: true,
                proxy_hosts: HashSet::from(["127.0.0.1".to_string(), "localhost".to_string()]),
                allow_system_proxy_dns: false,
            }))
            .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{proxy_port}")).unwrap())
            .build()
            .unwrap();
        let resp = client
            .get("http://origin.example/ping")
            .send()
            .await
            .expect("strict client must reach loopback proxy");
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.text().await.unwrap(), "proxied-ok");
        proxy_task.abort();
    }
}
