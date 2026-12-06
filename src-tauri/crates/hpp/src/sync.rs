//! Multi-device sync: record encoding, host-side encryption, merge, tombstones and state.
use crate::{
    library::Data,
    model,
    store::{atomic_write, now},
    PluginError, Result,
};
use aes_gcm::{
    aead::{Aead, Payload as AeadPayload},
    Aes256Gcm, KeyInit, Nonce,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Mutex,
};

pub const ENCRYPTION_KEY: &str = "meta.encryption";
pub const ITERATIONS: u32 = 120_000;
/// Upper bound of one get/put batch.
pub const BATCH: usize = 200;
/// Upper bound of one sync direction; the rest waits for the next run.
const ROUND_LIMIT: usize = 2000;
/// Upper bound of a single record value after serialization.
const RECORD_LIMIT: usize = 16 * 1024;
/// Upper bound of one serialized get/put batch.
pub const BATCH_BYTES: usize = 1024 * 1024;
/// Reject remote values above the record limit instead of trusting the plugin.
pub fn within_limit(value: &Value) -> bool {
    serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= RECORD_LIMIT)
}
const TOMBSTONE_MS: u64 = 90 * 24 * 60 * 60 * 1000;
const CHECK_TEXT: &[u8] = b"hghub-sync-v1";
const CHECK_AAD: &[u8] = b"hghub-sync-check";
const KEY_AAD: &[u8] = b"hghub-sync-key\0";

/// Fixed application preference whitelist.
pub const APP_PREF_KEYS: [&str; 6] = [
    "hpp.theme",
    "hpp.startPage",
    "hpp.cardColumns",
    "hpp.startMuted",
    "hpp.volume",
    "hpp.preferences",
];

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac =
        <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

/// PBKDF2-HMAC-SHA256 producing exactly one 32-byte block.
pub fn derive(passphrase: &str, salt: &[u8]) -> [u8; 32] {
    derive_with(passphrase, salt, ITERATIONS)
}

pub fn derive_with(passphrase: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut seed = salt.to_vec();
    seed.extend_from_slice(&1u32.to_be_bytes());
    let mut block = hmac(passphrase.as_bytes(), &seed);
    let mut out = block;
    for _ in 1..iterations {
        block = hmac(passphrase.as_bytes(), &block);
        for (a, b) in out.iter_mut().zip(block) {
            *a ^= b;
        }
    }
    out
}

fn encrypt(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> Result<Value> {
    let mut iv = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| PluginError::internal("同步密钥无效"))?;
    let ct = cipher
        .encrypt(Nonce::from_slice(&iv), AeadPayload { msg: plain, aad })
        .map_err(|_| PluginError::internal("同步记录加密失败"))?;
    Ok(json!({ "iv": STANDARD.encode(iv), "ct": STANDARD.encode(ct) }))
}

fn decrypt(key: &[u8; 32], aad: &[u8], blob: &Value) -> Option<Vec<u8>> {
    let iv = STANDARD.decode(blob["iv"].as_str()?).ok()?;
    let ct = STANDARD.decode(blob["ct"].as_str()?).ok()?;
    if iv.len() != 12 {
        return None;
    }
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    cipher
        .decrypt(Nonce::from_slice(&iv), AeadPayload { msg: &ct, aad })
        .ok()
}

/// Passphrase check record: fixed plaintext, fixed AAD.
pub fn check_record(key: &[u8; 32]) -> Result<Value> {
    encrypt(key, CHECK_AAD, CHECK_TEXT)
}

pub fn check_matches(key: &[u8; 32], check: &Value) -> bool {
    decrypt(key, CHECK_AAD, check).is_some_and(|plain| plain == CHECK_TEXT)
}

/// Remote key: hex(HMAC-SHA256(key, "hghub-sync-key\0" + logical key)).
pub fn opaque_key(key: &[u8; 32], logical: &str) -> String {
    let mut data = KEY_AAD.to_vec();
    data.extend_from_slice(logical.as_bytes());
    hmac(key, &data)
        .iter()
        .map(|byte| format!("{:02x}", byte))
        .collect()
}

pub fn salt_of(encryption: &Value) -> Option<Vec<u8>> {
    STANDARD
        .decode(encryption["salt"].as_str()?)
        .ok()
        .filter(|salt| !salt.is_empty())
}

pub fn iterations_of(encryption: &Value) -> u32 {
    encryption["iterations"]
        .as_u64()
        .filter(|iterations| (1000..=1_000_000).contains(iterations))
        .map_or(ITERATIONS, |iterations| iterations as u32)
}

pub fn round_limit() -> usize {
    ROUND_LIMIT
}

/// Split one direction into this run's share and the leftover for later runs.
pub fn round_cap(total: usize) -> (usize, usize) {
    let processed = total.min(ROUND_LIMIT);
    (processed, total - processed)
}

pub fn random_salt() -> Vec<u8> {
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    salt.to_vec()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Payload {
    pub key: String,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// Sealed record value; the opaque key is the AAD, so values cannot be moved between keys.
pub fn seal(key: &[u8; 32], logical: &str, payload: &Payload) -> Result<Value> {
    let plain =
        serde_json::to_vec(payload).map_err(|_| PluginError::internal("无法序列化同步记录"))?;
    let mut blob = encrypt(key, opaque_key(key, logical).as_bytes(), &plain)?;
    blob["v"] = json!(1);
    Ok(blob)
}

pub fn unseal(key: &[u8; 32], opaque: &str, blob: &Value) -> Option<Payload> {
    let plain = decrypt(key, opaque.as_bytes(), blob)?;
    let payload: Payload = serde_json::from_slice(&plain).ok()?;
    (opaque_key(key, &payload.key) == opaque).then_some(payload)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Entry,
    Progress,
    Assoc,
    PrefApp,
    PrefPlugin,
    Installed,
    Other,
}

pub fn kind(key: &str) -> Kind {
    if key.starts_with("lib.entry:") {
        Kind::Entry
    } else if key.starts_with("lib.progress:") {
        Kind::Progress
    } else if key.starts_with("lib.assoc:") {
        Kind::Assoc
    } else if key.starts_with("pref.app:") {
        Kind::PrefApp
    } else if key.starts_with("pref.plugin:") {
        Kind::PrefPlugin
    } else if key.starts_with("plugin.installed:") {
        Kind::Installed
    } else {
        Kind::Other
    }
}

/// Logical record. Entries and progress carry their own clock; the rest use the envelope clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub key: String,
    pub updated_at: u64,
    pub device_id: String,
    pub deleted: bool,
    pub value: Option<Value>,
}

impl Record {
    pub fn live(key: String, updated_at: u64, device_id: &str, value: Value) -> Self {
        Self {
            key,
            updated_at,
            device_id: device_id.into(),
            deleted: false,
            value: Some(value),
        }
    }

    pub fn tombstone(key: &str, updated_at: u64, device_id: &str) -> Self {
        Self {
            key: key.into(),
            updated_at,
            device_id: device_id.into(),
            deleted: true,
            value: None,
        }
    }
}

pub fn entry_key(library_key: &str) -> String {
    format!("lib.entry:{library_key}")
}

pub fn assoc_key(library_key: &str) -> String {
    format!("lib.assoc:{library_key}")
}

pub fn progress_key(plugin: &str, media: &str, playlist: Option<&str>, episode: &str) -> String {
    let mut parts = vec![plugin, media];
    if let Some(playlist) = playlist {
        parts.push(playlist);
    }
    parts.push(episode);
    format!("lib.progress:{}", serde_json::to_string(&parts).unwrap())
}

pub fn progress_record_key(progress: &Value) -> Option<String> {
    let playlist = match progress.get("playlistId") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_str()?),
    };
    Some(progress_key(
        progress["pluginId"].as_str()?,
        progress["mediaId"].as_str()?,
        playlist,
        progress["episodeId"].as_str()?,
    ))
}

fn string_array(raw: &str) -> Option<Vec<String>> {
    serde_json::from_str::<Vec<String>>(raw).ok()
}

/// Library snapshot to logical records. Association records have no clock of their own.
pub fn library_records(data: &Data, device: &str) -> Result<Vec<Record>> {
    let mut out = Vec::with_capacity(data.entries.len() + data.progress.len());
    for (key, entry) in &data.entries {
        let updated_at = entry["updatedAt"].as_u64().unwrap_or(0);
        let mut value = json!({
            "item": lean_item(&entry["item"]),
            "favorite": entry["favorite"].as_bool().unwrap_or(false),
            "tracking": entry["tracking"].as_bool().unwrap_or(false),
            "updatedAt": updated_at,
        });
        if let Some(label) = entry.get("latestLabel").and_then(Value::as_str) {
            value["latestLabel"] = json!(label);
        }
        out.push(Record::live(entry_key(key), updated_at, device, value));
    }
    for progress in data.progress.values() {
        let key =
            progress_record_key(progress).ok_or_else(|| PluginError::internal("片库进度缺少标识"))?;
        let at = progress["at"].as_u64().unwrap_or(0);
        let mut value = json!({ "positionSec": progress["positionSec"].clone(), "at": at });
        if let Some(duration) = progress.get("durationSec") {
            value["durationSec"] = duration.clone();
        }
        out.push(Record::live(key, at, device, value));
    }
    for (key, group) in &data.associations {
        let group = group.iter().cloned().collect::<Vec<_>>();
        out.push(Record::live(
            assoc_key(key),
            0,
            device,
            json!({ "group": group }),
        ));
    }
    Ok(out)
}

/// Remote envelope to logical record. The sealed payload is the merge authority.
pub fn remote_record(raw: &Value, payload: Payload) -> Option<Record> {
    if payload.key.is_empty() || payload.key.len() > 256 {
        return None;
    }
    let device_id = raw["deviceId"].as_str().unwrap_or_default().to_string();
    let envelope_at = raw["updatedAt"].as_u64().unwrap_or(0);
    let updated_at = match kind(&payload.key) {
        Kind::Entry => payload
            .value
            .as_ref()
            .and_then(|value| value["updatedAt"].as_u64())
            .unwrap_or(envelope_at),
        Kind::Progress => payload
            .value
            .as_ref()
            .and_then(|value| value["at"].as_u64())
            .unwrap_or(envelope_at),
        _ => envelope_at,
    };
    let value = match (payload.deleted, payload.value) {
        (true, _) => None,
        (false, Some(value)) => Some(value),
        (false, None) => return None,
    };
    Some(Record {
        key: payload.key,
        updated_at,
        device_id,
        deleted: payload.deleted,
        value,
    })
}

/// Push envelope. Tombstones also carry a sealed payload, so logical keys never reach the plugin.
pub fn envelope(record: &Record, key: &[u8; 32]) -> Result<Value> {
    let payload = Payload {
        key: record.key.clone(),
        deleted: record.deleted,
        value: record.value.clone(),
    };
    let value = seal(key, &record.key, &payload)?;
    if serde_json::to_vec(&value).map_or(true, |bytes| bytes.len() > RECORD_LIMIT) {
        return Err(PluginError::new(
            "UNSUPPORTED",
            format!("同步记录过大：{}", record.key),
        ));
    }
    Ok(json!({
        "key": opaque_key(key, &record.key),
        "updatedAt": record.updated_at,
        "deviceId": record.device_id,
        "value": value,
    }))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tombstone {
    pub updated_at: u64,
    pub device_id: String,
}

fn group_of(record: &Record) -> BTreeSet<String> {
    record
        .value
        .as_ref()
        .and_then(|value| value["group"].as_array())
        .map(|group| {
            group
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn progress_wins(remote: &Record, local: &Record) -> bool {
    if remote.updated_at != local.updated_at {
        return remote.updated_at > local.updated_at;
    }
    let position = |record: &Record| {
        record
            .value
            .as_ref()
            .and_then(|value| value["positionSec"].as_f64())
            .unwrap_or(0.0)
    };
    if position(remote) != position(local) {
        return position(remote) > position(local);
    }
    remote.device_id > local.device_id
}

fn combine(local: &Record, remote: &Record) -> Record {
    let winner = decide(local, remote);
    // Equal content must not flip ownership between devices: replaying a remote batch is a no-op.
    if winner.deleted == local.deleted && winner.updated_at == local.updated_at && winner.value == local.value
    {
        return local.clone();
    }
    winner
}

fn decide(local: &Record, remote: &Record) -> Record {
    match kind(&remote.key) {
        Kind::Assoc => {
            let mut group = group_of(local);
            let before = group.clone();
            group.extend(group_of(remote));
            if group == before {
                return local.clone();
            }
            Record {
                key: remote.key.clone(),
                updated_at: local.updated_at.max(remote.updated_at),
                device_id: if remote.updated_at > local.updated_at {
                    remote.device_id.clone()
                } else {
                    local.device_id.clone()
                },
                deleted: false,
                value: Some(json!({ "group": group.into_iter().collect::<Vec<_>>() })),
            }
        }
        Kind::Progress => {
            if progress_wins(remote, local) {
                remote.clone()
            } else {
                local.clone()
            }
        }
        _ => {
            if remote.updated_at > local.updated_at
                || remote.updated_at == local.updated_at && remote.device_id > local.device_id
            {
                remote.clone()
            } else {
                local.clone()
            }
        }
    }
}

pub struct Merged {
    pub records: Vec<Record>,
    pub pulled: usize,
    pub removed: usize,
    /// Remote records newer than a local tombstone resurrect it; the caller drops those tombstones.
    pub resurrected: Vec<String>,
}

/// Pure merge: local records plus remote records plus local tombstones.
pub fn merge(
    local: &[Record],
    remote: &[Record],
    tombstones: &BTreeMap<String, Tombstone>,
) -> Merged {
    let mut map = local
        .iter()
        .map(|record| (record.key.clone(), record.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut pulled = 0;
    let mut removed = 0;
    let mut resurrected = Vec::new();
    for record in remote {
        if let Some(tombstone) = tombstones.get(&record.key) {
            if tombstone.updated_at >= record.updated_at || record.deleted {
                continue;
            }
            resurrected.push(record.key.clone());
        }
        match map.get(&record.key) {
            Some(current) => {
                let winner = combine(current, record);
                if winner != *current {
                    if winner.deleted && !current.deleted {
                        removed += 1;
                    }
                    pulled += 1;
                }
                map.insert(record.key.clone(), winner);
            }
            None => {
                if !record.deleted {
                    pulled += 1;
                }
                map.insert(record.key.clone(), record.clone());
            }
        }
    }
    Merged {
        records: map.into_values().collect(),
        pulled,
        removed,
        resurrected,
    }
}

fn association_set(start: &str, groups: &BTreeMap<String, BTreeSet<String>>) -> BTreeSet<String> {
    let mut out = BTreeSet::from([start.to_string()]);
    let mut stack = vec![start.to_string()];
    while let Some(current) = stack.pop() {
        for member in groups.get(&current).into_iter().flatten() {
            if out.insert(member.clone()) {
                stack.push(member.clone());
            }
        }
    }
    out
}

/// Merged records to library data; the progress projection rebuilds the entry summary.
pub fn library_data(records: &[Record]) -> Result<Data> {
    let mut data = Data::default();
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for record in records.iter().filter(|record| !record.deleted) {
        let Some(value) = &record.value else { continue };
        match kind(&record.key) {
            Kind::Entry => {
                let key = record.key.trim_start_matches("lib.entry:");
                let parts = string_array(key)
                    .filter(|parts| parts.len() == 2)
                    .ok_or_else(|| PluginError::internal("同步条目键无效"))?;
                let item = model::media_item(value["item"].clone(), true)
                    .map_err(|_| PluginError::internal("同步条目内容无效"))?;
                let mut entry = json!({
                    "pluginId": parts[0],
                    "mediaId": parts[1],
                    "favorite": value["favorite"].as_bool().unwrap_or(false),
                    "tracking": value["tracking"].as_bool().unwrap_or(false),
                    "updatedAt": record.updated_at,
                    "item": item,
                });
                if let Some(label) = value.get("latestLabel").and_then(Value::as_str) {
                    entry["latestLabel"] = json!(label);
                }
                data.entries.insert(key.into(), entry);
            }
            Kind::Progress => {
                let key = record.key.trim_start_matches("lib.progress:");
                let parts = string_array(key)
                    .filter(|parts| parts.len() == 3 || parts.len() == 4)
                    .ok_or_else(|| PluginError::internal("同步进度键无效"))?;
                let playlist = if parts.len() == 4 {
                    Some(parts[2].as_str())
                } else {
                    None
                };
                let episode = if parts.len() == 4 { &parts[3] } else { &parts[2] };
                let position = value["positionSec"]
                    .as_f64()
                    .filter(|position| position.is_finite() && *position >= 0.0)
                    .ok_or_else(|| PluginError::internal("同步进度位置无效"))?;
                let key =
                    serde_json::to_string(&json!([parts[0], parts[1], playlist, episode])).unwrap();
                // Keep integer positions integers: the same record must round-trip byte-stable.
                let position = if position.fract() == 0.0 && position.abs() < 9.0e15 {
                    json!(position as i64)
                } else {
                    json!(position)
                };
                let mut progress = json!({
                    "pluginId": parts[0],
                    "mediaId": parts[1],
                    "episodeId": episode,
                    "positionSec": position,
                    "at": record.updated_at,
                });
                if let Some(playlist) = playlist {
                    progress["playlistId"] = json!(playlist);
                }
                if let Some(duration) = value.get("durationSec") {
                    progress["durationSec"] = duration.clone();
                }
                data.progress.insert(key, progress);
            }
            Kind::Assoc => {
                let key = record.key.trim_start_matches("lib.assoc:").to_string();
                groups.insert(key, group_of(record));
            }
            _ => {}
        }
    }
    for key in groups.keys().cloned().collect::<Vec<_>>() {
        data.associations
            .insert(key.clone(), association_set(&key, &groups));
    }
    let mut latest: BTreeMap<String, (u64, Value)> = BTreeMap::new();
    for progress in data.progress.values() {
        let key =
            serde_json::to_string(&json!([progress["pluginId"], progress["mediaId"]])).unwrap();
        let at = progress["at"].as_u64().unwrap_or(0);
        if latest.get(&key).is_none_or(|(current, _)| at > *current) {
            latest.insert(key, (at, progress.clone()));
        }
    }
    for (key, entry) in data.entries.iter_mut() {
        match latest.get(key) {
            Some((_, progress)) => entry["lastProgress"] = progress.clone(),
            None => {
                entry.as_object_mut().unwrap().remove("lastProgress");
            }
        }
    }
    Ok(data)
}

/// Apply merged records onto the current library, touching only the enabled record kinds.
pub fn apply_library(data: &mut Data, merged: &Data, scope: &Scope) -> Result<()> {
    if scope.library_entry {
        data.entries = merged.entries.clone();
    }
    if scope.progress {
        data.progress = merged.progress.clone();
    }
    if scope.assoc {
        data.associations = merged.associations.clone();
    }
    if scope.library_entry || scope.progress {
        // Keep the stored progress summary consistent with whichever half changed.
        let mut latest: BTreeMap<String, (u64, Value)> = BTreeMap::new();
        for progress in data.progress.values() {
            let key =
                serde_json::to_string(&json!([progress["pluginId"], progress["mediaId"]])).unwrap();
            let at = progress["at"].as_u64().unwrap_or(0);
            if latest.get(&key).is_none_or(|(current, _)| at > *current) {
                latest.insert(key, (at, progress.clone()));
            }
        }
        for (key, entry) in data.entries.iter_mut() {
            match latest.get(key) {
                Some((_, progress)) => entry["lastProgress"] = progress.clone(),
                None => {
                    entry.as_object_mut().unwrap().remove("lastProgress");
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Cached {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    pub updated_at: u64,
    pub device_id: String,
}

/// Preferences, plugin settings and the install list have no clock of their own; the local cache
/// decides whether the value actually changed since the last sync.
pub fn cache_record(
    cache: &mut BTreeMap<String, Cached>,
    logical: String,
    value: Value,
    device: &str,
    at: u64,
) -> Record {
    match cache.get(&logical) {
        Some(entry) if entry.value.as_ref() == Some(&value) => {
            Record::live(logical, entry.updated_at, &entry.device_id, value)
        }
        _ => {
            cache.insert(
                logical.clone(),
                Cached {
                    value: Some(value.clone()),
                    updated_at: at,
                    device_id: device.into(),
                },
            );
            Record::live(logical, at, device, value)
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scope {
    pub library_entry: bool,
    pub progress: bool,
    pub assoc: bool,
    pub prefs: bool,
    pub plugin_settings: bool,
    pub installed: bool,
}

// The first version grouped the whole library under one switch; expand it on read.
impl<'de> Deserialize<'de> for Scope {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let fields = BTreeMap::<String, bool>::deserialize(deserializer)?;
        let library = fields.get("library").copied();
        let pick = |name: &str| fields.get(name).copied().or(library).unwrap_or(true);
        Ok(Self {
            library_entry: pick("libraryEntry"),
            progress: pick("progress"),
            assoc: pick("assoc"),
            prefs: fields.get("prefs").copied().unwrap_or(true),
            plugin_settings: fields.get("pluginSettings").copied().unwrap_or(true),
            installed: fields.get("installed").copied().unwrap_or(true),
        })
    }
}

impl Default for Scope {
    fn default() -> Self {
        Self {
            library_entry: true,
            progress: true,
            assoc: true,
            prefs: true,
            plugin_settings: true,
            installed: true,
        }
    }
}

impl Scope {
    /// Whether records of this kind are generated and pushed on this device.
    pub fn allows(&self, kind: Kind) -> bool {
        match kind {
            Kind::Entry => self.library_entry,
            Kind::Progress => self.progress,
            Kind::Assoc => self.assoc,
            Kind::PrefApp => self.prefs,
            Kind::PrefPlugin => self.plugin_settings,
            Kind::Installed => self.installed,
            Kind::Other => true,
        }
    }

    pub fn any_library(&self) -> bool {
        self.library_entry || self.progress || self.assoc
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub device_id: String,
    pub device_label: String,
    pub enabled: bool,
    pub plugin_id: Option<String>,
    pub scope: Scope,
    pub auto_interval_min: u32,
    pub last_sync_at: Option<u64>,
    pub last_result: Option<Value>,
    /// Remote install list entries missing on this device (the pending view).
    #[serde(default)]
    pub pending: Vec<Value>,
    /// Cache for records without their own clock: logical key to last synced value and time.
    #[serde(default)]
    pub cache: BTreeMap<String, Cached>,
    /// Logical key to the local time up to which this device already saw the remote record.
    #[serde(default)]
    pub pushed_at: BTreeMap<String, u64>,
    /// Timestamp of the remote passphrase check record that was verified last.
    #[serde(default)]
    pub encryption_at: Option<u64>,
    /// Newest first, capped at 20 entries.
    #[serde(default, deserialize_with = "history_or_empty")]
    pub history: Vec<Value>,
    /// Unresolved plugin-setting conflicts reported by earlier runs.
    #[serde(default)]
    pub conflicts: Vec<Value>,
}

const HISTORY_LIMIT: usize = 20;
/// Two edits further apart than this are treated as ordinary last-write-wins history.
pub const CONFLICT_WINDOW_MS: u64 = 5 * 60 * 1000;

// A damaged history entry list must not break the whole state file.
fn history_or_empty<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<Value>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(value
        .as_array()
        .map(|history| history.iter().filter(|entry| entry.is_object()).cloned().collect())
        .unwrap_or_default())
}

fn history_entry(result: &Value) -> Value {
    let mut entry = json!({
        "at": result["at"],
        "ok": result["ok"],
        "pushed": result["pushed"],
        "pulled": result["pulled"],
        "removed": result["removed"],
        "ignored": result["ignored"],
    });
    if let Some(error) = result.get("error").filter(|error| !error.is_null()) {
        entry["error"] = error.clone();
    }
    entry
}

/// Fields a finished run persists together with its result.
#[derive(Default)]
pub struct Update {
    pub pending: Option<Vec<Value>>,
    pub cache: Option<BTreeMap<String, Cached>>,
    pub pushed_at: Option<BTreeMap<String, u64>>,
    pub encryption_at: Option<u64>,
    pub conflicts: Option<Vec<Value>>,
}

impl Sync {
    /// Persist state changes made outside a synchronization round, such as a resolved conflict.
    pub fn update_state(
        &self,
        cache: Option<BTreeMap<String, Cached>>,
        drop_conflict: Option<&str>,
        pushed_at_entry: Option<(String, u64)>,
    ) -> Result<()> {
        {
            let mut state = self.state_guard()?;
            if let Some(cache) = cache {
                state.cache = cache;
            }
            if let Some(key) = drop_conflict {
                state.conflicts.retain(|conflict| conflict["key"] != json!(key));
            }
            if let Some((key, at)) = pushed_at_entry {
                state.pushed_at.insert(key, at);
            }
        }
        self.save_state()
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            device_id: uuid::Uuid::new_v4().to_string(),
            device_label: "本设备".into(),
            enabled: false,
            plugin_id: None,
            scope: Scope::default(),
            auto_interval_min: 0,
            last_sync_at: None,
            last_result: None,
            pending: Vec::new(),
            cache: BTreeMap::new(),
            pushed_at: BTreeMap::new(),
            encryption_at: None,
            history: Vec::new(),
            conflicts: Vec::new(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Secret {
    pub salt: String,
    pub iterations: u32,
    pub key: String,
    pub check: Value,
}

impl Secret {
    pub fn bytes(&self) -> Result<[u8; 32]> {
        STANDARD
            .decode(&self.key)
            .ok()
            .and_then(|raw| raw.try_into().ok())
            .ok_or_else(|| PluginError::internal("同步密钥损坏，请重新设置同步口令"))
    }

    pub fn salt(&self) -> Option<Vec<u8>> {
        STANDARD.decode(&self.salt).ok()
    }
}

/// Partial update; the double Option distinguishes "absent" from "clear".
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub enabled: Option<bool>,
    pub plugin_id: Option<Option<String>>,
    pub device_label: Option<String>,
    pub scope: Option<Scope>,
    pub auto_interval_min: Option<u32>,
}

pub struct Sync {
    dir: PathBuf,
    state: Mutex<State>,
    secret: Mutex<Option<Secret>>,
    tombstones: Mutex<BTreeMap<String, Tombstone>>,
}

impl Sync {
    pub fn open(dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let state = Self::read::<State>(&dir.join("state.json"), "同步状态损坏，原文件已保留")?
            .unwrap_or_default();
        let secret =
            Self::read::<Secret>(&dir.join("secret.json"), "同步口令记录损坏，请重新设置")?;
        let tombstones = Self::read::<BTreeMap<String, Tombstone>>(
            &dir.join("tombstones.json"),
            "同步墓碑损坏，原文件已保留",
        )?
        .unwrap_or_default();
        Ok(Self {
            dir,
            state: Mutex::new(state),
            secret: Mutex::new(secret),
            tombstones: Mutex::new(tombstones),
        })
    }

    fn read<T: serde::de::DeserializeOwned>(
        path: &std::path::Path,
        message: &str,
    ) -> Result<Option<T>> {
        if !path.exists() {
            return Ok(None);
        }
        serde_json::from_slice(&std::fs::read(path)?)
            .map(Some)
            .map_err(|_| PluginError::internal(message))
    }

    fn state_guard(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.state
            .lock()
            .map_err(|_| PluginError::internal("同步状态锁不可用"))
    }

    fn tombstone_guard(&self) -> Result<std::sync::MutexGuard<'_, BTreeMap<String, Tombstone>>> {
        self.tombstones
            .lock()
            .map_err(|_| PluginError::internal("同步墓碑锁不可用"))
    }

    fn save_state(&self) -> Result<()> {
        let state = self.state_guard()?;
        atomic_write(
            &self.dir.join("state.json"),
            &serde_json::to_vec_pretty(&*state)
                .map_err(|_| PluginError::internal("无法保存同步状态"))?,
        )
    }

    fn save_tombstones(&self) -> Result<()> {
        let tombstones = self.tombstone_guard()?;
        atomic_write(
            &self.dir.join("tombstones.json"),
            &serde_json::to_vec(&*tombstones)
                .map_err(|_| PluginError::internal("无法保存同步墓碑"))?,
        )
    }

    pub fn state(&self) -> State {
        self.state
            .lock()
            .map(|state| state.clone())
            .unwrap_or_default()
    }

    pub fn device(&self) -> String {
        self.state().device_id
    }

    pub fn configure(&self, config: Config) -> Result<()> {
        {
            let mut state = self.state_guard()?;
            if let Some(label) = config.device_label {
                let label = label.trim().to_string();
                if label.is_empty() || label.chars().count() > 40 {
                    return Err(PluginError::invalid("设备名必须为 1–40 个字符"));
                }
                state.device_label = label;
            }
            if let Some(plugin_id) = config.plugin_id {
                state.plugin_id = plugin_id;
            }
            if let Some(scope) = config.scope {
                state.scope = scope;
            }
            if let Some(minutes) = config.auto_interval_min {
                if !matches!(minutes, 0 | 30 | 60 | 120) {
                    return Err(PluginError::invalid(
                        "自动同步间隔只能为 0、30、60 或 120 分钟",
                    ));
                }
                state.auto_interval_min = minutes;
            }
            if let Some(enabled) = config.enabled {
                state.enabled = enabled;
            }
        }
        self.save_state()
    }

    pub fn secret(&self) -> Option<Secret> {
        self.secret.lock().ok().and_then(|secret| secret.clone())
    }

    pub fn local_salt(&self) -> Vec<u8> {
        self.secret()
            .and_then(|secret| secret.salt())
            .unwrap_or_else(random_salt)
    }

    /// The passphrase is derived once locally: secret.json keeps salt, key and check, never the passphrase.
    pub fn store_secret(&self, key: &[u8; 32], salt: &[u8], iterations: u32) -> Result<()> {
        let secret = Secret {
            salt: STANDARD.encode(salt),
            iterations,
            key: STANDARD.encode(key),
            check: check_record(key)?,
        };
        atomic_write(
            &self.dir.join("secret.json"),
            &serde_json::to_vec(&secret).map_err(|_| PluginError::internal("无法保存同步口令"))?,
        )?;
        if let Ok(mut current) = self.secret.lock() {
            *current = Some(secret);
        }
        // A new key has to re-verify the remote check on the next run.
        {
            let mut state = self.state_guard()?;
            state.encryption_at = None;
        }
        self.save_state()
    }

    pub fn encryption(&self) -> Result<Value> {
        let secret = self
            .secret()
            .ok_or_else(|| PluginError::new("AUTH_REQUIRED", "请先设置同步口令"))?;
        Ok(json!({
            "v": 1,
            "salt": secret.salt,
            "iterations": secret.iterations,
            "check": secret.check,
        }))
    }

    pub fn tombstones(&self) -> BTreeMap<String, Tombstone> {
        self.tombstones
            .lock()
            .map(|tombstones| tombstones.clone())
            .unwrap_or_default()
    }

    pub fn record_tombstones(&self, keys: impl IntoIterator<Item = String>) -> Result<()> {
        let device = self.device();
        let at = now();
        let mut changed = false;
        {
            let mut tombstones = self.tombstone_guard()?;
            for key in keys {
                tombstones.insert(
                    key,
                    Tombstone {
                        updated_at: at,
                        device_id: device.clone(),
                    },
                );
                changed = true;
            }
        }
        if changed {
            self.save_tombstones()?;
        }
        Ok(())
    }

    pub fn drop_tombstones(&self, keys: &[String]) -> Result<()> {
        let mut changed = false;
        {
            let mut tombstones = self.tombstone_guard()?;
            for key in keys {
                changed |= tombstones.remove(key).is_some();
            }
        }
        if changed {
            self.save_tombstones()?;
        }
        Ok(())
    }

    /// Trim tombstones older than 90 days after a successful push.
    pub fn trim_tombstones(&self) -> Result<()> {
        let at = now();
        let changed = {
            let mut tombstones = self.tombstone_guard()?;
            let before = tombstones.len();
            tombstones.retain(|_, tombstone| tombstone.updated_at + TOMBSTONE_MS > at);
            tombstones.len() != before
        };
        if changed {
            self.save_tombstones()?;
        }
        Ok(())
    }

    pub fn finish(&self, result: &Value, update: Update) -> Result<()> {
        {
            let mut state = self.state_guard()?;
            state.last_sync_at = result["at"].as_u64();
            state.last_result = Some(result.clone());
            if let Some(pending) = update.pending {
                state.pending = pending;
            }
            if let Some(cache) = update.cache {
                state.cache = cache;
            }
            if let Some(pushed_at) = update.pushed_at {
                state.pushed_at = pushed_at;
            }
            if let Some(encryption_at) = update.encryption_at {
                state.encryption_at = Some(encryption_at);
            }
            if let Some(conflicts) = update.conflicts {
                state.conflicts = conflicts;
            }
            state.history.insert(0, history_entry(result));
            state.history.truncate(HISTORY_LIMIT);
        }
        self.save_state()
    }

    /// Forget local sync state; the remote side is untouched.
    pub fn reset(&self) -> Result<()> {
        let device = self.device();
        {
            let mut state = self.state_guard()?;
            state.enabled = false;
            state.plugin_id = None;
            state.last_sync_at = None;
            state.last_result = None;
            state.pending = Vec::new();
            state.cache = BTreeMap::new();
            state.pushed_at = BTreeMap::new();
            state.encryption_at = None;
            state.device_id = device;
        }
        self.save_state()?;
        self.tombstone_guard()?.clear();
        self.save_tombstones()?;
        for name in ["tombstones.json", "secret.json"] {
            let path = self.dir.join(name);
            if path.exists() {
                std::fs::remove_file(path)?;
            }
        }
        if let Ok(mut secret) = self.secret.lock() {
            *secret = None;
        }
        Ok(())
    }

}

/// Only the fields a library card renders are synced; descriptions, people, trailers and
/// stats stay on the device that already has them, which keeps each record small.
fn lean_item(item: &Value) -> Value {
    const KEEP: [&str; 9] = [
        "id", "title", "type", "cover", "year", "status", "episodeCount", "durationSec", "badge",
    ];
    let Some(source) = item.as_object() else { return item.clone() };
    let mut out = serde_json::Map::new();
    for key in KEEP {
        if let Some(value) = source.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    Value::Object(out)
}
