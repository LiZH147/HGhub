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

#[tokio::test]
async fn manager_sync_pushes_ciphertext_and_pulls_remote_changes() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::open(dir.path().into()).unwrap();
    let code = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/sync-memory.js"
    ))
    .unwrap();
    let info = host.import_code(code, None, false).await.unwrap();
    assert_eq!(info.meta.kind, "sync");
    assert_eq!(info.status, "ready");
    assert!(info.methods.iter().any(|method| method == "sync.list"));

    host.sync_transport_set(&json!({ "kind": "plugin" })).unwrap();
    let configure = |patch: Value| -> sync::Config { serde_json::from_value(patch).unwrap() };
    let state = host
        .sync_configure(configure(json!({
            "pluginId": "fixture.sync",
            "enabled": true,
            "deviceLabel": "测试机",
        })))
        .await
        .unwrap();
    assert_eq!(state["enabled"], true);
    assert_eq!(state["passphraseSet"], false);

    // No passphrase yet: business failure, not a thrown error.
    let result = host
        .sync_run("run-1".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"]["code"], "AUTH_REQUIRED");

    let state = host.sync_passphrase("同步口令", None).await.unwrap();
    assert_eq!(state["passphraseSet"], true);
    let secret: sync::Secret = serde_json::from_slice(
        &std::fs::read(dir.path().join("sync").join("secret.json")).unwrap(),
    )
    .unwrap();
    let key = secret.bytes().unwrap();
    assert_eq!(secret.iterations, 120_000);

    host.library
        .operation(
            "put",
            &json!({"pluginId":"fixture.content","item":{"id":"m1","title":"片一"},"favorite":true}),
        )
        .unwrap();
    host.library
        .operation(
            "progress.set",
            &json!({"pluginId":"fixture.content","mediaId":"m1","playlistId":"main","episodeId":"e1","positionSec":120}),
        )
        .unwrap();

    let result = host
        .sync_run("run-2".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(result["ok"], true, "{result}");
    assert!(result["pushed"].as_u64().unwrap() >= 2, "{result}");

    // Remote records exist, are sealed, and the logical key never leaves the host in clear.
    let entry_logical = sync::entry_key("[\"fixture.content\",\"m1\"]");
    let stored = remote_record(&host, &key, &entry_logical).await;
    let sealed = &stored["value"];
    assert_eq!(sealed["v"], 1);
    assert!(sealed["iv"].as_str().is_some() && sealed["ct"].as_str().is_some());
    assert!(!serde_json::to_string(sealed).unwrap().contains("lib.entry"));
    assert!(sync::unseal(&key, stored["key"].as_str().unwrap(), sealed).is_some());

    let encryption = remote_record(&host, &key, sync::ENCRYPTION_KEY).await;
    assert_eq!(encryption["value"]["v"], 1);
    assert_eq!(encryption["value"]["iterations"], 120_000);
    assert!(encryption["value"]["salt"].as_str().is_some());
    assert!(encryption["value"]["check"]["ct"].as_str().is_some());

    // Another device wrote a newer entry, a newer progress and one corrupt record.
    let at = future_ms();
    let entry_payload = sync::Payload {
        key: sync::entry_key("[\"fixture.content\",\"m2\"]"),
        deleted: false,
        value: Some(json!({
            "item": { "id": "m2", "title": "片二" },
            "favorite": true,
            "tracking": false,
            "updatedAt": at,
        })),
    };
    let progress_payload = sync::Payload {
        key: sync::progress_key("fixture.content", "m2", Some("main"), "e9"),
        deleted: false,
        value: Some(json!({ "positionSec": 55, "at": at + 1 })),
    };
    // The envelope clock mirrors the payload clock, exactly as the host writes them.
    let mut records = vec![
        stored_record(&key, &entry_payload, at + 2),
        stored_record(&key, &progress_payload, at + 1),
    ];
    let broken = sync::entry_key("[\"fixture.content\",\"bad\"]");
    records.push(json!({
        "key": sync::opaque_key(&key, &broken),
        "updatedAt": at + 4,
        "deviceId": "peer",
        "value": { "v": 1, "iv": "AAAAAAAAAAAAAAAA", "ct": "AAAAAAAA" },
    }));
    host.call(
        "fixture.sync",
        "sync.put",
        json!({ "records": records }),
        "run-3".into(),
    )
    .await
    .unwrap();

    let result = host
        .sync_run("run-4".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["pulled"], 2, "{result}");
    // The corrupt record is counted and skipped; the rest still applies.
    assert_eq!(result["ignored"], 1, "{result}");
    let pulled = host
        .library
        .operation("get", &json!({"pluginId":"fixture.content","mediaId":"m2"}))
        .unwrap();
    assert_eq!(pulled["item"]["title"], "片二");
    assert_eq!(pulled["lastProgress"]["positionSec"].as_f64(), Some(55.0));

    // Local change: the newer position is pushed back and only that record moves.
    host.library
        .operation(
            "progress.set",
            &json!({"pluginId":"fixture.content","mediaId":"m1","playlistId":"main","episodeId":"e1","positionSec":600}),
        )
        .unwrap();
    let result = host
        .sync_run("run-5".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(result["ok"], true, "{result}");
    // progress.set also bumps the entry timestamp, so the entry record moves with the progress.
    assert_eq!(result["pushed"], 2, "{result}");
    let progress_logical = sync::progress_key("fixture.content", "m1", Some("main"), "e1");
    let stored = remote_record(&host, &key, &progress_logical).await;
    let payload = sync::unseal(&key, stored["key"].as_str().unwrap(), &stored["value"]).unwrap();
    assert_eq!(payload.value.unwrap()["positionSec"], 600.0);

    // Idempotent: nothing to push or pull, only the corrupt record is still counted.
    let result = host
        .sync_run("run-6".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["pushed"], 0, "{result}");
    assert_eq!(result["pulled"], 0, "{result}");
    assert_eq!(result["ignored"], 1, "{result}");
    let state = host.sync_state().await;
    assert_eq!(state["lastResult"]["ok"], true);
    assert_eq!(state["lastSyncAt"].as_u64().is_some(), true);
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
async fn synced() -> (PluginManager, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::open(dir.path().into()).unwrap();
    let code = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/sync-memory.js"
    ))
    .unwrap();
    host.import_code(code, None, false).await.unwrap();
    host.sync_transport_set(&json!({ "kind": "plugin" })).unwrap();
    host.sync_configure(
        serde_json::from_value(json!({
            "pluginId": "fixture.sync",
            "enabled": true,
            "deviceLabel": "测试机",
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    host.sync_passphrase("同步口令", None).await.unwrap();
    host.library
        .operation(
            "put",
            &json!({"pluginId":"fixture.content","item":{"id":"m1","title":"片一"},"favorite":true}),
        )
        .unwrap();
    host.library
        .operation(
            "progress.set",
            &json!({"pluginId":"fixture.content","mediaId":"m1","playlistId":"main","episodeId":"e1","positionSec":120}),
        )
        .unwrap();
    (host, dir)
}

#[tokio::test]
async fn watermark_skips_unchanged_records_without_remote_get() {
    let (host, _dir) = synced().await;
    let first = host
        .sync_run("watermark-1".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(first["ok"], true, "{first}");
    assert!(first["pushed"].as_u64().unwrap() >= 2, "{first}");

    let before = counters(&host).await;
    let second = host
        .sync_run("watermark-2".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["pulled"], 0, "{second}");
    assert_eq!(second["pushed"], 0, "{second}");
    let after = counters(&host).await;
    // Only the probe call itself reached sync.get: nothing was fetched for the merge.
    assert_eq!(after.get - before.get, 1, "{} -> {}", before.get, after.get);

    // A remote record newer than the watermark is pulled again.
    let secret: sync::Secret = serde_json::from_slice(
        &std::fs::read(_dir.path().join("sync").join("secret.json")).unwrap(),
    )
    .unwrap();
    let key = secret.bytes().unwrap();
    let entry = sync::entry_key("[\"fixture.content\",\"m1\"]");
    let opaque = sync::opaque_key(&key, &entry);
    let remote = host
        .call(
            "fixture.sync",
            "sync.get",
            json!({ "keys": [opaque.clone()] }),
            "watermark-3".into(),
        )
        .await
        .unwrap();
    let mut payload = sync::unseal(&key, &opaque, &remote["records"][0]["value"]).unwrap();
    payload.value.as_mut().unwrap()["favorite"] = json!(false);
    let record = json!({
        "key": opaque,
        "updatedAt": future_ms(),
        "deviceId": "peer",
        "value": sync::seal(&key, &entry, &payload).unwrap(),
    });
    host.call(
        "fixture.sync",
        "sync.put",
        json!({ "records": [record] }),
        "watermark-4".into(),
    )
    .await
    .unwrap();

    let third = host
        .sync_run("watermark-5".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(third["ok"], true, "{third}");
    assert_eq!(third["pulled"], 1, "{third}");
    assert_eq!(
        host.library
            .operation("get", &json!({"pluginId":"fixture.content","mediaId":"m1"}))
            .unwrap()["favorite"],
        false
    );
}

#[tokio::test]
async fn lock_hooks_bracket_a_run_and_rate_limit_skips_it() {
    let (host, _dir) = synced().await;
    let first = host
        .sync_run("lock-1".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(first["ok"], true, "{first}");
    let calls = counters(&host).await;
    assert_eq!(calls.begin, 1, "{}", calls.log);
    assert_eq!(calls.end, 1, "{}", calls.log);
    assert_eq!(calls.log, "begin,end");

    // Another device holds the lock.
    host.call(
        "fixture.sync",
        "sync.put",
        json!({"records":[{"key":"__lock__","updatedAt":1,"deviceId":"peer","value":{}}]}),
        "lock-2".into(),
    )
    .await
    .unwrap();
    let blocked = host
        .sync_run("lock-3".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(blocked["ok"], false, "{blocked}");
    assert_eq!(blocked["error"]["code"], "RATE_LIMITED", "{blocked}");
    assert_eq!(blocked["pushed"], 0, "{blocked}");
    assert_eq!(blocked["pulled"], 0, "{blocked}");
    let calls = counters(&host).await;
    // begin was attempted; end must not release somebody else's lock.
    assert_eq!(calls.begin, 2);
    assert_eq!(calls.end, 1);
    let state = host.sync_state().await;
    assert_eq!(state["lastResult"]["ok"], false);
    assert_eq!(state["history"][0]["error"]["code"], "RATE_LIMITED");
}

#[tokio::test]
async fn history_keeps_the_last_twenty_runs() {
    let (host, _dir) = synced().await;
    for index in 0..21 {
        let result = host
            .sync_run(format!("history-{index}"), BTreeMap::new(), SyncMode::Full)
            .await;
        assert_eq!(result["ok"], true, "{result}");
    }
    let state = host.sync_state().await;
    let history = state["history"].as_array().unwrap();
    assert_eq!(history.len(), 20);
    assert!(history
        .windows(2)
        .all(|pair| pair[0]["at"].as_u64() >= pair[1]["at"].as_u64()));
    assert!(history[0].get("applied").is_none());
    assert!(history[0].get("error").is_none());
}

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

#[tokio::test]
async fn passphrase_change_rewrites_remote_and_rejects_the_old_key() {
    let (host, dir) = synced().await;
    let first = host
        .sync_run("rotate-1".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(first["ok"], true, "{first}");
    let secret_path = dir.path().join("sync").join("secret.json");
    let before: sync::Secret =
        serde_json::from_slice(&std::fs::read(&secret_path).unwrap()).unwrap();
    let old_key = before.bytes().unwrap();

    // A wrong or missing current passphrase changes nothing.
    assert_eq!(
        host.sync_passphrase("新口令", Some("错误口令"))
            .await
            .unwrap_err()
            .code,
        "AUTH_INVALID"
    );
    assert!(host.sync_passphrase("新口令", None).await.is_err());
    let untouched: sync::Secret =
        serde_json::from_slice(&std::fs::read(&secret_path).unwrap()).unwrap();
    assert_eq!(untouched.key, before.key);

    let state = host
        .sync_passphrase("新口令", Some("同步口令"))
        .await
        .unwrap();
    assert_eq!(state["passphraseSet"], true);
    let after: sync::Secret =
        serde_json::from_slice(&std::fs::read(&secret_path).unwrap()).unwrap();
    let new_key = after.bytes().unwrap();
    assert_ne!(new_key, old_key);

    // Every record was rewritten under the new key and stays readable.
    let entry = sync::entry_key("[\"fixture.content\",\"m1\"]");
    let stored = remote_record(&host, &new_key, &entry).await;
    let payload =
        sync::unseal(&new_key, stored["key"].as_str().unwrap(), &stored["value"]).unwrap();
    assert_eq!(payload.key, entry);
    assert_eq!(payload.value.unwrap()["favorite"], true);
    // The remote check record follows the new key only.
    let encryption = remote_record(&host, &new_key, sync::ENCRYPTION_KEY).await;
    assert!(sync::check_matches(&new_key, &encryption["value"]["check"]));
    assert!(!sync::check_matches(&old_key, &encryption["value"]["check"]));

    // A device still holding the old key is refused instead of overwriting anything.
    drop(host);
    std::fs::write(&secret_path, serde_json::to_vec(&before).unwrap()).unwrap();
    let stale = PluginManager::open(dir.path().into()).unwrap();
    let refused = stale
        .sync_run("rotate-2".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["error"]["code"], "AUTH_INVALID", "{refused}");
}

#[tokio::test]
async fn passphrase_change_rolls_back_when_the_remote_check_write_fails() {
    let (host, dir) = synced().await;
    let first = host
        .sync_run("rollback-1".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(first["ok"], true, "{first}");
    let secret_path = dir.path().join("sync").join("secret.json");
    let before: sync::Secret =
        serde_json::from_slice(&std::fs::read(&secret_path).unwrap()).unwrap();

    // Record rewrites succeed; only the encryption check write fails.
    host.call(
        "fixture.sync",
        "sync.get",
        json!({ "keys": ["__failcheck__"] }),
        "rollback-2".into(),
    )
    .await
    .unwrap();
    let error = host
        .sync_passphrase("新口令", Some("同步口令"))
        .await
        .unwrap_err();
    assert_eq!(error.code, "UPSTREAM_ERROR");
    // The stored secret is rolled back to the old key and the remote check still matches it.
    let restored: sync::Secret =
        serde_json::from_slice(&std::fs::read(&secret_path).unwrap()).unwrap();
    assert_eq!(restored.key, before.key);
    assert_eq!(restored.salt, before.salt);
    assert!(sync::check_matches(
        &restored.bytes().unwrap(),
        &before.check
    ));
    // The device keeps syncing with the old passphrase.
    let resumed = host
        .sync_run("rollback-3".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(resumed["ok"], true, "{resumed}");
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

#[tokio::test]
async fn near_simultaneous_plugin_settings_conflict_and_resolve() {
    let (host, dir) = synced().await;
    host.settings_set("fixture.sync".into(), "quality".into(), json!("hd"))
        .await
        .unwrap();
    let first = host
        .sync_run("conflict-1".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(first["ok"], true, "{first}");

    // Another device changes the same setting one minute later.
    conflicting_setting(&host, dir.path(), json!("sd"), 60_000).await;
    let second = host
        .sync_run("conflict-2".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["pulled"], 1, "{second}");
    let state = host.sync_state().await;
    let conflicts = state["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0]["settingKey"], "quality");
    assert_eq!(conflicts[0]["local"], "hd");
    assert_eq!(conflicts[0]["remote"], "sd");
    // Last-write-wins still applied the newer remote value locally.
    assert_eq!(second["conflicts"].as_array().map(Vec::len), Some(1));

    // Unknown keys are rejected outright.
    assert_eq!(
        host.sync_conflicts_resolve("pref.plugin:[\"x\",\"y\"]", "local")
            .await
            .unwrap_err()
            .code,
        "INVALID_ARGUMENT"
    );

    // Choosing the local side wins everywhere and clears the conflict.
    let resolved = host
        .sync_conflicts_resolve(&setting_logical(), "local")
        .await
        .unwrap();
    assert_eq!(resolved["conflicts"].as_array().map(Vec::len), Some(0));
    assert_eq!(
        host.settings_get("fixture.sync").await.unwrap()["quality"],
        "hd"
    );
    assert_eq!(
        remote_setting_value(&host, dir.path()).await,
        json!("hd")
    );

    // A second disagreement can be resolved towards the remote side instead.
    conflicting_setting(&host, dir.path(), json!("sd"), 30_000).await;
    let third = host
        .sync_run("conflict-3".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(third["ok"], true, "{third}");
    assert_eq!(
        host.sync_state().await["conflicts"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let resolved = host
        .sync_conflicts_resolve(&setting_logical(), "remote")
        .await
        .unwrap();
    assert_eq!(resolved["conflicts"].as_array().map(Vec::len), Some(0));
    assert_eq!(
        host.settings_get("fixture.sync").await.unwrap()["quality"],
        "sd"
    );
    assert_eq!(
        remote_setting_value(&host, dir.path()).await,
        json!("sd")
    );
}

#[tokio::test]
async fn distant_plugin_settings_edits_stay_last_write_wins() {
    let (host, dir) = synced().await;
    host.settings_set("fixture.sync".into(), "quality".into(), json!("hd"))
        .await
        .unwrap();
    let first = host
        .sync_run("distant-1".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(first["ok"], true, "{first}");

    conflicting_setting(&host, dir.path(), json!("sd"), 10 * 60 * 1000).await;
    let second = host
        .sync_run("distant-2".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["pulled"], 1, "{second}");
    assert_eq!(
        host.sync_state().await["conflicts"]
            .as_array()
            .map(Vec::len),
        Some(0)
    );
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

#[tokio::test]
async fn scope_flags_select_the_generated_record_kinds() {
    let (host, dir) = synced().await;
    host.sync_configure(
        serde_json::from_value(json!({
            "scope": {
                "libraryEntry": false,
                "progress": true,
                "assoc": false,
                "prefs": false,
                "pluginSettings": false,
                "installed": false,
            }
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let state = host.sync_state().await;
    assert_eq!(state["scope"]["libraryEntry"], false);
    assert_eq!(state["scope"]["progress"], true);
    assert_eq!(state["scope"]["pluginSettings"], false);

    let run = host
        .sync_run("scope-1".into(), BTreeMap::new(), SyncMode::Full)
        .await;
    assert_eq!(run["ok"], true, "{run}");
    assert_eq!(run["complete"], true, "{run}");
    let secret: sync::Secret =
        serde_json::from_slice(&std::fs::read(dir.path().join("sync").join("secret.json")).unwrap())
            .unwrap();
    let key = secret.bytes().unwrap();
    let entry = sync::entry_key("[\"fixture.content\",\"m1\"]");
    let progress = sync::progress_key("fixture.content", "m1", Some("main"), "e1");
    assert!(
        remote_optional(&host, &key, &entry).await.is_null(),
        "disabled entry scope must not push entries"
    );
    assert!(!remote_optional(&host, &key, &progress).await.is_null());
    // Pulling with entries disabled keeps the local entry intact.
    assert_eq!(
        host.library
            .operation("get", &json!({"pluginId":"fixture.content","mediaId":"m1"}))
            .unwrap()["favorite"],
        true
    );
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
