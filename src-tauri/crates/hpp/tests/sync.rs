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

    let state = host.sync_passphrase("同步口令").await.unwrap();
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
