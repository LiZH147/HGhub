# 多端同步 v1 契约（宿主 / 界面 / 插件）

> 本文件是实现依据，三方各自按此编码；设计背景与取舍见 [sync-plugin-plan.md](sync-plugin-plan.md)。
> 记录格式 version = 1；宿主协议升到 1.1（次版本增量）。

## 0 命名与版本

| 项 | 值 |
| --- | --- |
| 插件 kind | `kind: "sync"` |
| 能力方法 | `sync.list` / `sync.get` / `sync.put` |
| `hg.env.protocol` | `"1.1.0"` |
| 记录格式 | `v = 1` |
| 状态目录 | `<应用数据>/hpp/sync/` |

## 1 模块边界

| 层 | 位置 | 职责 |
| --- | --- | --- |
| 宿主 | `src-tauri/crates/hpp/src/sync.rs` | 记录化、加密、合并、应用、状态、限频 |
| 宿主 | `manager.rs` / `library.rs` / `ipc.rs` | 能力调度、片库与设置快照/应用、IPC 动作 |
| 界面 | `src/plugins/syncClient.ts` / `syncScope.ts` / `SettingsSync.tsx` | 触发、偏好白名单、状态展示 |
| 插件 | `examples/plugin-sync-webdav.js` | WebDAV 读写、认证、锁；**不做加密、不做合并** |

## 2 本机状态

`sync/state.json`

```json
{
  "deviceId": "9f3c…",
  "deviceLabel": "Windows 桌面",
  "enabled": false,
  "pluginId": null,
  "scope": { "library": true, "prefs": true, "pluginSettings": true, "installed": true },
  "autoIntervalMin": 0,
  "lastSyncAt": null,
  "lastResult": null
}
```

`sync/secret.json`（仅本机，权限同插件存储；不存口令）

```json
{ "salt": "<base64 16B>", "iterations": 120000, "key": "<base64 32B>", "check": { "iv": "<base64 12B>", "ct": "<base64>" } }
```

`lastResult` = `{ "ok": bool, "pushed": n, "pulled": n, "removed": n, "ignored": n, "at": ms, "error": { "code": str, "message": str } | null }`

## 3 加密（v1 必做，宿主侧实现）

1. **派生**：`PBKDF2-HMAC-SHA256(UTF-8 口令, salt, 120000)` → 32 字节密钥。
2. **校验**：`AES-256-GCM(key, iv=随机 12B, aad="hghub-sync-check")` 加密固定明文 `"hghub-sync-v1"`，把 `{iv, ct}` 存进 `secret.json.check`，同时写进远端 `meta.encryption`。
3. **键名不透明化**：`opaque = hex(HMAC-SHA256(key, "hghub-sync-key\0" + logicalKey))`，64 个十六进制字符。
4. **记录值**：明文负载 `{ "key": logicalKey, "deleted": bool, "value": <Json>? }` 以 UTF-8 序列化后
   `AES-256-GCM(key, iv=随机 12B, aad=opaque)`，远端值为 `{ "v": 1, "iv": "<b64>", "ct": "<b64>" }`。
5. **口令校验**：同步开始先取 `meta.encryption`；`
   ` 记录不存在则用本机 salt 生成并写入；存在则用 `check` 验证密钥，不匹配返回 `AUTH_INVALID`「同步口令不正确」，本次不写任何记录。
6. **失败隔离**：单条解密失败计入 `ignored` 并跳过该条，不中断整次同步。
7. `meta.encryption` 是唯一明文记录，逻辑键固定 `meta.encryption`，远端键名同为 `meta.encryption`（不做 HMAC），值 `{ "v": 1, "salt": b64, "iterations": 120000, "check": { iv, ct } }`。

## 4 逻辑记录键与值

键用「命名空间 + JSON 数组」拼接，数组编码与 `library.rs` 的 `key()` 完全一致（`serde_json::to_string`）。

| 逻辑键 | 值 | 说明 |
| --- | --- | --- |
| `lib.entry:` + `[pluginId, mediaId]` | `{ "item": MediaItem, "favorite": bool, "tracking": bool, "latestLabel"?: string, "updatedAt": ms }` | 不含 `lastProgress` |
| `lib.progress:` + `[pluginId, mediaId, playlistId?, episodeId]` | `{ "positionSec": n, "durationSec"?: n, "at": ms }` | `at` 判新旧 |
| `lib.assoc:` + `[pluginId, mediaId]` | `{ "group": [ "<[pluginId, mediaId]>" … ] }` | 并集合并，元素是同款 JSON 数组字符串 |
| `pref.app:` + `<localStorage key>` | 该键的 JSON 值 | 白名单见 §9 |
| `pref.plugin:` + `[pluginId, settingKey]` | 设置值 | 只同步非 `password` 项 |
| `plugin.installed:` + `<pluginId>` | `{ "id", "name", "version", "source"?, "updateUrl"? }` | 目标设备未安装时进"待补齐" |

删除用墓碑：记录 `deleted: true`、不带 `value`。

## 5 插件接口

```ts
sync: {
  list(params: { prefix?: string; cursor?: string }, ctx): Page<{ key: string; updatedAt: number }>
  get(params: { keys: string[] }, ctx): { records: SyncRecord[]; missing: string[] }
  put(params: { records: SyncRecord[] }, ctx): { ignored?: { key: string; reason: string }[] }
  begin?(params: { deviceId: string; mode: "full" | "pull" }, ctx): void   // 可选加锁
  end?(params: { deviceId: string }, ctx): void
}

interface SyncRecord {
  key: string;        // 不透明键，插件不得解析
  updatedAt: number;  // Unix 毫秒
  deviceId: string;
  deleted?: true;
  value?: Json;       // 密文封装或 meta.encryption 明文
}
```

约束：`keys ≤ 200`；`records ≤ 200` 且序列化后 ≤ 1 MiB；错误码只用现有集合（`AUTH_REQUIRED`/`AUTH_EXPIRED`/`NETWORK`/`TIMEOUT`/`UPSTREAM_ERROR`/`UPSTREAM_CHANGED`/`RATE_LIMITED`/`UNSUPPORTED`/`INTERNAL`）。

## 6 一次同步的固定顺序（宿主 `sync.run`）

1. 读 `state.json` 与 `secret.json`；未设置口令 → 直接返回错误 `AUTH_REQUIRED`「请先设置同步口令」。
2. `sync.get` 取 `["meta.encryption"]`；无则用本机值 `sync.put` 建一条（`updatedAt` = 现在）。
3. 校验 `check`。
4. `sync.list` 分页取全部 `{ key, updatedAt }`（最多 3 页，超过则本次只处理已取到的键）。
5. 生成本地记录集合（本地无删除语义的记录不出墓碑；删除后清除的记录已由 `library.sync_dump` 之外单独维护墓碑表，见 §7）。
6. 计算待拉取：远端有、且本地缺或远端更新。`sync.get` 分批拉取 → 解密 → 合并（§8）。
7. 应用本地：`library.sync_load`、`manager.plugin_settings_apply`、安装清单只更新"待补齐"视图，不自动安装。
8. `sync.put` 分批推送变化记录（含墓碑）。
9. 写 `state.json` 的 `lastSyncAt`/`lastResult`/`history`，返回 `sync.run` 结果。

补充两条 v2 约定：

- **加锁**：插件实现 `sync.begin`/`sync.end` 时，第 2 步之前 `begin`，第 9 步之后无论成败都尽力 `end`。`begin` 抛 `RATE_LIMITED` → 自动触发跳过本轮（写 `lastResult.ok=false` + error），手动触发把错误返回用户。
- **增量跳过**：`state.json` 维护 `pushedAt`（逻辑键 → 本机成功推送的毫秒时间）。第 6 步只拉取「远端 `list.updatedAt` 大于该键水位」或「没有水位」的记录；首次同步全量。推送成功后写入水位。水位用本机时钟，宁可多拉一次也不漏。

## 7 墓碑表

合并需要知道"本地删过什么"。宿主在 `sync/state.json` 同目录维护 `tombstones.json`：

```json
{ "<logicalKey>": { "updatedAt": ms, "deviceId": "…" } }
```

写入时机：`history.clear`、`history.remove`、本地删除条目（若有）；保留 90 天，推送成功后裁剪。

## 8 合并规则

| 记录 | 规则 |
| --- | --- |
| `lib.entry` | 比 `updatedAt`；相等时比 `deviceId` 字典序（大者胜） |
| `lib.progress` | 比 `at`；相等时取 `positionSec` 大者；再相等比 `deviceId` |
| `lib.assoc` | `group` 并集；`updatedAt` 取两者较大值 |
| `pref.app` / `pref.plugin` | 比 `updatedAt`；相等比 `deviceId` |
| `plugin.installed` | 比 `updatedAt` |
| 墓碑 | 墓碑时间 ≥ 对端记录时间 → 删除本地；否则保留记录（对端较新说明已重新添加） |

合并必须幂等：同一批远端记录重复应用不改变本地状态。

## 9 界面职责

**偏好白名单**（`syncScope.ts`，键集合固定，不允许动态扩张）

| 键 | 同步 |
| --- | --- |
| `hpp.theme` / `hpp.startPage` / `hpp.cardColumns` / `hpp.startMuted` / `hpp.volume` / `hpp.preferences` | 是 |
| `hpp.playback.servers` / `hpp.searchHistory` | 否 |

**触发点**：启动后 5 秒（已启用 + 有口令 + 有插件）、手动按钮、片库写入后去抖 20 秒、播放 `pause`/`end` 后 30 秒、`autoIntervalMin` 定时（0 = 关闭），失败后 60 秒内不自动重试。

**写回**：`sync.run` 返回的 `applied.appPrefs` 存在时才写 `localStorage`，写后派发 `hpp.sync.applied`；界面只在 `prefsRev` 变化时重载偏好 Provider，不整页刷新。

**事件**：`hpp.sync.changed`（状态变化）、`hpp.sync.applied`（偏好已写回）。

## 10 WebDAV 插件职责（`examples/plugin-sync-webdav.js`）

设置项：`endpoint`（如 `https://dav.jianguoyun.com/dav/`）、`root`（默认 `hghub-sync`）、`user`、`password`（坚果云用「应用专用密码」）。

| 方法 | 实现 |
| --- | --- |
| `list` | `PROPFIND Depth: 1` 列 `records/`，从文件名还原不透明键，`updatedAt` 取 `getlastmodified`；缺失时返回 0 迫使宿主全量拉取 |
| `get` | 逐个 `GET`，404 计入 `missing` |
| `put` | 逐个 `PUT`，首次自动 `MKCOL` 建目录；单条失败进 `ignored`，不整批失败 |
| 并发 | v1 不加锁。插件没有「同步开始/结束」钩子，加锁无法可靠释放；同一记录并发写由宿主 LWW 收敛，最坏情况是下一轮同步才对（v2 候选） |

## 11 v1 验收用例

1. 首次同步：空远端 + 有片库 → 全部推送，远端出现记录文件，`meta.encryption` 存在。
2. 第二台设备：同口令 → 拉取并落库；片库、进度、设置、偏好、安装清单一致。
3. 口令不同 → 返回 `AUTH_INVALID`，远端文件不被改写。
4. 进度冲突：A 播到 600s（较早）、B 播到 300s（较晚）→ 结果 300s。
5. 删除历史：A 清空 → B 同步后历史消失、收藏保留；C（离线后回来）不会"复活"。
6. 插件设置：改非密码项同步；`password` 项永不上传。
7. 应用偏好：主题 / 卡片列数 / 成人开关 / 首页来源同步生效。
8. 安装清单：B 缺某插件 → 出现"待补齐"，点击后走导入流程。
9. 断网 / 401 / 超时：只影响同步状态，播放与片库读写正常。
10. 换口令：远端记录全部用新密钥重写，旧口令设备报错且不覆盖数据。

## 12 IPC 动作（界面 → 宿主，走 `hpp_manage`）

| 动作 | 入参 | 返回 |
| --- | --- | --- |
| `sync.state` | — | `SyncState` |
| `sync.configure` | `{ enabled?, pluginId?, deviceLabel?, scope?, autoIntervalMin? }` | `SyncState` |
| `sync.passphrase.set` | `{ passphrase }` | `SyncState` |
| `sync.run` | `{ requestId, appPrefs, mode?: "full" \| "pull" }` | `SyncRunResult` |
| `sync.reset.remote` | `{ requestId }` | `SyncRunResult` |
| `sync.overwrite.remote` | `{ requestId }` | `SyncRunResult` |
| `sync.forget` | — | `SyncState` |

```ts
interface SyncState {
  deviceId: string; deviceLabel: string; enabled: boolean; pluginId: string | null;
  scope: { library: boolean; prefs: boolean; pluginSettings: boolean; installed: boolean };
  autoIntervalMin: number;                 // 0 表示关闭；最小 30
  lastSyncAt: number | null;
  lastResult: { ok: boolean; pushed: number; pulled: number; removed: number; ignored: number; at: number;
                error: { code: string; message: string } | null } | null;
  passphraseSet: boolean;                  // 派生字段，不在 state.json 里持久化
  pending: { id: string; name: string; version: string; source?: string }[];  // 远端有、本机没装的插件
  history: { at: number; ok: boolean; pushed: number; pulled: number; removed: number; ignored: number;
             error: { code: string; message: string } | null }[];   // 最近 20 条，新在前
}
```

- `mode` 省略时按 `full`（先拉后推）。`pull` 只拉不推。`reset.remote` / `overwrite.remote` 不收 `appPrefs`，按本机当前状态执行。
- `SyncRunResult.applied.appPrefs` 只在偏好确有变化时出现；界面写回后派发 `hpp.sync.applied`。
- 业务失败（网络、凭据、口令不符）一律 `ok: false` + `error`，不抛异常；只有参数非法才抛 `INVALID_ARGUMENT`。

## 13 内置化（v3）：宿主直连存储

同步不再依赖插件。宿主内置 WebDAV 传输，插件通道保留给自建/特殊后端。

### 13.1 传输配置

`sync/transport.json`（仅本机，含凭据，不参与同步）

```json
{ "kind": "builtin-webdav", "endpoint": "https://dav.jianguoyun.com/dav/", "root": "hghub-sync",
  "user": "me@example.com", "password": "app-specific-password" }
```

- `kind`：`builtin-webdav`（默认）或 `plugin`（用 `state.pluginId` 指定的同步插件）。
- 内置 WebDAV 与插件语义一致：`list` / `get` / `put` / `begin`-`end`（`v1/lock.json`，10 分钟过期）。
- 内置请求走宿主既有网络层（同一 DNS 策略、代理、超时与限速），不新开绕过策略的客户端。
- 凭据只落在本机 `transport.json`，不进入同步记录。

### 13.2 `sync.state` 增量

```ts
transport: { kind: "builtin-webdav" | "plugin"; endpoint?: string; root?: string; user?: string; hasPassword: boolean; pluginId?: string }
scope: { libraryEntry: boolean; progress: boolean; assoc: boolean; prefs: boolean; pluginSettings: boolean; installed: boolean }
lastResult: { …; remaining?: number; complete?: boolean; conflicts?: { key: string; local: Json; remote: Json; at: number }[] }
```

- `scope` 由四个粗粒度改为六个按记录类型；旧 `library` 读入时展开为 `libraryEntry` + `progress` + `assoc`。
- `remaining`/`complete`：单方向 2000 条上限未处理完时的余量与是否完成。
- `conflicts`：仅 `pluginSettings` 出现“两端 5 分钟内都改过且值不同”时记录；未处理时保持 LWW 结果，同一冲突不重复报告。
- 处理冲突：`sync.conflicts.resolve({ key, choice: "local" | "remote" })` → 返回 `SyncState`；选中值以当前时间写回并推送一次，未知 key 抛 `INVALID_ARGUMENT`。

### 13.3 换口令与重加密

`sync.passphrase.set` 增加可选 `current`：

- 首次设置只给 `passphrase`。
- 更换口令必须同时给 `current`：旧口令派生旧密钥 → 拉全量远端记录并解密 → 用新密钥重写同键 → 多余键写墓碑 → 更新 `secret.json` 与 `meta.encryption.check`。任一步失败回滚旧 `secret.json`，不留半新半旧远端。
- 旧口令不对：`AUTH_INVALID`「当前同步口令不正确」。

### 13.4 界面

- 存储位置：内置 WebDAV（默认）/ 插件；内置时填地址、目录、用户名、应用密码，并提供“测试连接”。
- 同步范围：六个开关。
- 结果行：`complete` false 时提示“还有 n 条，继续同步”；有冲突时显示条数并逐条选择。
- 换口令：要求“当前口令 + 新口令”，成功提示“远端已用新口令重写”。
