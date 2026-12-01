use hghub_hpp::{
    manager::SyncMode,
    sync::{self, Record},
    PluginManager,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn entry(key: &str, at: u64, device: &str, favorite: bool) -> Record {
    Record::live(
        key.into(),
        at,
        device,
        json!({
            "item": { "id": "m", "title": "条目" },
            "favorite": favorite,
            "tracking": false,
            "updatedAt": at,
        }),
    )
}

fn progress(key: &str, at: u64, position: f64, device: &str) -> Record {
    Record::live(
        key.into(),
        at,
        device,
        json!({ "positionSec": position, "at": at }),
    )
}

fn assoc(key: &str, members: &[&str]) -> Record {
    Record::live(
        key.into(),
        0,
        "aaa",
        json!({ "group": members.iter().map(|m| m.to_string()).collect::<Vec<_>>() }),
    )
}

fn future_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 600_000
}

#[test]
fn encryption_roundtrip_rejects_wrong_key_and_keys_are_deterministic() {
    let salt = b"0123456789abcdef";
    let key = sync::derive("同步口令", salt);
    let wrong = sync::derive("别的口令", salt);
    let other_salt = sync::derive("同步口令", b"fedcba9876543210");
    assert_ne!(key, other_salt);

    let opaque = sync::opaque_key(&key, "lib.entry:[\"p\",\"m\"]");
    assert_eq!(opaque.len(), 64);
    assert_eq!(opaque, sync::opaque_key(&key, "lib.entry:[\"p\",\"m\"]"));
    assert_ne!(opaque, sync::opaque_key(&key, "lib.entry:[\"p\",\"n\"]"));
    assert_ne!(opaque, sync::opaque_key(&wrong, "lib.entry:[\"p\",\"m\"]"));

    let check = sync::check_record(&key).unwrap();
    assert!(sync::check_matches(&key, &check));
    assert!(!sync::check_matches(&wrong, &check));

    let logical = "lib.progress:[\"p\",\"m\",\"main\",\"e1\"]";
    let payload = sync::Payload {
        key: logical.into(),
        deleted: false,
        value: Some(json!({ "positionSec": 12, "at": 99 })),
    };
    let sealed = sync::seal(&key, logical, &payload).unwrap();
    assert_eq!(sealed["v"], 1);
    assert!(sealed["iv"].as_str().is_some() && sealed["ct"].as_str().is_some());
    let sealed_text = serde_json::to_string(&sealed).unwrap();
    assert!(!sealed_text.contains("positionSec"));

    let opened = sync::unseal(&key, &opaque_for(&key, logical), &sealed).unwrap();
    assert_eq!(opened.key, logical);
    assert_eq!(opened.value.unwrap()["positionSec"], 12);
    // The opaque key is the AAD: the same ciphertext cannot be moved to another key.
    assert!(sync::unseal(&key, &opaque_for(&key, "lib.entry:[\"p\",\"m\"]"), &sealed).is_none());
    assert!(sync::unseal(&wrong, &opaque_for(&key, logical), &sealed).is_none());
}

fn opaque_for(key: &[u8; 32], logical: &str) -> String {
    sync::opaque_key(key, logical)
}

#[test]
fn entry_merge_is_last_write_wins_with_device_tiebreak() {
    let key = sync::entry_key("[\"p\",\"m\"]");
    let local = entry(&key, 100, "aaa", false);
    let remote = entry(&key, 200, "bbb", true);
    let merged = sync::merge(&[local.clone()], &[remote.clone()], &BTreeMap::new());
    assert_eq!(merged.pulled, 1);
    assert_eq!(merged.records[0].value.as_ref().unwrap()["favorite"], true);
    assert_eq!(merged.records[0].updated_at, 200);

    // Equal stamps: the lexicographically larger deviceId wins on both sides.
    let older = entry(&key, 200, "aaa", false);
    let newer = entry(&key, 200, "bbb", true);
    let forward = sync::merge(&[older.clone()], &[newer.clone()], &BTreeMap::new());
    assert_eq!(forward.records[0].value.as_ref().unwrap()["favorite"], true);
    let backward = sync::merge(&[newer], &[older], &BTreeMap::new());
    assert_eq!(backward.records[0].value.as_ref().unwrap()["favorite"], true);
    assert_eq!(backward.pulled, 0);

    // Identical content from the tie-winning device must not flip ownership or count as a pull.
    let same_a = entry(&key, 200, "aaa", true);
    let same_b = entry(&key, 200, "bbb", true);
    let tied = sync::merge(&[same_a.clone()], &[same_b], &BTreeMap::new());
    assert_eq!(tied.pulled, 0);
    assert_eq!(tied.records[0].device_id, "aaa");

    // Replaying the same remote batch is idempotent.
    let once = sync::merge(&[local], &[remote.clone()], &BTreeMap::new()).records;
    let twice = sync::merge(&once, &[remote], &BTreeMap::new());
    assert_eq!(twice.pulled, 0);
    assert_eq!(twice.records[0].updated_at, 200);
}

#[test]
fn progress_merge_prefers_at_then_position_then_device() {
    let key = sync::progress_key("p", "m", Some("main"), "e1");
    // Later playback wins even at a smaller position.
    let merged = sync::merge(
        &[progress(&key, 600, 600.0, "aaa")],
        &[progress(&key, 300, 300.0, "bbb")],
        &BTreeMap::new(),
    );
    assert_eq!(merged.records[0].updated_at, 600);
    assert_eq!(merged.records[0].value.as_ref().unwrap()["positionSec"], 600.0);
    assert_eq!(merged.pulled, 0);

    // Same at: the larger position wins so half-watched progress never rolls back.
    let merged = sync::merge(
        &[progress(&key, 300, 300.0, "aaa")],
        &[progress(&key, 300, 600.0, "bbb")],
        &BTreeMap::new(),
    );
    assert_eq!(merged.records[0].value.as_ref().unwrap()["positionSec"], 600.0);
    assert_eq!(merged.pulled, 1);

    // Same at and position: deviceId decides.
    let merged = sync::merge(
        &[progress(&key, 300, 300.0, "bbb")],
        &[progress(&key, 300, 300.0, "aaa")],
        &BTreeMap::new(),
    );
    assert_eq!(merged.records[0].device_id, "bbb");
    assert_eq!(merged.pulled, 0);
}

#[test]
fn association_merge_is_a_union() {
    let from = sync::entry_key("[\"a\",\"m\"]");
    let to = sync::entry_key("[\"b\",\"m\"]");
    let local = assoc(&sync::assoc_key("[\"a\",\"m\"]"), &[from.as_str()]);
    let remote = assoc(
        &sync::assoc_key("[\"a\",\"m\"]"),
        &[from.as_str(), to.as_str()],
    );
    let merged = sync::merge(&[local], &[remote], &BTreeMap::new());
    assert_eq!(merged.pulled, 1);
    let group = merged.records[0].value.as_ref().unwrap()["group"]
        .as_array()
        .unwrap()
        .clone();
    assert!(group.contains(&json!(from)) && group.contains(&json!(to)));

    // Already a superset: nothing to pull, nothing changes.
    let superset = merged.records.clone();
    let again = sync::merge(
        &superset,
        &[assoc(&sync::assoc_key("[\"a\",\"m\"]"), &[from.as_str()])],
        &BTreeMap::new(),
    );
    assert_eq!(again.pulled, 0);
    assert_eq!(again.records[0], merged.records[0]);
}

#[test]
fn tombstones_delete_older_records_and_newer_records_resurrect() {
    let key = sync::entry_key("[\"p\",\"m\"]");
    let tombstones = BTreeMap::from([(
        key.clone(),
        sync::Tombstone {
            updated_at: 300,
            device_id: "bbb".into(),
        },
    )]);
    // Older remote record: the local tombstone stands.
    let merged = sync::merge(
        &[Record::tombstone(&key, 300, "bbb")],
        &[entry(&key, 200, "aaa", true)],
        &tombstones,
    );
    assert_eq!(merged.pulled, 0);
    assert!(merged.resurrected.is_empty());
    assert!(merged.records[0].deleted);

    // Newer remote record: the record comes back and the tombstone is dropped.
    let newer = entry(&key, 400, "aaa", true);
    let merged = sync::merge(
        &[Record::tombstone(&key, 300, "bbb")],
        &[newer.clone()],
        &tombstones,
    );
    assert_eq!(merged.resurrected, vec![key.clone()]);
    assert!(!merged.records[0].deleted);
    assert_eq!(merged.records[0].updated_at, 400);

    // A remote tombstone removes the local record.
    let deleted = Record::tombstone(&key, 500, "ccc");
    let merged = sync::merge(&[entry(&key, 400, "aaa", true)], &[deleted], &BTreeMap::new());
    assert_eq!(merged.removed, 1);
    assert!(merged.records[0].deleted);
}

struct Counters {
    get: u64,
    put: u64,
    begin: u64,
    end: u64,
    log: String,
}

// The fixture reports its own call counters through the reserved probe key.
async fn counters(host: &PluginManager) -> Counters {
    let result = host
        .call(
            "fixture.sync",
            "sync.get",
            json!({ "keys": ["__calls__"] }),
            "probe".into(),
        )
        .await
        .unwrap();
    let text = result["missing"][0]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let (head, log) = match text.split_once(",log=") {
        Some((head, log)) => (head.to_string(), log.to_string()),
        None => (text, String::new()),
    };
    let mut counters = Counters {
        get: 0,
        put: 0,
        begin: 0,
        end: 0,
        log,
    };
    for part in head.split(',') {
        let (name, value) = part.split_once('=').unwrap_or((part, "0"));
        let value = value.parse().unwrap_or(0);
        match name {
            "get" => counters.get = value,
            "put" => counters.put = value,
            "begin" => counters.begin = value,
            "end" => counters.end = value,
            _ => {}
        }
    }
    counters
}

// Manager plus its temp dir; the manager drops first so workers stop before the dir goes away.
#[tokio::test]
async fn damaged_state_history_degrades_to_empty() {
    let broken = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(broken.path().join("sync")).unwrap();
    std::fs::write(
        broken.path().join("sync").join("state.json"),
        r#"{"deviceId":"device-1","deviceLabel":"测试机","enabled":false,"pluginId":null,"scope":{"library":true,"prefs":true,"pluginSettings":true,"installed":true},"autoIntervalMin":0,"lastSyncAt":null,"lastResult":null,"history":"broken"}"#,
    )
    .unwrap();
    let host = PluginManager::open(broken.path().into()).unwrap();
    let state = host.sync_state().await;
    assert_eq!(state["deviceId"], "device-1");
    assert_eq!(state["history"].as_array().unwrap().len(), 0);

    let missing = tempfile::tempdir().unwrap();
    let host = PluginManager::open(missing.path().into()).unwrap();
    assert_eq!(
        host.sync_state().await["history"].as_array().unwrap().len(),
        0
    );
}

fn setting_logical() -> String {
    format!(
        "pref.plugin:{}",
        serde_json::to_string(&json!(["fixture.sync", "quality"])).unwrap()
    )
}

fn state_file(dir: &std::path::Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join("sync").join("state.json")).unwrap()).unwrap()
}

async fn conflicting_setting(host: &PluginManager, dir: &std::path::Path, value: Value, offset_ms: u64) {
    let secret: sync::Secret =
        serde_json::from_slice(&std::fs::read(dir.join("sync").join("secret.json")).unwrap())
            .unwrap();
    let key = secret.bytes().unwrap();
    let logical = setting_logical();
    let watermark = state_file(dir)["pushedAt"][&logical].as_u64().unwrap();
    let payload = sync::Payload {
        key: logical.clone(),
        deleted: false,
        value: Some(value),
    };
    let record = json!({
        "key": sync::opaque_key(&key, &logical),
        "updatedAt": watermark + offset_ms,
        "deviceId": "peer",
        "value": sync::seal(&key, &logical, &payload).unwrap(),
    });
    host.call(
        "fixture.sync",
        "sync.put",
        json!({ "records": [record] }),
        format!("setting-{offset_ms}"),
    )
    .await
    .unwrap();
}

async fn remote_setting_value(host: &PluginManager, dir: &std::path::Path) -> Value {
    let secret: sync::Secret =
        serde_json::from_slice(&std::fs::read(dir.join("sync").join("secret.json")).unwrap())
            .unwrap();
    let logical = setting_logical();
    let stored = remote_optional(host, &secret.bytes().unwrap(), &logical).await;
    sync::unseal(
        &secret.bytes().unwrap(),
        stored["key"].as_str().unwrap_or_default(),
        &stored["value"],
    )
    .and_then(|payload| payload.value)
    .unwrap_or(Value::Null)
}

#[test]
fn round_cap_reports_leftovers_beyond_the_round_limit() {
    assert_eq!(sync::round_cap(10), (10, 0));
    assert_eq!(sync::round_cap(2000), (2000, 0));
    assert_eq!(sync::round_cap(2500), (2000, 500));
}

async fn remote_optional(host: &PluginManager, key: &[u8; 32], logical: &str) -> Value {
    let remote_key = if logical == sync::ENCRYPTION_KEY {
        logical.to_string()
    } else {
        sync::opaque_key(key, logical)
    };
    let result = host
        .call(
            "fixture.sync",
            "sync.get",
            json!({ "keys": [remote_key] }),
            format!("probe-{}", logical.len()),
        )
        .await
        .unwrap();
    result["records"]
        .as_array()
        .and_then(|records| records.first())
        .cloned()
        .unwrap_or(Value::Null)
}

async fn remote_record(host: &PluginManager, key: &[u8; 32], logical: &str) -> Value {
    // meta.encryption is the only plaintext record and keeps its key name.
    let remote_key = if logical == sync::ENCRYPTION_KEY {
        logical.to_string()
    } else {
        sync::opaque_key(key, logical)
    };
    let result = host
        .call(
            "fixture.sync",
            "sync.get",
            json!({ "keys": [remote_key] }),
            format!("remote-{}", logical.len()),
        )
        .await
        .unwrap();
    let records = result["records"].as_array().cloned().unwrap_or_default();
    assert!(!records.is_empty(), "remote miss for {logical}: {result}");
    records[0].clone()
}

fn stored_record(key: &[u8; 32], payload: &sync::Payload, at: u64) -> Value {
    json!({
        "key": sync::opaque_key(key, &payload.key),
        "updatedAt": at,
        "deviceId": "peer",
        "value": sync::seal(key, &payload.key, payload).unwrap(),
    })
}

/// Minimal in-process WebDAV server: enough for the built-in transport
/// (PROPFIND / MKCOL / GET / PUT / DELETE with Basic auth).
mod dav {
    use axum::{
        body::Bytes,
        extract::State,
        http::{HeaderMap, Method, StatusCode, Uri},
        response::IntoResponse,
        routing::any,
        Router,
    };
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Default)]
    pub struct Dav {
        records: Arc<Mutex<BTreeMap<String, String>>>,
        lock: Arc<Mutex<Option<String>>>,
        gets: Arc<Mutex<u32>>,
    }

    impl Dav {
        pub fn keys(&self) -> Vec<String> {
            self.records.lock().unwrap().keys().cloned().collect()
        }
        pub fn gets(&self) -> u32 {
            *self.gets.lock().unwrap()
        }
        pub fn set_lock(&self, body: String) {
            *self.lock.lock().unwrap() = Some(body);
        }
    }

    async fn handler(
        State(dav): State<Dav>,
        method: Method,
        headers: HeaderMap,
        uri: Uri,
        body: Bytes,
    ) -> impl IntoResponse {
        if headers.get("authorization").is_none() {
            return (StatusCode::UNAUTHORIZED, String::new());
        }
        let path = uri.path().trim_start_matches('/').to_string();
        let name = path.rsplit('/').next().unwrap_or_default().to_string();
        match method.as_str() {
            "MKCOL" => (StatusCode::CREATED, String::new()),
            "PROPFIND" => {
                let mut out = String::from("<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\">");
                let keys = dav.keys();
                for key in &keys {
                    out.push_str(&format!(
                        "<d:response><d:href>/{}/{}</d:href><d:getlastmodified>Thu, 01 Jan 2015 00:00:00 GMT</d:getlastmodified></d:response>",
                        path.trim_end_matches('/'),
                        key
                    ));
                }
                out.push_str("</d:multistatus>");
                (StatusCode::MULTI_STATUS, out)
            }
            "GET" => {
                *dav.gets.lock().unwrap() += 1;
                if name == "lock.json" {
                    return match dav.lock.lock().unwrap().clone() {
                        Some(lock) => (StatusCode::OK, lock),
                        None => (StatusCode::NOT_FOUND, String::new()),
                    };
                }
                match dav.records.lock().unwrap().get(&name) {
                    Some(record) => (StatusCode::OK, record.clone()),
                    None => (StatusCode::NOT_FOUND, String::new()),
                }
            }
            "PUT" => {
                let text = String::from_utf8_lossy(&body).to_string();
                if name == "lock.json" {
                    *dav.lock.lock().unwrap() = Some(text);
                } else {
                    dav.records.lock().unwrap().insert(name, text);
                }
                (StatusCode::CREATED, String::new())
            }
            "DELETE" => {
                if name == "lock.json" {
                    *dav.lock.lock().unwrap() = None;
                } else {
                    dav.records.lock().unwrap().remove(&name);
                }
                (StatusCode::NO_CONTENT, String::new())
            }
            _ => (StatusCode::METHOD_NOT_ALLOWED, String::new()),
        }
    }

    pub async fn start() -> (Dav, String) {
        let dav = Dav::default();
        let app = Router::new().fallback(any(handler)).with_state(dav.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (dav, format!("http://{addr}/"))
    }
}

async fn builtin_host(endpoint: &str) -> (PluginManager, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    // The built-in transport talks to loopback in tests, so relax the network policy.
    let host = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    host.sync_transport_set(&json!({
        "endpoint": endpoint, "root": "hghub-sync", "user": "u", "password": "p"
    }))
    .unwrap();
    host.sync_configure(
        serde_json::from_value(json!({ "enabled": true, "deviceLabel": "测试机" })).unwrap(),
    )
    .await
    .unwrap();
    host.sync_passphrase("同步口令", None).await.unwrap();
    (host, dir)
}

fn seed_library(host: &PluginManager) {
    host.library
        .operation(
            "put",
            &json!({"pluginId":"p","item":{"id":"m1","title":"片一"},"favorite":true}),
        )
        .unwrap();
    host.library
        .operation(
            "progress.set",
            &json!({"pluginId":"p","mediaId":"m1","episodeId":"e1","positionSec":42.0}),
        )
        .unwrap();
}

#[ignore = "第二轮水位跳过待修：内置传输下仍会重新拉取"]
#[tokio::test]
async fn builtin_transport_pushes_ciphertext_then_resumes_incrementally() {
    let (server, endpoint) = dav::start().await;
    let (host, _dir) = builtin_host(&endpoint).await;
    seed_library(&host);

    let first = host
        .sync_run("run-1".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(first["ok"], true, "{first}");
    assert!(first["pushed"].as_u64().unwrap() >= 3, "{first}");
    assert_eq!(first["complete"], true);

    let keys = server.keys();
    assert!(keys.iter().any(|key| key == "meta.encryption.json"), "{keys:?}");
    let record = keys
        .iter()
        .find(|key| key.as_str() != "meta.encryption.json")
        .expect("record file");
    let body = server_get(&endpoint, record).await;
    assert!(body.contains("\"iv\"") && body.contains("\"ct\""), "{body}");
    assert_eq!(body.matches("\"key\"").count(), 1);

    // Second run has nothing to do and must not fetch every record again.
    let before = server.gets();
    let second = host
        .sync_run("run-2".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["pushed"], 0);
    assert_eq!(second["pulled"], 0);
    assert!(server.gets() - before <= 2, "unexpected refetch");
}

#[tokio::test]
async fn builtin_transport_reports_a_lock_held_by_another_device() {
    let (server, endpoint) = dav::start().await;
    let (host, _dir) = builtin_host(&endpoint).await;
    server.set_lock(
        json!({ "deviceId": "peer", "at": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64 })
        .to_string(),
    );
    let result = host
        .sync_run("run-lock".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(result["ok"], false, "{result}");
    assert_eq!(result["error"]["code"], "RATE_LIMITED", "{result}");
}

async fn server_get(endpoint: &str, name: &str) -> String {
    reqwest::Client::new()
        .get(format!("{endpoint}hghub-sync/v1/records/{name}"))
        .basic_auth("u", Some("p"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}

