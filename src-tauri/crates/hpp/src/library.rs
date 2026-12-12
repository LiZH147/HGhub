//! Host-owned library, independent of plugin storage and installation lifetime.
use crate::{
    model,
    store::{atomic_write, now},
    PluginError, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Mutex,
};

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Data {
    pub entries: BTreeMap<String, Value>,
    pub progress: BTreeMap<String, Value>,
    #[serde(default)]
    pub associations: BTreeMap<String, BTreeSet<String>>,
}
impl Data {
    // Validate the whole batch before it replaces the on-disk library.
    pub fn validate(&self) -> Result<()> {
        for (key, entry) in &self.entries {
            let parts = serde_json::from_str::<[String; 2]>(key)
                .map_err(|_| PluginError::internal("片库键无效"))?;
            ident(entry, "pluginId")?;
            ident(entry, "mediaId")?;
            if entry["pluginId"] != json!(parts[0]) || entry["mediaId"] != json!(parts[1]) {
                return Err(PluginError::internal("片库条目与键不一致"));
            }
            model::media_item(entry.get("item").cloned().unwrap_or(Value::Null), true)
                .map_err(|_| PluginError::internal("片库条目内容无效"))?;
        }
        for (key, progress) in &self.progress {
            serde_json::from_str::<[Value; 4]>(key)
                .map_err(|_| PluginError::internal("片库进度键无效"))?;
            ident(progress, "pluginId")?;
            ident(progress, "mediaId")?;
            ident(progress, "episodeId")?;
            if !progress["positionSec"]
                .as_f64()
                .is_some_and(|value| value.is_finite() && value >= 0.0)
            {
                return Err(PluginError::internal("片库进度位置无效"));
            }
            if progress["at"].as_u64().is_none() {
                return Err(PluginError::internal("片库进度时间无效"));
            }
        }
        for (key, group) in &self.associations {
            serde_json::from_str::<[String; 2]>(key)
                .map_err(|_| PluginError::internal("片库关联键无效"))?;
            for member in group {
                serde_json::from_str::<[String; 2]>(member)
                    .map_err(|_| PluginError::internal("片库关联成员无效"))?;
            }
        }
        Ok(())
    }
}
pub struct Library {
    path: PathBuf,
    data: Mutex<Data>,
    sync: Option<std::sync::Arc<crate::sync::Sync>>,
}
fn key(parts: &[&str]) -> String {
    serde_json::to_string(parts).unwrap()
}
fn ident<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| PluginError::invalid(format!("{k} 标识无效")))
}
fn flag(v: &Value, k: &str) -> Result<Option<bool>> {
    v.get(k)
        .map(|v| {
            v.as_bool()
                .ok_or_else(|| PluginError::invalid(format!("{k} 必须为布尔值")))
        })
        .transpose()
}
pub(crate) fn progress_key(p: &Value) -> Result<String> {
    let playlist = if p.get("playlistId").is_some() {
        Some(ident(p, "playlistId")?)
    } else {
        None
    };
    Ok(serde_json::to_string(&json!([
        ident(p, "pluginId")?,
        ident(p, "mediaId")?,
        playlist,
        ident(p, "episodeId")?
    ]))
    .unwrap())
}
impl Library {
    pub fn open(path: PathBuf) -> Result<Self> {
        let data = if path.exists() {
            serde_json::from_slice(&std::fs::read(&path)?)
                .map_err(|_| PluginError::internal("本地片库损坏，原文件已保留"))?
        } else {
            Data::default()
        };
        Ok(Self {
            path,
            data: Mutex::new(data),
            sync: None,
        })
    }
    // Local deletions become tombstones so other devices remove the same records.
    pub fn with_sync(mut self, sync: std::sync::Arc<crate::sync::Sync>) -> Self {
        self.sync = Some(sync);
        self
    }
    pub fn snapshot(&self) -> Result<Data> {
        self.data
            .lock()
            .map(|data| data.clone())
            .map_err(|_| PluginError::internal("片库锁不可用"))
    }
    // Replace the whole library after validating the merged batch.
    pub fn replace(&self, data: Data) -> Result<()> {
        data.validate()?;
        let mut lock = self
            .data
            .lock()
            .map_err(|_| PluginError::internal("片库锁不可用"))?;
        atomic_write(
            &self.path,
            &serde_json::to_vec(&data).map_err(|_| PluginError::internal("无法保存片库"))?,
        )?;
        *lock = data;
        Ok(())
    }
    pub fn operation(&self, action: &str, p: &Value) -> Result<Value> {
        let mut lock = self
            .data
            .lock()
            .map_err(|_| PluginError::internal("片库锁不可用"))?;
        let mut data = lock.clone();
        let mut tombstones: Vec<String> = Vec::new();
        let out = match action {
            "list" => {
                let mut entries = data.entries;
                for progress in data.progress.values() {
                    let Some(plugin) = progress["pluginId"].as_str() else { continue };
                    let Some(media) = progress["mediaId"].as_str() else { continue };
                    if let Some(entry) = entries.get_mut(&key(&[plugin, media])) {
                        let value = entry.as_object_mut().unwrap().entry("episodeProgress")
                            .or_insert_with(|| json!([]));
                        value.as_array_mut().unwrap().push(json!({
                            "playlistId": progress["playlistId"],
                            "episodeId": progress["episodeId"],
                            "completed": progress["completed"] == true
                        }));
                    }
                }
                return Ok(json!(entries.values().collect::<Vec<_>>()));
            }
            "get" => data
                .entries
                .get(&key(&[ident(p, "pluginId")?, ident(p, "mediaId")?]))
                .cloned()
                .unwrap_or(Value::Null),
            "sources.get" => {
                let k = key(&[ident(p, "pluginId")?, ident(p, "mediaId")?]);
                json!(data
                    .associations
                    .get(&k)
                    .into_iter()
                    .flatten()
                    .filter(|other| **other != k)
                    .filter_map(|other| data.entries.get(other))
                    .collect::<Vec<_>>())
            }
            "sources.link" => {
                // Validate the entire pair before changing either entry or its associations.
                let pair = ["from", "to"].map(|side| -> Result<(String, &str, Value)> {
                    let plugin = ident(&p[side], "pluginId")?;
                    let item = model::media_item(p[side]["item"].clone(), true)
                        .map_err(|_| PluginError::invalid(format!("{side} 片库条目无效")))?;
                    let k = key(&[plugin, ident(&item, "id")?]);
                    Ok((k, plugin, item))
                });
                let [from, to] = pair;
                let from = from?;
                let to = to?;
                if from.0 == to.0 {
                    return Err(PluginError::invalid("不能关联同一个来源条目"));
                }
                let mut group = BTreeSet::from([from.0.clone(), to.0.clone()]);
                for k in [&from.0, &to.0] {
                    if let Some(existing) = data.associations.get(k) {
                        group.extend(existing.iter().cloned());
                    }
                }
                for (k, plugin, item) in [from, to] {
                    let entry = data.entries.entry(k).or_insert_with(|| json!({
                        "pluginId":plugin,"mediaId":item["id"],"favorite":false,"tracking":false,"updatedAt":now()
                    }));
                    entry["item"] = item;
                }
                for k in &group {
                    data.associations.insert(k.clone(), group.clone());
                }
                Value::Null
            }
            "put" => {
                let plugin = ident(p, "pluginId")?;
                let item = model::media_item(p["item"].clone(), true)
                    .map_err(|_| PluginError::invalid("片库条目无效"))?;
                let id = ident(&item, "id")?;
                let k = key(&[plugin, id]);
                let mut entry=data.entries.get(&k).cloned().unwrap_or_else(||json!({"pluginId":plugin,"mediaId":id,"favorite":false,"tracking":false,"updatedAt":now()}));
                entry["item"] = item;
                entry["updatedAt"] = json!(now());
                for f in ["favorite", "tracking"] {
                    if let Some(value) = flag(p, f)? {
                        entry[f] = json!(value);
                    }
                }
                if let Some(v) = p.get("latestLabel") {
                    entry["latestLabel"] = json!(v
                        .as_str()
                        .ok_or_else(|| PluginError::invalid("latestLabel 必须为文本"))?
                        .chars()
                        .take(200)
                        .collect::<String>());
                }
                data.entries.insert(k, entry.clone());
                entry
            }
            "progress.set" => {
                let plugin = ident(p, "pluginId")?;
                let media = ident(p, "mediaId")?;
                let playlist = if p.get("playlistId").is_some() {
                    Some(ident(p, "playlistId")?)
                } else {
                    None
                };
                let episode = ident(p, "episodeId")?;
                for field in ["positionSec", "durationSec"] {
                    if (field == "positionSec" || p.get(field).is_some())
                        && !p[field].as_f64().is_some_and(|n| n.is_finite() && n >= 0.0)
                    {
                        return Err(PluginError::invalid(format!("{field} 必须为非负秒数")));
                    }
                }
                let k = key(&[plugin, media]);
                let mut progress = json!({"pluginId":plugin,"mediaId":media,"episodeId":episode,"positionSec":p["positionSec"],"at":now()});
                if let Some(playlist) = playlist {
                    progress["playlistId"] = json!(playlist);
                }
                if let Some(v) = p.get("durationSec") {
                    progress["durationSec"] = v.clone();
                }
                let progress_id = progress_key(p)?;
                let completed = flag(p, "completed")?.unwrap_or(false)
                    || data.progress.get(&progress_id).is_some_and(|old| old["completed"] == true);
                if completed {
                    progress["completed"] = json!(true);
                }
                if let Some(e) = data.entries.get_mut(&k) {
                    e["lastProgress"] = progress.clone();
                    e["updatedAt"] = json!(now());
                } else {
                    return Err(PluginError::invalid("请先保存片库条目"));
                }
                data.progress.insert(progress_id, progress.clone());
                progress
            }
            "progress.get" => data
                .progress
                .get(&progress_key(p)?)
                .cloned()
                .unwrap_or(Value::Null),
            "history.clear" => {
                tombstones = data
                    .progress
                    .values()
                    .filter_map(crate::sync::progress_record_key)
                    .collect();
                data.progress.clear();
                for e in data.entries.values_mut() {
                    e.as_object_mut().unwrap().remove("lastProgress");
                }
                Value::Null
            }
            "history.remove" => {
                let items = p["items"].as_array()
                    .ok_or_else(|| PluginError::invalid("items 必须为作品数组"))?;
                if items.is_empty() || items.len() > 500 {
                    return Err(PluginError::invalid("一次选择 1–500 部作品"));
                }
                let selected = items.iter().map(|item| {
                    Ok(key(&[ident(item, "pluginId")?, ident(item, "mediaId")?]))
                }).collect::<Result<BTreeSet<_>>>()?;
                tombstones = data
                    .progress
                    .values()
                    .filter(|progress| {
                        selected.contains(&key(&[
                            progress["pluginId"].as_str().unwrap(),
                            progress["mediaId"].as_str().unwrap(),
                        ]))
                    })
                    .filter_map(crate::sync::progress_record_key)
                    .collect();
                data.progress.retain(|_, progress| {
                    !selected.contains(&key(&[progress["pluginId"].as_str().unwrap(), progress["mediaId"].as_str().unwrap()]))
                });
                for k in selected {
                    if let Some(entry) = data.entries.get_mut(&k) {
                        entry.as_object_mut().unwrap().remove("lastProgress");
                    }
                }
                Value::Null
            }
            _ => return Err(PluginError::new("UNSUPPORTED", "未知片库操作")),
        };
        if !matches!(action, "list" | "get" | "progress.get" | "sources.get") {
            atomic_write(&self.path, &serde_json::to_vec(&data).unwrap())?;
            *lock = data;
            if let Some(sync) = &self.sync {
                sync.record_tombstones(tombstones)?;
            }
        }
        Ok(out)
    }
}
