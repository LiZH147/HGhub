use crate::{
    model::{self, Meta},
    native::Logs,
    network::Network,
    runtime::{self, Worker},
    store::{atomic_write, now, Store},
    wire::Transfer,
    PluginError, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

#[path = "distribution.rs"]
mod distribution;
#[path = "endpoints.rs"]
mod endpoints;
#[path = "updater.rs"]
mod updater;
pub use distribution::{DocumentReader, ImportPreview, ImportReport, PluginOrigin, UpdateCheck};
pub use updater::{Subscription, UpdatePolicy, UpdateState};

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexEntry {
    meta: Meta,
    enabled: bool,
    source: Option<String>,
    #[serde(default)]
    origin: Option<PluginOrigin>,
    #[serde(default)]
    usable: bool,
    #[serde(default)]
    settings: BTreeMap<String, Value>,
    #[serde(default)]
    endpoint: Value,
}
struct Installed {
    entry: IndexEntry,
    worker: Option<Worker>,
    network: Arc<Network>,
    store: Arc<Store>,
    logs: Logs,
    error: Option<PluginError>,
    revision: String,
    retired: bool,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub meta: Meta,
    pub enabled: bool,
    pub source: Option<String>,
    pub origin: Option<PluginOrigin>,
    pub can_restore: bool,
    pub status: String,
    pub methods: Vec<String>,
    pub error: Option<PluginError>,
    pub endpoint: Value,
    pub revision: String,
}
pub struct PluginManager {
    media_capabilities: Mutex<crate::capabilities::MediaCapabilities>,
    root: PathBuf,
    document_reader: Option<Arc<dyn DocumentReader>>,
    web_login: Option<Arc<dyn crate::web_login::WebLoginProvider>>,
    plugins: tokio::sync::RwLock<BTreeMap<String, Arc<tokio::sync::Mutex<Installed>>>>,
    mutation: tokio::sync::Mutex<()>,
    strict: Option<bool>,
    cooldown: Arc<Mutex<HashMap<String, Instant>>>,
    distribution: distribution::Distribution,
    updater: updater::Updater,
    pub(crate) playback_gate: tokio::sync::RwLock<()>,
    pub(crate) resolver_preferences: crate::resolver_preferences::ResolverPreferences,
    pub sessions: crate::media::MediaSessions,
    pub library: crate::library::Library,
    pub sync: Arc<crate::sync::Sync>,
    sync_transport_path: PathBuf,
    sync_transport: Arc<Mutex<crate::sync_transport::Transport>>,
    builtin_network: Arc<Network>,
}

/// Sync run shape: Pull only merges, Overwrite stamps and pushes, Reset tombstones everything.
#[derive(Clone, Copy, PartialEq)]
pub enum SyncMode {
    Full,
    Pull,
    Overwrite,
    Reset,
}

#[derive(Default)]
struct SyncRun {
    pushed: usize,
    pulled: usize,
    removed: usize,
    ignored: usize,
    /// Records left for the next run because of the per-direction limit.
    remaining: usize,
    applied: Option<Value>,
}

impl SyncRun {
    fn result(&self, at: u64, error: Option<Value>) -> Value {
        let mut out = json!({
            "ok": error.is_none(),
            "pushed": self.pushed,
            "pulled": self.pulled,
            "removed": self.removed,
            "ignored": self.ignored,
            "remaining": self.remaining,
            "complete": self.remaining == 0,
            "at": at,
            "error": error,
        });
        if let Some(applied) = &self.applied {
            out["applied"] = applied.clone();
        }
        out
    }
}

struct SyncDone {
    run: SyncRun,
    pending: Option<Vec<Value>>,
    cache: Option<BTreeMap<String, crate::sync::Cached>>,
    pushed_at: Option<BTreeMap<String, u64>>,
    encryption_at: Option<u64>,
    conflicts: Option<Vec<Value>>,
}

impl SyncMode {
    fn name(self) -> &'static str {
        match self {
            SyncMode::Full => "full",
            SyncMode::Pull => "pull",
            SyncMode::Overwrite => "overwrite",
            SyncMode::Reset => "reset",
        }
    }
}
impl PluginManager {
    pub fn open(root: PathBuf) -> Result<Self> {
        Self::with_mode(root, None)
    }
    pub fn with_mode(root: PathBuf, strict: Option<bool>) -> Result<Self> {
        std::fs::create_dir_all(&root)?;
        let cooldown: Arc<Mutex<HashMap<String, Instant>>> = Default::default();
        let mut plugins = BTreeMap::new();
        let path = root.join("index.json");
        let index: Vec<IndexEntry> = if path.exists() {
            serde_json::from_slice(&std::fs::read(path)?)
                .map_err(|_| PluginError::internal("插件索引损坏，原文件已保留"))?
        } else {
            vec![]
        };
        for mut entry in index {
            let indexed = Meta::parse(serde_json::to_value(&entry.meta).unwrap())?;
            let recovered = std::fs::read_to_string(root.join(&indexed.id).join("plugin.js"))
                .map_err(PluginError::from)
                .and_then(|code| runtime::inspect(&code));
            let mut error = None;
            match recovered {
                Ok(meta) if meta.id == indexed.id => {
                    if serde_json::to_value(&meta).unwrap()
                        != serde_json::to_value(&indexed).unwrap()
                    {
                        entry.usable = false;
                    }
                    entry.meta = meta;
                }
                Ok(_) => error = Some(PluginError::invalid("插件文件与索引身份不一致")),
                Err(e) => error = Some(e),
            }
            let mut installed =
                Self::installed(root.join(&indexed.id), entry, strict, cooldown.clone())?;
            installed.error = error;
            plugins.insert(indexed.id, Arc::new(tokio::sync::Mutex::new(installed)));
        }
        let sync = Arc::new(crate::sync::Sync::open(root.join("sync"))?);
        let library =
            crate::library::Library::open(root.join("library.json"))?.with_sync(sync.clone());
        let updater = updater::Updater::open(root.clone())?;
        let resolver_preferences = crate::resolver_preferences::ResolverPreferences::open(
            root.join("resolver-preferences.json"),
        )?;
        // Built-in sync transport: one host-owned network handle, same policy as plugins.
        let transport_path = root.join("sync").join("transport.json");
        std::fs::create_dir_all(root.join("sync"))?;
        let sync_transport = crate::sync_transport::Transport::load(&transport_path);
        let builtin_meta = Meta::parse(json!({
            "id": "builtin-sync", "name": "内置同步", "version": "1.0.0", "protocol": 1, "kind": "sync"
        }))?;
        let builtin_network = Arc::new(Network::new(
            builtin_meta,
            root.join("builtin-sync"),
            strict,
            cooldown.clone(),
        )?);
        Ok(Self {
            media_capabilities: Default::default(),
            root,
            document_reader: None,
            web_login: None,
            plugins: tokio::sync::RwLock::new(plugins),
            mutation: tokio::sync::Mutex::new(()),
            strict,
            cooldown,
            distribution: Default::default(),
            updater,
            playback_gate: Default::default(),
            resolver_preferences,
            sessions: Default::default(),
            library,
            sync,
            sync_transport_path: transport_path,
            sync_transport: Arc::new(Mutex::new(sync_transport)),
            builtin_network,
        })
    }
    pub fn with_web_login(mut self, provider: Arc<dyn crate::web_login::WebLoginProvider>) -> Self {
        self.web_login = Some(provider);
        self
    }
    pub fn with_document_reader(mut self, reader: Arc<dyn DocumentReader>) -> Self {
        self.document_reader = Some(reader);
        self
    }
    pub async fn configure_media(
        &self,
        media: crate::capabilities::MediaCapabilities,
    ) -> Result<bool> {
        media.validate()?;
        let _playback = self.playback_gate.write().await;
        let _mutation = self.mutation.lock().await;
        {
            let mut current = self.media_capabilities.lock().unwrap();
            if *current == media {
                return Ok(false);
            }
            *current = media;
        }
        // Environment is a load-time snapshot: cancel old workers and sessions;
        // the next list/call initializes using the new capabilities.
        let plugins = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for plugin in plugins {
            let mut p = plugin.lock().await;
            if let Some(worker) = p.worker.take() {
                worker.stop();
            }
            self.sessions.release_plugin(&p.entry.meta.id);
            p.revision = uuid::Uuid::new_v4().to_string();
            p.error = None;
        }
        Ok(true)
    }
    fn installed(
        dir: PathBuf,
        entry: IndexEntry,
        strict: Option<bool>,
        cooldown: Arc<Mutex<HashMap<String, Instant>>>,
    ) -> Result<Installed> {
        std::fs::create_dir_all(&dir)?;
        Ok(Installed {
            network: Arc::new(Network::new(
                entry.meta.clone(),
                dir.clone(),
                strict,
                cooldown,
            )?),
            store: Arc::new(Store::open(dir.join("storage.json"))?),
            entry,
            worker: None,
            logs: Default::default(),
            error: None,
            revision: uuid::Uuid::new_v4().to_string(),
            retired: false,
        })
    }
    async fn save(&self) -> Result<()> {
        let list = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut entries = vec![];
        for p in list {
            entries.push(p.lock().await.entry.clone());
        }
        atomic_write(
            &self.root.join("index.json"),
            &serde_json::to_vec_pretty(&entries)
                .map_err(|_| PluginError::internal("无法保存插件索引"))?,
        )
    }
    async fn get(&self, id: &str) -> Result<Arc<tokio::sync::Mutex<Installed>>> {
        self.plugins
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| PluginError::new("NOT_FOUND", "插件未安装"))
    }
    fn settings(entry: &IndexEntry) -> Value {
        let mut v = serde_json::Map::new();
        for s in &entry.meta.settings {
            if let Some(k) = s["key"].as_str() {
                if let Some(val) = entry.settings.get(k).or_else(|| s.get("default")) {
                    v.insert(k.into(), val.clone());
                }
            }
        }
        Value::Object(v)
    }
    fn requirements(&self, meta: &Meta) -> Result<()> {
        for r in &meta.requires {
            let supported = match r.r#type.as_str() {
                "feature" if r.name == "webview" => self.web_login.is_some(),
                "api" if r.name == "webview.open" => self.web_login.is_some(),
                "feature" => r.name == "charset.legacy",
                "api" => [
                    "http.fetch",
                    "storage.get",
                    "storage.set",
                    "storage.delete",
                    "storage.clear",
                    "storage.keys",
                    "cookies.get",
                    "cookies.set",
                    "cookies.clear",
                    "html.parse",
                    "crypto.digest",
                    "crypto.hmac",
                    "crypto.aesEncrypt",
                    "crypto.aesDecrypt",
                    "crypto.rsaEncrypt",
                    "crypto.randomBytes",
                    "crypto.randomUUID",
                    "codec.base64Encode",
                    "codec.base64Decode",
                    "codec.hexEncode",
                    "codec.hexDecode",
                    "codec.utf8Encode",
                    "codec.utf8Decode",
                    "codec.decodeText",
                    "settings.get",
                    "settings.getAll",
                    "endpoint.url",
                ]
                .contains(&r.name.as_str()),
                _ => false,
            };
            if !supported {
                return Err(PluginError::new(
                    "UNSUPPORTED",
                    format!("缺少必需能力 {}:{}", r.r#type, r.name),
                ));
            }
        }
        Ok(())
    }
    async fn initialize(&self, p: &mut Installed, full: bool) -> Result<Worker> {
        if p.retired {
            return Err(PluginError::cancelled());
        }
        if !p.entry.enabled {
            return Err(PluginError::new("UNSUPPORTED", "插件已停用"));
        }
        if !full {
            if let Some(w) = &p.worker {
                if let Some(error) = w.fault() {
                    p.error = Some(error.clone());
                    return Err(error);
                }
                if !w.closed() {
                    return Ok(w.clone());
                }
                if p.error.is_some() {
                    return Err(p.error.clone().unwrap());
                }
            }
        }
        if full {
            self.sessions.release_plugin(&p.entry.meta.id);
            p.revision = uuid::Uuid::new_v4().to_string();
        }
        self.requirements(&p.entry.meta)?;
        if let Some(w) = p.worker.take() {
            w.stop();
        }
        let source = std::fs::read_to_string(self.root.join(&p.entry.meta.id).join("plugin.js"))?;
        let spawn = |endpoint: Value| {
            Worker::spawn(
                source.clone(),
                p.entry.meta.clone(),
                Self::settings(&p.entry),
                endpoint,
                p.store.clone(),
                p.network.clone(),
                p.logs.clone(),
                self.media_capabilities.lock().unwrap().clone(),
                self.web_login.clone(),
            )
        };
        let mut w = spawn(p.entry.endpoint.clone()).await?;
        // A sync plugin serves records only: it never resolves an endpoint for content.
        if full && p.entry.meta.kind != "sync" && w.methods.contains(&"endpoints.list".into()) {
            let result = w
                .call(
                    uuid::Uuid::new_v4().to_string(),
                    "endpoints.list".into(),
                    Transfer::from_json(json!({"refresh":false})),
                    p.entry.meta.budget("endpoints.list"),
                )
                .await?;
            let endpoints = model::validate_result(
                "endpoints.list",
                result.json(),
                p.entry.meta.allow_insecure_http,
            )?;
            let array = endpoints.as_array().unwrap();
            if array.is_empty() {
                w.stop();
                return Err(PluginError::internal("线路列表为空"));
            }
            let selected = array
                .iter()
                .find(|e| e["id"] == p.entry.endpoint["id"])
                .unwrap_or(&array[0])
                .clone();
            if selected != p.entry.endpoint {
                w.stop();
                w = spawn(selected.clone()).await?;
                p.entry.endpoint = selected;
            }
        }
        p.worker = Some(w.clone());
        p.error = None;
        p.entry.usable = true;
        Ok(w)
    }
    fn info(p: &Installed) -> PluginInfo {
        let error = p
            .error
            .clone()
            .or_else(|| p.worker.as_ref().and_then(Worker::fault));
        let methods = p
            .worker
            .as_ref()
            .map(|w| w.methods.clone())
            .unwrap_or_default();
        let status = if !p.entry.enabled {
            "disabled"
        } else if error.as_ref().is_some_and(|e| e.code == "UNSUPPORTED") {
            "incompatible"
        } else if error.is_some() {
            "failed"
        } else if p.worker.as_ref().is_some_and(|w| !w.closed()) {
            "ready"
        } else {
            "unloaded"
        };
        PluginInfo {
            meta: p.entry.meta.clone(),
            enabled: p.entry.enabled,
            source: p.entry.source.clone(),
            origin: p.entry.origin.clone(),
            can_restore: false,
            status: status.into(),
            methods,
            error,
            endpoint: p.entry.endpoint.clone(),
            revision: p.revision.clone(),
        }
    }
    pub async fn list(&self) -> Vec<PluginInfo> {
        let all = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut out = vec![];
        for p in all {
            let mut p = p.lock().await;
            if p.entry.enabled && p.worker.is_none() && p.error.is_none() {
                if let Err(error) = self.initialize(&mut p, true).await {
                    p.error = Some(error);
                }
            }
            let mut info = Self::info(&p);
            info.can_restore = self
                .root
                .join(&p.entry.meta.id)
                .join("plugin.previous.json")
                .exists();
            out.push(info);
        }
        out
    }
    pub async fn initialize_enabled(&self) {
        let _mutation = self.mutation.lock().await;
        let plugins = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for plugin in plugins {
            let mut p = plugin.lock().await;
            if p.entry.enabled && p.worker.is_none() && p.error.is_none() {
                if let Err(error) = self.initialize(&mut p, true).await {
                    p.error = Some(error);
                }
            }
        }
        let _ = self.save().await;
    }
    pub async fn import_code(
        &self,
        code: String,
        source: Option<String>,
        allow_downgrade: bool,
    ) -> Result<PluginInfo> {
        self.import_code_mode(code, source, allow_downgrade, false)
            .await
    }
    pub async fn import_code_mode(
        &self,
        code: String,
        source: Option<String>,
        allow_downgrade: bool,
        install_only: bool,
    ) -> Result<PluginInfo> {
        self.install_code(
            code,
            source,
            None,
            allow_downgrade,
            Some(!install_only),
            None,
            false,
            None,
        )
        .await
    }
    async fn install_code(
        &self,
        code: String,
        source: Option<String>,
        origin: Option<PluginOrigin>,
        allow_downgrade: bool,
        enabled: Option<bool>,
        expected_revision: Option<&str>,
        restoring: bool,
        cancel: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<PluginInfo> {
        let cancel = cancel.cloned().unwrap_or_default();
        let _mutation = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            guard = self.mutation.lock() => guard,
        };
        let copy = code.clone();
        let meta = tokio::task::spawn_blocking(move || runtime::inspect(&copy))
            .await
            .map_err(|_| PluginError::internal("插件检查失败"))??;
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let existing = self.plugins.read().await.get(&meta.id).cloned();
        let mut settings = BTreeMap::new();
        let mut endpoint = Value::Null;
        let mut was_enabled = true;
        let mut previous = None;
        if let Some(p) = &existing {
            let p = p.lock().await;
            if expected_revision.is_some_and(|r| r != p.revision) {
                return Err(PluginError::invalid("插件已变化，请重新检查更新"));
            }
            if model::version(&meta.version)? < model::version(&p.entry.meta.version)?
                && !allow_downgrade
            {
                return Err(PluginError::invalid("该版本更低；确认降级后再导入"));
            }
            settings = p.entry.settings.clone();
            endpoint = p.entry.endpoint.clone();
            was_enabled = p.entry.enabled;
            if !restoring && p.entry.usable {
                previous = Some(distribution::Snapshot {
                    code: std::fs::read_to_string(self.root.join(&meta.id).join("plugin.js"))?,
                    entry: p.entry.clone(),
                });
            }
        } else if expected_revision.is_some() {
            return Err(PluginError::invalid("插件已移除，请重新导入"));
        }
        if restoring {
            let snapshot: distribution::Snapshot = serde_json::from_slice(&std::fs::read(
                self.root.join(&meta.id).join("plugin.previous.json"),
            )?)
            .map_err(|_| PluginError::invalid("恢复文件损坏"))?;
            let current = settings;
            settings = snapshot.entry.settings;
            settings.extend(current);
        }
        settings.retain(|key, value| {
            meta.settings
                .iter()
                .find(|s| s["key"].as_str() == Some(key))
                .is_some_and(|s| model::validate_setting(s, value).is_ok())
        });
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let dir = self.root.join(&meta.id);
        std::fs::create_dir_all(&dir)?;
        let file = dir.join("plugin.js");
        if let Some(previous) = previous {
            atomic_write(
                &dir.join("plugin.previous.json"),
                &serde_json::to_vec(&previous)
                    .map_err(|_| PluginError::internal("无法保存恢复文件"))?,
            )?;
        }
        // Keep stale references from reinitializing against a replaced file. Wait for the old
        // thread to finish before reopening storage/cookies, so final writes are visible.
        let old_code = std::fs::read(&file).ok();
        let entry = IndexEntry {
            meta: meta.clone(),
            enabled: enabled.unwrap_or(was_enabled),
            source,
            origin,
            usable: false,
            settings,
            endpoint,
        };
        let mut old_guard = match &existing {
            Some(old) => Some(old.lock().await),
            None => None,
        };
        if let Some(old) = old_guard.as_mut() {
            if let Some(w) = old.worker.take() {
                w.stop_and_wait().await?;
            }
        }
        let mut p = Self::installed(dir.clone(), entry, self.strict, self.cooldown.clone())?;
        if let Some(old) = old_guard.as_ref() {
            p.store = old.store.clone();
        }
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        atomic_write(&file, code.as_bytes())?;
        if let Some(old) = old_guard.as_mut() {
            old.retired = true;
        }
        drop(old_guard);
        self.sessions.release_plugin(&meta.id);
        if p.entry.enabled {
            if let Err(e) = self.initialize(&mut p, true).await {
                p.error = Some(e);
            }
        }
        let mut info = Self::info(&p);
        info.can_restore = dir.join("plugin.previous.json").exists();
        self.plugins
            .write()
            .await
            .insert(meta.id.clone(), Arc::new(tokio::sync::Mutex::new(p)));
        if let Err(e) = self.save().await {
            if let Some(new) = self.plugins.write().await.remove(&meta.id) {
                if let Some(w) = new.lock().await.worker.take() {
                    w.stop();
                }
            }
            if let Some(bytes) = old_code {
                atomic_write(&file, &bytes)?;
            } else {
                let _ = std::fs::remove_file(&file);
            }
            if let Some(old) = existing {
                old.lock().await.retired = false;
                self.plugins.write().await.insert(meta.id, old);
            }
            return Err(e);
        }
        Ok(info)
    }
    pub async fn retry(&self, id: &str) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let p = self.get(id).await?;
        let info = {
            let mut p = p.lock().await;
            if let Err(e) = self.initialize(&mut p, true).await {
                p.error = Some(e);
            }
            Self::info(&p)
        };
        self.save().await?;
        Ok(info)
    }
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let p = self.get(id).await?;
        let info = {
            let mut p = p.lock().await;
            p.entry.enabled = enabled;
            if let Some(w) = p.worker.take() {
                w.stop();
            }
            self.sessions.release_plugin(id);
            p.error = None;
            if enabled {
                if let Err(e) = self.initialize(&mut p, true).await {
                    p.error = Some(e);
                }
            }
            Self::info(&p)
        };
        self.save().await?;
        Ok(info)
    }
    pub async fn remove(&self, id: &str) -> Result<()> {
        let _mutation = self.mutation.lock().await;
        let p = self.get(id).await?;
        {
            let p = p.lock().await;
            if let Some(w) = &p.worker {
                w.stop();
            }
            self.sessions.release_plugin(id);
        }
        self.plugins.write().await.remove(id);
        self.save().await?;
        // The ID was validated on import/load; resolved target must remain an immediate child.
        let target = self.root.join(id).canonicalize()?;
        let root = self.root.canonicalize()?;
        if target.parent() != Some(root.as_path()) {
            return Err(PluginError::invalid("插件目录越界"));
        }
        std::fs::remove_dir_all(target)?;
        Ok(())
    }
    pub async fn call_transfer(
        &self,
        id: &str,
        method: &str,
        params: Transfer,
        request_id: String,
    ) -> Result<Transfer> {
        self.call_scoped(id, method, params, request_id, false).await
    }
    pub(crate) async fn call_scoped(
        &self,
        id: &str,
        method: &str,
        mut params: Transfer,
        request_id: String,
        user_auth: bool,
    ) -> Result<Transfer> {
        if request_id.is_empty() || request_id.len() > 128 {
            return Err(PluginError::invalid("requestId 无效"));
        }
        crate::forms::validate_params(method, &params.json())?;
        let plugin = self.get(id).await?;
        let (w, meta, logs) = {
            let mut p = plugin.lock().await;
            let full = p.worker.is_none();
            let w = self.initialize(&mut p, full).await?;
            if !w.methods.iter().any(|m| m == method) {
                return Err(PluginError::new("UNSUPPORTED", "插件未实现该方法"));
            }
            if matches!(
                method,
                "media.resolvePlayback" | "live.resolve" | "resolver.resolve"
            ) {
                let Transfer::Object(ref mut fields) = params else {
                    return Err(PluginError::invalid("播放参数必须是对象"));
                };
                fields.insert("codecs".into(), Transfer::from_json(json!(w.media.codecs)));
            }
            (w, p.entry.meta.clone(), p.logs.clone())
        };
        let result = w
            .call_scoped(
                request_id.clone(),
                method.into(),
                params,
                meta.budget(method),
                user_auth && method == "auth.submit",
            )
            .await
            .map_err(|mut e| {
                if matches!(e.code.as_str(), "AUTH_REQUIRED" | "AUTH_EXPIRED") {
                    e.plugin_id = Some(id.into());
                }
                e
            })?;
        if method == "transformResource" {
            result.validate(8 * 1024 * 1024)?;
            return Ok(result);
        }
        let mut warnings = Vec::new();
        let validated = model::validate_result_with_warnings(
            method,
            result.json(),
            meta.allow_insecure_http,
            &mut warnings,
        );
        for warning in warnings {
            crate::native::validation_log(&logs, "warn", &warning, &request_id);
        }
        if let Err(e) = &validated {
            crate::native::validation_log(&logs, "error", &e.message, &request_id);
        }
        validated.map(Transfer::from_json)
    }
    pub async fn call(
        &self,
        id: &str,
        method: &str,
        params: Value,
        request_id: String,
    ) -> Result<Value> {
        self.call_transfer(id, method, Transfer::from_json(params), request_id)
            .await
            .map(|v| v.json())
    }
    pub async fn cancel(&self, request_id: &str) {
        self.sessions.cancel_refresh_waiter(request_id);
        self.distribution.cancel(request_id);
        let list = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for p in list {
            if let Some(w) = &p.lock().await.worker {
                w.cancel(request_id);
            }
        }
    }
    pub async fn logs(&self, id: &str) -> Result<Vec<Value>> {
        let p = self.get(id).await?;
        let p = p.lock().await;
        let logs = p.logs.lock().unwrap().snapshot();
        Ok(logs)
    }
    pub async fn settings_get(&self, id: &str) -> Result<Value> {
        Ok(Self::settings(&self.get(id).await?.lock().await.entry))
    }
    pub async fn settings_set(&self, id: &str, key: String, value: Value) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let info = {
            let mut p = plugin.lock().await;
            let s = p
                .entry
                .meta
                .settings
                .iter()
                .find(|s| s["key"] == key)
                .ok_or_else(|| PluginError::invalid("未知设置 key"))?;
            model::validate_setting(s, &value)?;
            p.entry.settings.insert(key, value);
            self.sessions.release_plugin(id);
            if let Some(w) = p.worker.take() {
                w.stop();
            }
            if let Err(e) = self.initialize(&mut p, true).await {
                p.error = Some(e);
            }
            Self::info(&p)
        };
        self.save().await?;
        Ok(info)
    }
    pub async fn endpoint_set(&self, id: &str, endpoint_id: &str) -> Result<PluginInfo> {
        let entries = self
            .call(
                id,
                "endpoints.list",
                json!({"refresh":false}),
                uuid::Uuid::new_v4().to_string(),
            )
            .await?;
        let selected = entries
            .as_array()
            .and_then(|a| a.iter().find(|e| e["id"] == endpoint_id))
            .ok_or_else(|| PluginError::invalid("线路 ID 不存在"))?
            .clone();
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let info = {
            let mut p = plugin.lock().await;
            p.entry.endpoint = selected;
            p.revision = uuid::Uuid::new_v4().to_string();
            self.sessions.release_plugin(id);
            if let Some(w) = p.worker.take() {
                w.stop();
            }
            if let Err(e) = self.initialize(&mut p, false).await {
                p.error = Some(e);
            }
            Self::info(&p)
        };
        self.save().await?;
        Ok(info)
    }
    pub(crate) async fn network(&self, id: &str) -> Result<Arc<Network>> {
        let p = self.get(id).await?;
        let p = p.lock().await;
        if !p.entry.enabled {
            return Err(PluginError::new("UNSUPPORTED", "插件已停用"));
        }
        Ok(p.network.clone())
    }
    pub async fn meta(&self, id: &str) -> Result<Meta> {
        Ok(self.get(id).await?.lock().await.entry.meta.clone())
    }
    pub(crate) async fn revision(&self, id: &str) -> Result<String> {
        let p = self.get(id).await?;
        let p = p.lock().await;
        if !p.entry.enabled {
            return Err(PluginError::cancelled());
        }
        Ok(p.revision.clone())
    }
    pub async fn sync_state(&self) -> Value {
        let state = self.sync.state();
        json!({
            "deviceId": state.device_id,
            "deviceLabel": state.device_label,
            "enabled": state.enabled,
            "pluginId": state.plugin_id,
            "scope": state.scope,
            "autoIntervalMin": state.auto_interval_min,
            "lastSyncAt": state.last_sync_at,
            "lastResult": state.last_result,
            "passphraseSet": self.sync.secret().is_some(),
            "pending": state.pending,
            "history": state.history,
            "conflicts": state.conflicts,
            "transport": self.sync_transport.lock().ok().map(|transport| transport.public()).unwrap_or(Value::Null),
        })
    }
    async fn sync_methods(&self, id: &str) -> Result<Vec<String>> {
        if self.transport().builtin() {
            return Ok(["sync.list", "sync.get", "sync.put", "sync.begin", "sync.end"]
                .iter()
                .map(|method| method.to_string())
                .collect());
        }
        let plugin = self.get(id).await?;
        let mut plugin = plugin.lock().await;
        let full = plugin.worker.is_none();
        let worker = self.initialize(&mut plugin, full).await?;
        Ok(worker.methods.clone())
    }
    pub async fn sync_configure(&self, config: crate::sync::Config) -> Result<Value> {
        if let Some(Some(id)) = &config.plugin_id {
            let kind = {
                let plugin = self.get(id).await?;
                let plugin = plugin.lock().await;
                plugin.entry.meta.kind.clone()
            };
            if kind != "sync" {
                return Err(PluginError::invalid("只能选择同步插件"));
            }
        }
        self.sync.configure(config)?;
        Ok(self.sync_state().await)
    }
    // Derive once, locally. An existing remote encryption record owns the salt, so every device
    // with the same passphrase derives the same key.
    pub async fn sync_passphrase(&self, passphrase: &str, current: Option<&str>) -> Result<Value> {
        if passphrase.trim().is_empty() {
            return Err(PluginError::invalid("同步口令不能为空"));
        }
        let state = self.sync.state();
        let extant = self.sync.secret();
        let request_id = uuid::Uuid::new_v4().to_string();
        let plugin = if self.transport().builtin() {
            String::new()
        } else {
            state
                .plugin_id
                .clone()
                .ok_or_else(|| PluginError::new("UNSUPPORTED", "未选择同步插件"))?
        };
        let encryption = self
            .sync_remote_encryption(&plugin, &request_id)
            .await?;
        let (salt, iterations) = match &encryption {
            Some(encryption) => (
                crate::sync::salt_of(encryption)
                    .ok_or_else(|| PluginError::internal("同步口令记录无效"))?,
                crate::sync::iterations_of(encryption),
            ),
            None => (self.sync.local_salt(), crate::sync::ITERATIONS),
        };
        let candidate = crate::sync::derive_with(passphrase, &salt, iterations);
        let Some(encryption) = encryption else {
            self.sync.store_secret(&candidate, &salt, iterations)?;
            return Ok(self.sync_state().await);
        };
        let Some(extant) = extant else {
            // First device on an existing remote: this passphrase has to open it.
            if !crate::sync::check_matches(&candidate, &encryption["check"]) {
                return Err(PluginError::new("AUTH_INVALID", "同步口令不正确"));
            }
            self.sync.store_secret(&candidate, &salt, iterations)?;
            return Ok(self.sync_state().await);
        };
        let previous_key = extant.bytes()?;
        let previous_salt = extant
            .salt()
            .ok_or_else(|| PluginError::internal("同步密钥损坏，请重新设置同步口令"))?;
        if candidate == previous_key {
            // Entering the same passphrase again stays a local no-op.
            self.sync.store_secret(&candidate, &salt, iterations)?;
            return Ok(self.sync_state().await);
        }
        let Some(current) = current else {
            return Err(PluginError::invalid("更换同步口令需要提供当前口令"));
        };
        if !crate::sync::check_matches(
            &crate::sync::derive_with(current, &salt, iterations),
            &encryption["check"],
        ) {
            return Err(PluginError::new("AUTH_INVALID", "当前同步口令不正确"));
        }
        self.sync_reencrypt(
            &plugin,
            &request_id,
            &state,
            (&previous_key, &previous_salt, extant.iterations),
            (&candidate, &salt, iterations),
        )
        .await?;
        Ok(self.sync_state().await)
    }
    // Rewrite every remote record under the new key. New copies are written first and the old
    // ones are removed only at the end, so a failure leaves the old key fully usable.
    async fn sync_reencrypt(
        &self,
        plugin: &str,
        request_id: &str,
        state: &crate::sync::State,
        previous: (&[u8; 32], &[u8], u32),
        next: (&[u8; 32], &[u8], u32),
    ) -> Result<()> {
        let (previous_key, previous_salt, previous_iterations) = previous;
        let (new_key, new_salt, new_iterations) = next;
        let mut remote_keys: Vec<String> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..3 {
            let mut params = json!({});
            if let Some(cursor) = &cursor {
                params["cursor"] = json!(cursor);
            }
            let page = self
                .sync_call(plugin, "sync.list", params, request_id)
                .await?;
            for item in page["items"].as_array().into_iter().flatten() {
                if let Some(key) = item["key"].as_str() {
                    remote_keys.push(key.to_string());
                }
            }
            cursor = page["next"].as_str().map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        remote_keys.retain(|key| key != crate::sync::ENCRYPTION_KEY);
        remote_keys.sort();
        remote_keys.dedup();
        let mut rewrites: Vec<(String, Value)> = Vec::new();
        for chunk in remote_keys.chunks(crate::sync::BATCH) {
            let result = self
                .sync_call(plugin, "sync.get", json!({ "keys": chunk }), request_id)
                .await?;
            for raw in result["records"].as_array().into_iter().flatten() {
                let old_name = raw["key"].as_str().unwrap_or_default();
                // Undecryptable leftovers stay untouched; they never block the rotation.
                let Some(payload) = crate::sync::unseal(previous_key, old_name, &raw["value"]) else {
                    continue;
                };
                rewrites.push((
                    old_name.to_string(),
                    json!({
                        "key": crate::sync::opaque_key(new_key, &payload.key),
                        "updatedAt": raw["updatedAt"],
                        "deviceId": raw["deviceId"],
                        "value": crate::sync::seal(new_key, &payload.key, &payload)?,
                    }),
                ));
            }
        }
        for chunk in rewrites.chunks(crate::sync::BATCH) {
            let records = chunk
                .iter()
                .map(|(_, record)| record.clone())
                .collect::<Vec<_>>();
            let result = self
                .sync_call(plugin, "sync.put", json!({ "records": records }), request_id)
                .await?;
            if result["ignored"]
                .as_array()
                .is_some_and(|ignored| !ignored.is_empty())
            {
                return Err(PluginError::new(
                    "UPSTREAM_ERROR",
                    "远端拒绝重写部分记录，旧口令保持不变",
                ));
            }
        }
        // Commit locally before the remote check changes so a failure here rolls straight back.
        self.sync.store_secret(new_key, new_salt, new_iterations)?;
        let encryption = self.sync.encryption()?;
        let check_record = json!({
            "key": crate::sync::ENCRYPTION_KEY,
            "updatedAt": now(),
            "deviceId": state.device_id,
            "value": encryption,
        });
        if let Err(error) = self
            .sync_call(
                plugin,
                "sync.put",
                json!({ "records": [check_record] }),
                request_id,
            )
            .await
        {
            // The remote still holds the old check record; restore the old local secret.
            self.sync
                .store_secret(previous_key, previous_salt, previous_iterations)?;
            return Err(error);
        }
        // Old key names are unreadable for everyone now; cleaning them up stays best effort.
        let names = rewrites
            .iter()
            .filter_map(|(_, record)| record["key"].as_str().map(String::from))
            .collect::<BTreeSet<_>>();
        let leftovers = rewrites
            .iter()
            .map(|(old_name, _)| old_name.clone())
            .filter(|old_name| !names.contains(old_name))
            .collect::<Vec<_>>();
        let _ = self.sync_transport_delete(&leftovers).await;
        Ok(())
    }
    pub async fn sync_run(
        &self,
        request_id: String,
        prefs: BTreeMap<String, Value>,
        mode: SyncMode,
    ) -> Value {
        self.sync_finish(request_id, prefs, mode).await
    }
    pub async fn sync_reset_remote(&self, request_id: String) -> Value {
        self.sync_finish(request_id, BTreeMap::new(), SyncMode::Reset)
            .await
    }
    pub async fn sync_overwrite_remote(&self, request_id: String) -> Value {
        self.sync_finish(request_id, BTreeMap::new(), SyncMode::Overwrite)
            .await
    }
    // Applying a chosen value goes through the normal round so every device converges on it.
    pub async fn sync_conflicts_resolve(&self, key: &str, choice: &str) -> Result<Value> {
        let state = self.sync.state();
        let conflict = state
            .conflicts
            .iter()
            .find(|conflict| conflict["key"] == json!(key))
            .cloned()
            .ok_or_else(|| PluginError::invalid("未知的同步冲突"))?;
        let value = match choice {
            "local" => conflict["local"].clone(),
            "remote" => conflict["remote"].clone(),
            _ => return Err(PluginError::invalid("choice 必须为 local 或 remote")),
        };
        let plugin_id = conflict["pluginId"].as_str().unwrap_or_default().to_string();
        let setting_key = conflict["settingKey"].as_str().unwrap_or_default().to_string();
        self.sync_set_setting(&plugin_id, &setting_key, &value)
            .await?;
        let mut cache = state.cache.clone();
        cache.insert(
            key.to_string(),
            crate::sync::Cached {
                value: Some(value),
                updated_at: now(),
                device_id: state.device_id.clone(),
            },
        );
        self.sync.update_state(Some(cache), Some(key), None)?;
        self.sync_finish(
            uuid::Uuid::new_v4().to_string(),
            BTreeMap::new(),
            SyncMode::Full,
        )
        .await;
        Ok(self.sync_state().await)
    }
    // Validation matches the sync apply path so a resolved value is always acceptable.
    async fn sync_set_setting(&self, id: &str, key: &str, value: &Value) -> Result<()> {
        let Some(plugin) = self.plugins.read().await.get(id).cloned() else {
            return Err(PluginError::invalid("该插件未安装，无法应用冲突取值"));
        };
        let changed = {
            let mut plugin = plugin.lock().await;
            let setting = plugin
                .entry
                .meta
                .settings
                .iter()
                .find(|setting| setting["key"] == json!(key))
                .cloned()
                .ok_or_else(|| PluginError::invalid("该插件已无此设置项"))?;
            if setting["type"] == json!("password") {
                return Err(PluginError::invalid("密码类设置不参与同步"));
            }
            model::validate_setting(&setting, value)?;
            if plugin.entry.settings.get(key) == Some(value) {
                false
            } else {
                plugin.entry.settings.insert(key.to_string(), value.clone());
                if let Some(worker) = plugin.worker.take() {
                    worker.stop();
                }
                self.sessions.release_plugin(id);
                plugin.error = None;
                plugin.revision = uuid::Uuid::new_v4().to_string();
                true
            }
        };
        if changed {
            self.save().await?;
        }
        Ok(())
    }
    pub async fn sync_forget(&self) -> Result<Value> {
        self.sync.reset()?;
        Ok(self.sync_state().await)
    }
    // Business failures are returned in the result, never thrown.
    async fn sync_finish(
        &self,
        request_id: String,
        prefs: BTreeMap<String, Value>,
        mode: SyncMode,
    ) -> Value {
        let at = now();
        let done = self.sync_execute(&request_id, prefs, mode).await;
        let (mut result, update) = match done {
            Ok(done) => (
                done.run.result(at, None),
                crate::sync::Update {
                    pending: done.pending,
                    cache: done.cache,
                    pushed_at: done.pushed_at,
                    encryption_at: done.encryption_at,
                    conflicts: done.conflicts,
                },
            ),
            Err(error) => (
                SyncRun::default().result(
                    at,
                    Some(json!({ "code": error.code, "message": error.message })),
                ),
                crate::sync::Update::default(),
            ),
        };
        // The reported conflicts mirror what sync.state exposes after this run.
        if let Some(conflicts) = update.conflicts.as_ref().filter(|list| !list.is_empty()) {
            result["conflicts"] = json!(conflicts);
        }
        let mut state_result = result.clone();
        if let Some(object) = state_result.as_object_mut() {
            object.remove("applied");
        }
        if let Err(error) = self.sync.finish(&state_result, update) {
            return SyncRun::default().result(
                at,
                Some(json!({ "code": error.code, "message": error.message })),
            );
        }
        result
    }
    pub(crate) fn transport(&self) -> crate::sync_transport::Transport {
        self.sync_transport.lock().map(|transport| transport.clone()).unwrap_or_default()
    }
    pub fn sync_transport_state(&self) -> Value {
        self.transport().public()
    }
    /// Partial update: absent fields stay, empty password keeps the stored one.
    pub fn sync_transport_set(&self, patch: &Value) -> Result<Value> {
        let mut transport = self.transport();
        if let Some(kind) = patch["kind"].as_str() {
            if !matches!(kind, "builtin-webdav" | "plugin") {
                return Err(PluginError::invalid("未知的存储位置"));
            }
            transport.kind = kind.into();
        }
        for (field, target) in [
            ("endpoint", &mut transport.endpoint),
            ("root", &mut transport.root),
            ("user", &mut transport.user),
            ("password", &mut transport.password),
        ] {
            if let Some(value) = patch[field].as_str() {
                if field == "password" && value.is_empty() {
                    continue;
                }
                *target = value.to_string();
            }
        }
        transport.validate()?;
        transport.save(&self.sync_transport_path)?;
        if let Ok(mut current) = self.sync_transport.lock() {
            *current = transport.clone();
        }
        Ok(transport.public())
    }
    pub async fn sync_transport_test(&self) -> Result<Value> {
        let transport = self.transport();
        if !transport.builtin() {
            return Err(PluginError::invalid("当前存储位置不是内置 WebDAV"));
        }
        transport.validate()?;
        let dav = crate::sync_transport::WebDav::new(self.builtin_network.clone(), transport);
        Ok(dav.test(&tokio_util::sync::CancellationToken::new()).await)
    }
    // Old key names stay behind after a rotation; the built-in transport can clean them up.
    async fn sync_transport_delete(&self, keys: &[String]) -> Result<()> {
        let transport = self.transport();
        if !transport.builtin() || keys.is_empty() {
            return Ok(());
        }
        crate::sync_transport::WebDav::new(self.builtin_network.clone(), transport)
            .delete(keys, &tokio_util::sync::CancellationToken::new())
            .await
    }
    async fn sync_call(
        &self,
        id: &str,
        method: &str,
        params: Value,
        request_id: &str,
    ) -> Result<Value> {
        let transport = self.transport();
        if transport.builtin() {
            return self.sync_builtin(transport, method, &params).await;
        }
        self.call(id, method, params, format!("{request_id}:{method}"))
            .await
    }
    async fn sync_builtin(
        &self,
        transport: crate::sync_transport::Transport,
        method: &str,
        params: &Value,
    ) -> Result<Value> {
        let dav = crate::sync_transport::WebDav::new(self.builtin_network.clone(), transport);
        let cancel = tokio_util::sync::CancellationToken::new();
        match method {
            "sync.list" => dav.list(&cancel).await,
            "sync.get" => {
                let keys = params["keys"]
                    .as_array()
                    .map(|items| items.iter().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>())
                    .unwrap_or_default();
                dav.get(&keys, &cancel).await
            }
            "sync.put" => {
                let records = params["records"].as_array().cloned().unwrap_or_default();
                dav.put(&records, &cancel).await
            }
            "sync.begin" => dav
                .begin(params["deviceId"].as_str().unwrap_or_default(), &cancel)
                .await
                .map(|_| json!({})),
            "sync.end" => dav.end(&cancel).await.map(|_| json!({})),
            other => Err(PluginError::new("UNSUPPORTED", format!("未知同步方法：{other}"))),
        }
    }
    async fn sync_remote_encryption(
        &self,
        plugin: &str,
        request_id: &str,
    ) -> Result<Option<Value>> {
        let result = self
            .sync_call(
                plugin,
                "sync.get",
                json!({ "keys": [crate::sync::ENCRYPTION_KEY] }),
                request_id,
            )
            .await?;
        Ok(result["records"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|record| record["key"] == crate::sync::ENCRYPTION_KEY)
            .and_then(|record| record.get("value"))
            .cloned())
    }
    async fn sync_execute(
        &self,
        request_id: &str,
        prefs: BTreeMap<String, Value>,
        mode: SyncMode,
    ) -> Result<SyncDone> {
        let state = self.sync.state();
        if !state.enabled {
            return Err(PluginError::new("UNSUPPORTED", "同步未启用"));
        }
        let builtin = self.transport().builtin();
        let plugin = if builtin {
            String::new()
        } else {
            state
                .plugin_id
                .clone()
                .ok_or_else(|| PluginError::new("UNSUPPORTED", "未选择同步插件"))?
        };
        if self.sync.secret().is_none() {
            return Err(PluginError::new("AUTH_REQUIRED", "请先设置同步口令"));
        }
        let methods = self.sync_methods(&plugin).await?;
        // Optional lock hooks. Only a lock this run actually took gets released.
        let locked = methods.iter().any(|method| method == "sync.begin");
        if locked {
            self.sync_call(
                &plugin,
                "sync.begin",
                json!({
                    "requestId": request_id,
                    "deviceId": state.device_id,
                    "mode": mode.name(),
                }),
                request_id,
            )
            .await?;
        }
        let round = self.sync_round(&plugin, &state, request_id, prefs, mode).await;
        if locked {
            // Best effort: a failed release never turns a finished run into a failure.
            let _ = self
                .sync_call(
                    &plugin,
                    "sync.end",
                    json!({ "requestId": request_id, "deviceId": state.device_id }),
                    request_id,
                )
                .await;
        }
        round
    }
    async fn sync_round(
        &self,
        plugin: &str,
        state: &crate::sync::State,
        request_id: &str,
        prefs: BTreeMap<String, Value>,
        mode: SyncMode,
    ) -> Result<SyncDone> {
        let plugin = plugin.to_string();
        let state = state.clone();
        let secret = self
            .sync
            .secret()
            .ok_or_else(|| PluginError::new("AUTH_REQUIRED", "请先设置同步口令"))?;
        let key = secret.bytes()?;
        let at = now();
        let mut run = SyncRun::default();
        let mut pushed_at = state.pushed_at.clone();
        let mut encryption_at = state.encryption_at;
        let mut remote_index: BTreeMap<String, u64> = BTreeMap::new();
        let mut cursor: Option<String> = None;
        // Upstream-friendly: at most three list pages per run.
        for _ in 0..3 {
            let mut params = json!({});
            if let Some(cursor) = &cursor {
                params["cursor"] = json!(cursor);
            }
            let page = self
                .sync_call(&plugin, "sync.list", params, request_id)
                .await?;
            for item in page["items"].as_array().into_iter().flatten() {
                if let (Some(entry), Some(updated)) =
                    (item["key"].as_str(), item["updatedAt"].as_u64())
                {
                    remote_index.insert(entry.to_string(), updated);
                }
            }
            cursor = page["next"].as_str().map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        // The passphrase check runs before any record write. Its remote record is plaintext and
        // its list timestamp is remembered, so an unchanged check costs no extra round trip.
        match remote_index.get(crate::sync::ENCRYPTION_KEY).copied() {
            Some(updated) if encryption_at == Some(updated) => {}
            Some(_) => {
                let encryption = self
                    .sync_remote_encryption(&plugin, request_id)
                    .await?
                    .ok_or_else(|| PluginError::internal("同步口令记录无效"))?;
                if !crate::sync::check_matches(&key, &encryption["check"]) {
                    return Err(PluginError::new("AUTH_INVALID", "同步口令不正确"));
                }
                encryption_at = remote_index.get(crate::sync::ENCRYPTION_KEY).copied();
            }
            None => {
                let record = json!({
                    "key": crate::sync::ENCRYPTION_KEY,
                    "updatedAt": at,
                    "deviceId": state.device_id,
                    "value": self.sync.encryption()?,
                });
                self.sync_call(
                    &plugin,
                    "sync.put",
                    json!({ "records": [record] }),
                    request_id,
                )
                .await?;
                encryption_at = Some(at);
                run.pushed += 1;
            }
        }
        let mut cache = state.cache.clone();
        let mut local = Vec::new();
        if state.scope.any_library() {
            for record in
                crate::sync::library_records(&self.library.snapshot()?, &state.device_id)?
            {
                if state.scope.allows(crate::sync::kind(&record.key)) {
                    local.push(record);
                }
            }
        }
        if state.scope.prefs {
            for (name, value) in &prefs {
                local.push(crate::sync::cache_record(
                    &mut cache,
                    format!("pref.app:{name}"),
                    value.clone(),
                    &state.device_id,
                    at,
                ));
            }
        }
        if state.scope.plugin_settings {
            for (logical, value) in self.sync_plugin_settings().await {
                local.push(crate::sync::cache_record(
                    &mut cache,
                    logical,
                    value,
                    &state.device_id,
                    at,
                ));
            }
        }
        if state.scope.installed {
            for (logical, value) in self.sync_installed().await {
                local.push(crate::sync::cache_record(
                    &mut cache,
                    logical,
                    value,
                    &state.device_id,
                    at,
                ));
            }
        }
        let tombstones = self.sync.tombstones();
        for (logical, tombstone) in &tombstones {
            local.push(crate::sync::Record::tombstone(
                logical,
                tombstone.updated_at,
                &tombstone.device_id,
            ));
        }
        let local_keys = local
            .iter()
            .map(|record| record.key.clone())
            .collect::<BTreeSet<_>>();
        if mode == SyncMode::Reset {
            // Remote keys are opaque, so every record is pulled once to learn its logical key.
            let remote_keys = remote_index.keys().cloned().collect::<Vec<_>>();
            let mut keys = local
                .iter()
                .filter(|record| !record.deleted)
                .map(|record| record.key.clone())
                .collect::<Vec<_>>();
            for chunk in remote_keys.chunks(crate::sync::BATCH) {
                keys.extend(
                    self.sync_logical_keys(&plugin, chunk, &key, request_id, &mut run)
                        .await?,
                );
            }
            keys.sort();
            keys.dedup();
            keys.retain(|logical| logical != crate::sync::ENCRYPTION_KEY);
            let records = keys
                .iter()
                .map(|logical| crate::sync::Record::tombstone(logical, at, &state.device_id))
                .collect::<Vec<_>>();
            let watermarks = self
                .sync_push(&plugin, &key, &records, request_id, &mut run)
                .await?;
            // Reset starts a fresh baseline: only the tombstones just written are watermarked.
            pushed_at.clear();
            for (logical, updated) in watermarks {
                pushed_at.insert(logical, at.max(updated));
            }
            self.sync.record_tombstones(keys)?;
            self.library.replace(crate::library::Data::default())?;
            cache.clear();
            self.sync.trim_tombstones()?;
            return Ok(SyncDone {
                run,
                pending: Some(Vec::new()),
                cache: Some(cache),
                pushed_at: Some(pushed_at),
                encryption_at,
                conflicts: Some(Vec::new()),
            });
        }
        if mode == SyncMode::Overwrite {
            let stamped = local
                .iter()
                .filter(|record| record.key != crate::sync::ENCRYPTION_KEY)
                .map(|record| crate::sync::Record {
                    updated_at: at,
                    device_id: state.device_id.clone(),
                    ..record.clone()
                })
                .collect::<Vec<_>>();
            for record in &stamped {
                if let Some(entry) = cache.get_mut(&record.key) {
                    entry.updated_at = at;
                    entry.device_id = state.device_id.clone();
                }
            }
            for (logical, updated) in self
                .sync_push(&plugin, &key, &stamped, request_id, &mut run)
                .await?
            {
                pushed_at.insert(logical, at.max(updated));
            }
            pushed_at.retain(|logical, _| local_keys.contains(logical));
            self.sync.trim_tombstones()?;
            return Ok(SyncDone {
                run,
                pending: None,
                cache: Some(cache),
                pushed_at: Some(pushed_at),
                encryption_at,
                conflicts: Some(Vec::new()),
            });
        }
        let mut known: BTreeMap<String, String> = BTreeMap::new();
        for record in &local {
            known.insert(crate::sync::opaque_key(&key, &record.key), record.key.clone());
        }
        // Watermark rule: a remote stamp not newer than the local watermark means no other device
        // touched the record, so it is not fetched. Unknown keys or stamps always pull.
        let mut wanted = Vec::new();
        for (opaque, updated) in &remote_index {
            if opaque == crate::sync::ENCRYPTION_KEY {
                continue;
            }
            let watermark = known
                .get(opaque)
                .and_then(|logical| pushed_at.get(logical).copied());
            match watermark {
                // updatedAt 0 means the plugin cannot tell, so the host pulls in full.
                Some(watermark) if *updated != 0 && *updated <= watermark => {}
                _ => wanted.push(opaque.clone()),
            }
        }
        let (share, leftover) = crate::sync::round_cap(wanted.len());
        run.remaining += leftover;
        wanted.truncate(share);
        let mut remote_seen: BTreeMap<String, crate::sync::Record> = BTreeMap::new();
        let mut remote_records = Vec::new();
        for chunk in wanted.chunks(crate::sync::BATCH) {
            let result = self
                .sync_call(
                    &plugin,
                    "sync.get",
                    json!({ "keys": chunk }),
                    request_id,
                )
                .await?;
            for raw in result["records"].as_array().into_iter().flatten() {
                let opaque = raw["key"].as_str().unwrap_or_default();
                let Some(payload) =
                    crate::sync::unseal(&key, opaque, &raw["value"]).filter(|_| {
                        crate::sync::within_limit(&raw["value"])
                    })
                else {
                    run.ignored += 1;
                    continue;
                };
                let Some(record) = crate::sync::remote_record(raw, payload) else {
                    run.ignored += 1;
                    continue;
                };
                pushed_at.insert(record.key.clone(), at.max(record.updated_at));
                remote_seen.insert(opaque.to_string(), record.clone());
                remote_records.push(record);
            }
        }
        // Plugin settings edited on both sides within a short window become an explicit
        // conflict; everything else keeps ordinary last-write-wins.
        let mut conflicts = state.conflicts.clone();
        if state.scope.plugin_settings {
            let mut detected = Vec::new();
            let mut agreed = BTreeSet::new();
            for remote in &remote_records {
                if remote.deleted || crate::sync::kind(&remote.key) != crate::sync::Kind::PrefPlugin
                {
                    continue;
                }
                let Some(local_record) = local
                    .iter()
                    .find(|record| record.key == remote.key && !record.deleted)
                else {
                    continue;
                };
                if local_record.value == remote.value {
                    agreed.insert(remote.key.clone());
                    continue;
                }
                if local_record.device_id == remote.device_id
                    || local_record.updated_at.abs_diff(remote.updated_at)
                        >= crate::sync::CONFLICT_WINDOW_MS
                {
                    continue;
                }
                let Some([plugin_id, setting_key]) =
                    serde_json::from_str::<[String; 2]>(
                        remote.key.trim_start_matches("pref.plugin:"),
                    )
                    .ok()
                else {
                    continue;
                };
                detected.push(json!({
                    "key": remote.key,
                    "pluginId": plugin_id,
                    "settingKey": setting_key,
                    "local": local_record.value.clone().unwrap_or(Value::Null),
                    "remote": remote.value.clone().unwrap_or(Value::Null),
                    "at": at,
                }));
            }
            for conflict in detected {
                conflicts.retain(|existing| existing["key"] != conflict["key"]);
                conflicts.push(conflict);
            }
            // Values that agree again need no attention.
            conflicts.retain(|conflict| {
                !conflict["key"]
                    .as_str()
                    .is_some_and(|key| agreed.contains(key))
            });
        }
        let merged = crate::sync::merge(&local, &remote_records, &tombstones);
        run.pulled += merged.pulled;
        run.removed += merged.removed;
        self.sync.drop_tombstones(&merged.resurrected)?;
        let pending = self
            .sync_apply(&merged.records, &state, &mut cache, &mut run, &prefs)
            .await?;
        if mode != SyncMode::Pull {
            let mut outgoing = Vec::new();
            for record in &merged.records {
                if record.key == crate::sync::ENCRYPTION_KEY {
                    continue;
                }
                let opaque = crate::sync::opaque_key(&key, &record.key);
                let differs = match remote_seen.get(&opaque) {
                    Some(remote) => {
                        remote.value != record.value
                            || remote.deleted != record.deleted
                            || record.updated_at > remote.updated_at
                    }
                    None => remote_index
                        .get(&opaque)
                        .is_none_or(|updated| *updated != record.updated_at),
                };
                if differs {
                    outgoing.push(record.clone());
                }
            }
            let (share, leftover) = crate::sync::round_cap(outgoing.len());
            run.remaining += leftover;
            outgoing.truncate(share);
            for (logical, updated) in self
                .sync_push(&plugin, &key, &outgoing, request_id, &mut run)
                .await?
            {
                pushed_at.insert(logical, at.max(updated));
            }
            self.sync.trim_tombstones()?;
        }
        let keep = local_keys
            .union(
                &merged
                    .records
                    .iter()
                    .map(|record| record.key.clone())
                    .collect::<BTreeSet<_>>(),
            )
            .cloned()
            .collect::<BTreeSet<_>>();
        pushed_at.retain(|logical, _| keep.contains(logical));
        Ok(SyncDone {
            run,
            pending: Some(pending),
            cache: Some(cache),
            pushed_at: Some(pushed_at),
            encryption_at,
            conflicts: Some(conflicts),
        })
    }
    async fn sync_logical_keys(
        &self,
        plugin: &str,
        keys: &[String],
        key: &[u8; 32],
        request_id: &str,
        run: &mut SyncRun,
    ) -> Result<Vec<String>> {
        let result = self
            .sync_call(plugin, "sync.get", json!({ "keys": keys }), request_id)
            .await?;
        let mut out = Vec::new();
        for raw in result["records"].as_array().into_iter().flatten() {
            let opaque = raw["key"].as_str().unwrap_or_default();
            match crate::sync::unseal(key, opaque, &raw["value"]) {
                Some(payload) => out.push(payload.key),
                None => run.ignored += 1,
            }
        }
        Ok(out)
    }
    async fn sync_push(
        &self,
        plugin: &str,
        key: &[u8; 32],
        records: &[crate::sync::Record],
        request_id: &str,
        run: &mut SyncRun,
    ) -> Result<Vec<(String, u64)>> {
        let mut pushed = Vec::new();
        let mut batch = Vec::new();
        let mut bytes = 0;
        for record in records {
            let value = match crate::sync::envelope(record, key) {
                Ok(value) => value,
                Err(error) if error.code == "UNSUPPORTED" => {
                    run.ignored += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let size = serde_json::to_vec(&value).map_or(usize::MAX, |bytes| bytes.len());
            if batch.len() == crate::sync::BATCH || bytes + size > crate::sync::BATCH_BYTES {
                pushed.extend(
                    self.sync_flush(plugin, request_id, std::mem::take(&mut batch), run)
                        .await?,
                );
                bytes = 0;
            }
            bytes += size;
            batch.push((record.key.clone(), record.updated_at, value));
        }
        if !batch.is_empty() {
            pushed.extend(self.sync_flush(plugin, request_id, batch, run).await?);
        }
        Ok(pushed)
    }
    // Returns the keys the plugin accepted, so watermarks only advance for written records.
    async fn sync_flush(
        &self,
        plugin: &str,
        request_id: &str,
        batch: Vec<(String, u64, Value)>,
        run: &mut SyncRun,
    ) -> Result<Vec<(String, u64)>> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let count = batch.len();
        let records = batch
            .iter()
            .map(|(_, _, value)| value.clone())
            .collect::<Vec<_>>();
        let result = self
            .sync_call(plugin, "sync.put", json!({ "records": records }), request_id)
            .await?;
        let ignored = result["ignored"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["key"].as_str().map(String::from))
            .collect::<Vec<_>>();
        run.pushed += count.saturating_sub(ignored.len());
        run.ignored += ignored.len();
        Ok(batch
            .into_iter()
            .filter(|(_, _, value)| {
                !ignored.contains(&value["key"].as_str().unwrap_or_default().to_string())
            })
            .map(|(logical, updated, _)| (logical, updated))
            .collect())
    }
    async fn sync_plugin_settings(&self) -> Vec<(String, Value)> {
        let plugins = self.sync_plugin_list().await;
        let mut out = Vec::new();
        for plugin in plugins {
            let plugin = plugin.lock().await;
            let meta = &plugin.entry.meta;
            let settings = Self::settings(&plugin.entry);
            for setting in &meta.settings {
                let (Some(name), Some(kind)) = (setting["key"].as_str(), setting["type"].as_str())
                else {
                    continue;
                };
                if kind == "password" {
                    continue;
                }
                let Some(value) = settings.get(name) else {
                    continue;
                };
                let logical = serde_json::to_string(&json!([meta.id, name])).unwrap();
                out.push((format!("pref.plugin:{logical}"), value.clone()));
            }
        }
        out
    }
    async fn sync_installed(&self) -> Vec<(String, Value)> {
        let plugins = self.sync_plugin_list().await;
        let mut out = Vec::new();
        for plugin in plugins {
            let plugin = plugin.lock().await;
            let meta = &plugin.entry.meta;
            let mut value = json!({ "id": meta.id, "name": meta.name, "version": meta.version });
            if let Some(source) = &plugin.entry.source {
                value["source"] = json!(source);
            }
            if let Some(url) = &meta.update_url {
                value["updateUrl"] = json!(url);
            }
            out.push((format!("plugin.installed:{}", meta.id), value));
        }
        out
    }
    async fn sync_plugin_list(&self) -> Vec<Arc<tokio::sync::Mutex<Installed>>> {
        self.plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>()
    }
    // Write merged records back: library whole-batch replace, prefs returned to the UI,
    // plugin settings applied after per-setting validation, install list only for the pending view.
    async fn sync_apply(
        &self,
        records: &[crate::sync::Record],
        state: &crate::sync::State,
        cache: &mut BTreeMap<String, crate::sync::Cached>,
        run: &mut SyncRun,
        current: &BTreeMap<String, Value>,
    ) -> Result<Vec<Value>> {
        if state.scope.any_library() {
            // Disabled record kinds keep their local values instead of being wiped.
            let mut data = self.library.snapshot()?;
            let merged = crate::sync::library_data(records)?;
            crate::sync::apply_library(&mut data, &merged, &state.scope)?;
            self.library.replace(data)?;
        }
        let mut installed = Vec::new();
        for plugin in self.sync_plugin_list().await {
            installed.push(plugin.lock().await.entry.meta.id.clone());
        }
        let mut prefs = serde_json::Map::new();
        let mut settings: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
        let mut pending = Vec::new();
        for record in records {
            let kind = crate::sync::kind(&record.key);
            if record.deleted {
                cache.remove(&record.key);
                continue;
            }
            let Some(value) = &record.value else { continue };
            match kind {
                crate::sync::Kind::PrefApp => {
                    prefs.insert(
                        record.key.trim_start_matches("pref.app:").into(),
                        value.clone(),
                    );
                }
                crate::sync::Kind::PrefPlugin => {
                    match serde_json::from_str::<[String; 2]>(
                        record.key.trim_start_matches("pref.plugin:"),
                    ) {
                        Ok([id, name]) => {
                            settings.entry(id).or_default().insert(name, value.clone());
                        }
                        Err(_) => run.ignored += 1,
                    }
                }
                crate::sync::Kind::Installed => {
                    match value["id"].as_str() {
                        Some(id) if !installed.iter().any(|installed| installed == id) => {
                            pending.push(value.clone())
                        }
                        Some(_) => {}
                        None => run.ignored += 1,
                    }
                }
                _ => continue,
            }
            cache.insert(
                record.key.clone(),
                crate::sync::Cached {
                    value: Some(value.clone()),
                    updated_at: record.updated_at,
                    device_id: record.device_id.clone(),
                },
            );
        }
        // The UI only reloads preference providers for values that actually changed.
        prefs.retain(|name, value| current.get(name) != Some(value));
        if state.scope.prefs && !prefs.is_empty() {
            run.applied = Some(json!({ "appPrefs": prefs }));
        }
        if state.scope.plugin_settings {
            self.sync_apply_settings(settings, run).await?;
        }
        Ok(if state.scope.installed { pending } else { Vec::new() })
    }
    async fn sync_apply_settings(
        &self,
        settings: BTreeMap<String, BTreeMap<String, Value>>,
        run: &mut SyncRun,
    ) -> Result<()> {
        let mut touched = false;
        for (id, values) in settings {
            let Some(plugin) = self.plugins.read().await.get(&id).cloned() else {
                // Remote records stay until the plugin is installed here.
                continue;
            };
            let changed = {
                let mut plugin = plugin.lock().await;
                let mut changed = false;
                for (name, value) in values {
                    let setting = plugin
                        .entry
                        .meta
                        .settings
                        .iter()
                        .find(|setting| setting["key"] == json!(name))
                        .cloned();
                    let Some(setting) = setting else {
                        run.ignored += 1;
                        continue;
                    };
                    if setting["type"] == json!("password") {
                        run.ignored += 1;
                        continue;
                    }
                    if model::validate_setting(&setting, &value).is_err() {
                        run.ignored += 1;
                        continue;
                    }
                    if plugin.entry.settings.get(&name) != Some(&value) {
                        plugin.entry.settings.insert(name, value);
                        changed = true;
                    }
                }
                if changed {
                    if let Some(worker) = plugin.worker.take() {
                        worker.stop();
                    }
                    self.sessions.release_plugin(&id);
                    plugin.error = None;
                    plugin.revision = uuid::Uuid::new_v4().to_string();
                }
                changed
            };
            touched |= changed;
        }
        if touched {
            self.save().await?;
        }
        Ok(())
    }
}
impl Drop for PluginManager {
    fn drop(&mut self) {
        if let Ok(all) = self.plugins.try_read() {
            for p in all.values() {
                if let Ok(p) = p.try_lock() {
                    if let Some(w) = &p.worker {
                        w.stop();
                    }
                }
            }
        }
    }
}
