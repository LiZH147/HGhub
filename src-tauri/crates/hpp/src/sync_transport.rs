//! Built-in WebDAV transport for multi-device sync.
//!
//! Same record semantics as the sync plugin capability, executed by the host so a
//! user only fills a server address instead of installing a plugin.
use crate::network::{Network, Queue};
use crate::{PluginError, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const LOCK_TTL_MS: u64 = 10 * 60 * 1000;
const FILE_SUFFIX: &str = ".json";

fn default_kind() -> String {
    "builtin-webdav".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transport {
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            kind: default_kind(),
            endpoint: String::new(),
            root: "hghub-sync".into(),
            user: String::new(),
            password: String::new(),
        }
    }
}

impl Transport {
    pub fn load(path: &Path) -> Self {
        let mut transport = std::fs::read(path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Self>(&raw).ok())
            .unwrap_or_default();
        // Plugin transport was removed; old state files normalise to the built-in one.
        transport.kind = default_kind();
        transport
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        crate::store::atomic_write(path, &serde_json::to_vec(self).unwrap_or_default())
    }

    pub fn builtin(&self) -> bool {
        self.kind == "builtin-webdav"
    }

    /// What the interface may read: credentials never leave the machine.
    pub fn public(&self) -> Value {
        json!({
            "kind": self.kind,
            "endpoint": self.endpoint,
            "root": self.root,
            "user": self.user,
            "hasPassword": !self.password.is_empty(),
        })
    }

    pub fn validate(&self) -> Result<()> {
        if !self.builtin() {
            return Ok(());
        }
        let endpoint = self.endpoint.trim();
        let shaped = endpoint.starts_with("https://") || endpoint.starts_with("http://");
        if endpoint.is_empty() || !shaped || endpoint.contains(char::is_whitespace) {
            return Err(PluginError::invalid("同步地址必须是 http(s) URL"));
        }
        if self.user.trim().is_empty() || self.password.is_empty() {
            return Err(PluginError::invalid("请填写 WebDAV 用户名与应用密码"));
        }
        Ok(())
    }
}

/// WebDAV operations over the host network layer (same policy, proxy and limits).
pub struct WebDav {
    network: Arc<Network>,
    transport: Transport,
}

fn encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

impl WebDav {
    pub fn new(network: Arc<Network>, transport: Transport) -> Self {
        Self { network, transport }
    }

    fn segments(&self) -> Vec<String> {
        self.transport
            .root
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(String::from)
            .collect()
    }

    fn url(&self, parts: &[String], slash: bool) -> String {
        let base = self.transport.endpoint.trim().trim_end_matches('/');
        let mut path = parts.iter().map(|part| encode(part)).collect::<Vec<_>>().join("/");
        if slash {
            path.push('/');
        }
        if path.is_empty() {
            format!("{base}/")
        } else {
            format!("{base}/{path}")
        }
    }

    fn records(&self) -> Vec<String> {
        let mut parts = self.segments();
        parts.push("v1".into());
        parts.push("records".into());
        parts
    }

    fn lock(&self) -> Vec<String> {
        let mut parts = self.segments();
        parts.push("v1".into());
        parts.push("lock.json".into());
        parts
    }

    fn headers(&self, depth: Option<&str>, with_body: bool) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let auth = format!(
            "Basic {}",
            STANDARD.encode(format!("{}:{}", self.transport.user.trim(), self.transport.password))
        );
        if let Ok(value) = HeaderValue::from_str(&auth) {
            headers.insert(AUTHORIZATION, value);
        }
        if let Some(depth) = depth {
            if let Ok(value) = HeaderValue::from_str(depth) {
                headers.insert(HeaderName::from_static("depth"), value);
            }
        }
        if with_body {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        headers
    }

    async fn send(
        &self,
        method: Method,
        url: String,
        depth: Option<&str>,
        body: Option<Vec<u8>>,
        cancel: &CancellationToken,
    ) -> Result<(u16, Vec<u8>)> {
        let headers = self.headers(depth, body.is_some());
        let follow = body.is_none();
        let response = self
            .network
            .request(&url, method, headers, body, false, follow, Queue::Api, cancel)
            .await?;
        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            return Err(PluginError::new(
                "AUTH_INVALID",
                "WebDAV 拒绝登录：请检查用户名与应用密码",
            ));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|_| PluginError::new("NETWORK", "读取 WebDAV 响应失败"))?;
        if bytes.len() > MAX_BYTES {
            return Err(PluginError::new("UPSTREAM_ERROR", "WebDAV 响应超过上限"));
        }
        Ok((status, bytes.to_vec()))
    }

    async fn mkcol(&self, parts: Vec<String>, cancel: &CancellationToken) -> Result<()> {
        let url = self.url(&parts, true);
        let method = Method::from_bytes(b"MKCOL").map_err(|_| PluginError::internal("方法无效"))?;
        let (status, _) = self.send(method, url, None, None, cancel).await?;
        if matches!(status, 200 | 201 | 204 | 301 | 302 | 405) {
            return Ok(());
        }
        Err(PluginError::new(
            "UPSTREAM_ERROR",
            format!("无法创建 WebDAV 目录（HTTP {status}）"),
        ))
    }

    async fn ensure_dirs(&self, cancel: &CancellationToken) -> Result<()> {
        let segments = self.segments();
        for index in 1..=segments.len() {
            self.mkcol(segments[..index].to_vec(), cancel).await?;
        }
        let mut v1 = segments.clone();
        v1.push("v1".into());
        self.mkcol(v1.clone(), cancel).await?;
        let mut records = v1;
        records.push("records".into());
        self.mkcol(records, cancel).await
    }

    pub async fn test(&self, cancel: &CancellationToken) -> Value {
        let url = self.url(&self.segments(), true);
        let method = Method::from_bytes(b"PROPFIND").unwrap_or(Method::GET);
        match self.send(method, url, Some("0"), None, cancel).await {
            Ok((status, _)) => json!({
                "ok": status == 207 || (200..300).contains(&status),
                "status": status,
                "message": format!("HTTP {status}"),
            }),
            Err(error) => json!({ "ok": false, "status": 0, "message": error.message }),
        }
    }

    pub async fn list(&self, cancel: &CancellationToken) -> Result<Value> {
        let url = self.url(&self.records(), true);
        let method = Method::from_bytes(b"PROPFIND").unwrap_or(Method::GET);
        let (status, body) = self.send(method, url, Some("1"), None, cancel).await?;
        if status == 404 || status == 409 {
            return Ok(json!({ "items": [], "next": Value::Null }));
        }
        if status != 207 && status != 200 && status != 301 {
            return Err(PluginError::new(
                "UPSTREAM_ERROR",
                format!("列目录失败（HTTP {status}）"),
            ));
        }
        let text = String::from_utf8_lossy(&body);
        Ok(json!({ "items": parse_entries(&text), "next": Value::Null }))
    }

    pub async fn get(&self, keys: &[String], cancel: &CancellationToken) -> Result<Value> {
        use futures_util::StreamExt;
        // Records are fetched concurrently: a full sync would otherwise cost one round trip per key.
        let results = futures_util::stream::iter(keys.iter().cloned().map(|key| async move {
            let mut parts = self.records();
            parts.push(format!("{key}{FILE_SUFFIX}"));
            let url = self.url(&parts, false);
            let result = self.send(Method::GET, url, None, None, cancel).await;
            (key, result)
        }))
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
        let mut records = Vec::new();
        let mut missing = Vec::new();
        for (key, result) in results {
            match result {
                Ok((200, body)) => match serde_json::from_slice::<Value>(&body) {
                    Ok(record) if record["key"].as_str() == Some(key.as_str()) => records.push(record),
                    _ => missing.push(key),
                },
                Ok((404, _)) => missing.push(key),
                Ok((other, _)) => {
                    return Err(PluginError::new(
                        "UPSTREAM_ERROR",
                        format!("读取同步记录失败（HTTP {other}）"),
                    ))
                }
                Err(error) => return Err(error),
            }
        }
        Ok(json!({ "records": records, "missing": missing }))
    }

    pub async fn put(&self, records: &[Value], cancel: &CancellationToken) -> Result<Value> {
        use futures_util::StreamExt;
        let mut pending: Vec<(String, Vec<u8>)> = records
            .iter()
            .filter_map(|record| {
                let key = record["key"].as_str().filter(|key| !key.is_empty())?;
                Some((key.to_string(), serde_json::to_vec(record).unwrap_or_default()))
            })
            .collect();
        let mut ignored = Vec::new();
        let mut retry = false;
        for attempt in 0..2 {
            if retry {
                // The directory may not exist yet, and creating it costs three requests.
                self.ensure_dirs(cancel).await?;
                retry = false;
            }
            let results = futures_util::stream::iter(pending.clone().into_iter().map(|(key, body)| async move {
                let mut parts = self.records();
                parts.push(format!("{key}{FILE_SUFFIX}"));
                let url = self.url(&parts, false);
                let result = self.send(Method::PUT, url, None, Some(body), cancel).await;
                (key, result)
            }))
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await;
            pending.clear();
            for (key, result) in results {
                match result {
                    Ok((status, _)) if status < 300 => {}
                    Ok((status, body)) => {
                        if matches!(status, 404 | 409) && attempt == 0 {
                            retry = true;
                        }
                        let _ = body;
                        ignored.push(json!({ "key": key, "reason": format!("HTTP {status}") }));
                    }
                    Err(error) => ignored.push(json!({ "key": key, "reason": error.message })),
                }
            }
            if !retry {
                break;
            }
            // Retry only the failures that look like a missing collection.
            ignored.retain(|entry| !matches!(entry["reason"].as_str(), Some(reason) if reason.ends_with("404") || reason.ends_with("409")));
        }
        Ok(if ignored.is_empty() { json!({}) } else { json!({ "ignored": ignored }) })
    }

    /// Removes record files by opaque key; a missing file already counts as removed.
    pub async fn delete(&self, keys: &[String], cancel: &CancellationToken) -> Result<()> {
        for key in keys {
            let mut parts = self.records();
            parts.push(format!("{key}{FILE_SUFFIX}"));
            let url = self.url(&parts, false);
            let (status, _) = self.send(Method::DELETE, url, None, None, cancel).await?;
            if status >= 300 && status != 404 {
                return Err(PluginError::new(
                    "UPSTREAM_ERROR",
                    format!("删除远端记录失败（HTTP {status}）"),
                ));
            }
        }
        Ok(())
    }

    pub async fn begin(&self, device: &str, cancel: &CancellationToken) -> Result<()> {
        let url = self.url(&self.lock(), false);
        let (status, body) = self.send(Method::GET, url.clone(), None, None, cancel).await?;
        if status == 200 {
            let lock: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let fresh = lock["at"]
                .as_u64()
                .is_some_and(|at| crate::store::now().saturating_sub(at) < LOCK_TTL_MS);
            if fresh && lock["deviceId"].as_str() != Some(device) {
                return Err(PluginError::new("RATE_LIMITED", "另一台设备正在同步，请稍后再试"));
            }
        } else if status != 404 && status != 409 {
            return Err(PluginError::new(
                "UPSTREAM_ERROR",
                format!("无法读取同步锁（HTTP {status}）"),
            ));
        }
        self.ensure_dirs(cancel).await?;
        let payload = serde_json::to_vec(&json!({ "deviceId": device, "at": crate::store::now() })).unwrap();
        let (status, _) = self.send(Method::PUT, url, None, Some(payload), cancel).await?;
        if status >= 300 {
            return Err(PluginError::new(
                "UPSTREAM_ERROR",
                format!("无法写入同步锁（HTTP {status}）"),
            ));
        }
        Ok(())
    }

    pub async fn end(&self, cancel: &CancellationToken) -> Result<()> {
        let url = self.url(&self.lock(), false);
        let _ = self.send(Method::DELETE, url, None, None, cancel).await;
        Ok(())
    }
}

/// Minimal PROPFIND parser: href plus getlastmodified, file entries only.
fn parse_entries(body: &str) -> Vec<Value> {
    let response = regex::Regex::new(
        r"(?is)<(?:[A-Za-z0-9]+:)?response\b.*?</(?:[A-Za-z0-9]+:)?response>",
    )
    .expect("static pattern");
    let href = regex::Regex::new(r"(?is)<(?:[A-Za-z0-9]+:)?href[^>]*>([^<]+)</").expect("static pattern");
    let modified = regex::Regex::new(r"(?is)<(?:[A-Za-z0-9]+:)?getlastmodified[^>]*>([^<]+)</").expect("static pattern");
    let mut items = Vec::new();
    for block in response.find_iter(body) {
        let text = block.as_str();
        let Some(name) = href.captures(text).and_then(|capture| capture.get(1)) else { continue };
        let name = percent_decode(name.as_str().trim());
        let Some(file) = name.rsplit('/').next() else { continue };
        if !file.ends_with(FILE_SUFFIX) {
            continue;
        }
        let key = &file[..file.len() - FILE_SUFFIX.len()];
        if key.is_empty() {
            continue;
        }
        let updated_at = modified
            .captures(text)
            .and_then(|capture| capture.get(1))
            .and_then(|value| rfc1123_millis(value.as_str().trim()))
            .unwrap_or(0);
        items.push(json!({ "key": key, "updatedAt": updated_at }));
    }
    items
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&raw[index + 1..index + 3], 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// RFC 1123 timestamps (Wed, 21 Oct 2015 07:28:00 GMT) to Unix milliseconds.
fn rfc1123_millis(text: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut parts = text.split_whitespace();
    let _weekday = parts.next()?;
    let day: i64 = parts.next()?.trim_end_matches(',').parse().ok()?;
    let token = parts.next()?;
    let month = MONTHS.iter().position(|name| *name == token)? as i64 + 1;
    let year: i64 = parts.next()?.parse().ok()?;
    let clock = parts.next()?;
    let mut hms = clock.split(':');
    let hour: i64 = hms.next()?.parse().ok()?;
    let minute: i64 = hms.next()?.parse().ok()?;
    let second: i64 = hms.next()?.parse().ok()?;
    // days_from_civil (Howard Hinnant), then seconds since the Unix epoch.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let seconds = days * 86400 + hour * 3600 + minute * 60 + second;
    if seconds < 0 {
        return None;
    }
    Some(seconds as u64 * 1000)
}
