# 多端同步插件：开发方案（待评审）

> 状态：**已定稿，v1 实施中**。分支 `feat/sync-plugin`（从 `main` `364f0f8` 切出）。
> 范围：宿主新增 `sync` 能力与同步服务；同批交付 WebDAV 同步插件（参考实现）。
> 已定决策（2026-11-30）：远端先做 WebDAV；端到端加密在 **v1 必做且由宿主实现**（§11）；插件安装清单纳入同步（§7.5）；应用偏好默认含成人开关与首页来源选择。
> 三方（宿主 / 界面 / 插件）的精确契约见 [sync-contract.md](sync-contract.md)，实现以该文件为准。

## 1. 结论

1. **只靠插件实现不了同步。** 三条硬约束：①插件接触不到宿主数据（[03 §1](plugin-protocol/03-host-rules.md)）——片库在 `library.json`、插件设置在 `index.json`、应用偏好在 WebView `localStorage`，`hg.*` 里没有任何一条能读到它们；②现有 `library`/`progress` 是"插件向上游上报"，方向相反（[06 §13](plugin-protocol/06-capabilities.md)）；③插件只在被调用时运行、没有后台（[README §5](plugin-protocol/README.md)），连"什么时候同步"都无权决定。所以宿主必须新增 `sync` 能力：**宿主拼快照、宿主做合并、宿主写回本地**，插件只负责远端键值存取。§3.1 的两个参照项目同样把合并放在应用侧，印证这一点。
2. **同步范围**：片库条目（收藏/追更/元数据）、播放进度与历史、换源关联、应用偏好（白名单）、插件设置（非密码项）。
   **默认不同步**：插件存储里的令牌、`password` 类型设置、`hpp.playback.servers`、`hpp.searchHistory`、严格安全模式。
3. **协议增量、不破 1.0**：`meta.kind` 增加 `sync`；新能力 `sync.list/get/put`；`hg.env.protocol` 由 `1.0.0-dev` 升到 `1.1.0`。`meta.protocol` 仍是 `1`。
4. **合并模型**：记录级 LWW + 墓碑；进度按 `at` 取新；来源关联按并集。不做字段级三向合并、不引入服务器权威端。
5. **触发全部挂在用户可见事件上**（启动后、手动、片库写入后去抖、播放暂停/结束、退出前尽力），**不新增后台轮询**——遵守 [03 §3](plugin-protocol/03-host-rules.md) "无后台活动"。

## 2. 现状与约束（有代码佐证）

本地数据分散在四处，没有一处能被插件看到：

| 数据 | 存放位置 | 键与形状 |
| --- | --- | --- |
| 片库条目、进度、换源关联 | `src-tauri/crates/hpp/src/library.rs` → `library.json` | `Data { entries, progress, associations }`，条目键 `[pluginId, mediaId]`，进度键 `[pluginId, mediaId, playlistId?, episodeId]` |
| 插件设置 | `manager.rs` `IndexEntry.settings` → `index.json` | `pluginId → {key: value}`，值受 `meta.settings` 约束 |
| 插件持久存储 | 各插件 `store.rs` 文件 | 含登录令牌、设备随机标识 |
| 应用偏好 | WebView `localStorage` `hpp.*` | `store.tsx`（主题/启动页/音量/静音/卡片列数）、`HostContext.tsx`（`hpp.preferences`：首页来源、搜索范围、成人开关、自动播放等）、`BrowsePages.tsx`（搜索历史）、`playbackSelection.ts`（按站点记住的解析器） |
| 严格安全模式 | Rust `app_boot`/`security_set` | 网络环境相关，非账号偏好 |

约束（都不允许绕过）：

- 插件运行在独立 QuickJS 运行时，只能经 `hg.*` 与外界交互；接触不到文件系统和其他插件的数据（[03 §1](plugin-protocol/03-host-rules.md)）。
- 插件无后台：宿主不调用，插件不执行；也没有定时器常驻（[03 §3](plugin-protocol/03-host-rules.md)、[README §5](plugin-protocol/README.md)）。
- 片库主键是"插件 ID + 条目 ID"，进度另含播放列表与真实分集 ID（[07 §3](plugin-protocol/07-ecosystem.md)）。跨端只有这些 ID 相同才能对齐。
- 远端返回一律按不可信输入校验（"宽进严出"，[README §5](plugin-protocol/README.md)）。
- 协议目前把"观看记录同步"写成非目标（[README §4](plugin-protocol/README.md) 末条、[07 §6.1](plugin-protocol/07-ecosystem.md)）。本次是**显式扩展**，必须改写这两处措辞：宿主不运营同步服务，同步由插件提供远端存储。

## 3. 参考与借鉴

| 来源 | 借鉴 | 不采用 |
| --- | --- | --- |
| 本仓库 HPP（[01](plugin-protocol/01-plugin-file.md)/[03](plugin-protocol/03-host-rules.md)/[04](plugin-protocol/04-host-api.md)/[06](plugin-protocol/06-capabilities.md)/[07](plugin-protocol/07-ecosystem.md)） | 能力命名空间即实现声明；表单由宿主渲染；`hg.http`/`hg.storage` 已经够写传输层 | 绕过 `hg.*` 读写宿主数据 |
| `D:\Private\Project\HGhub-Plugin` | 单文件插件 + `manifest.json` 订阅分发；`meta.settings` 声明服务器地址与账号 | 把同步逻辑写进内容源插件 |
| 其他应用的同步实现（§3.1，已读源码） | 分域合并、时间戳 + 设备号判新旧、锁互斥、同步状态机 | 整包覆盖、周期轮询、让用户手选合并策略 |

### 3.1 其他项目的同步实现（本次已读源码）

HGhub 生态里没有同步插件：`HGhub-Plugin` 是纯内容源插件集（首页/搜索/详情/播放），与本需求无关。可参照的是别的应用怎么做同步——两个项目正好覆盖"逐条合并"和"整包覆盖"两种路线：

| 项目 | 实际做法（源码位置） | 借鉴 | 不采用 |
| --- | --- | --- | --- |
| any-listen（音乐播放器，Electron + Web） | `packages/shared/app/modules/sync/webdav/`：锁文件互斥（`webdav.ts` 的 `lockFileName`/`checkLocked`）、状态机 `idle→waiting→syncing→error` 且可取消（`sync.ts`）、`task.ts` 每 180 秒轮询；按数据域拆分（`shared/list/merge.ts`、`shared/dislike/merge.ts`），逐条按 `meta.updateTime` 比较，相等或缺失时用 `deviceId` 判定，避免第三台设备的旧数据盖掉本地 | 设备三元比较（时间 + deviceId）；按域开关；同步状态机与"下次同步时间"；加锁避免两设备同时写 | 180 秒轮询（HPP 无后台，见 §9，改为默认关闭的分钟级可选定时）；让用户手选合并策略（固定规则更可预测） |
| NextChat（Web 聊天，状态持久化在 localStorage） | `app/utils/sync.ts` 用 `merge(localState, remoteState)` 按 store 分域合并；`app/utils/cloud/webdav.ts` 把整包写进单个 `backup.json`，Basic 认证，经 `/api/webdav` 代理绕 CORS | "可序列化字段 + 分域"的切分方式；显式的连接检查与错误提示 | 单个整包文件（互相覆盖，做不了记录级增量）；自带代理（我们用 `hg.http`，Rust 网络层已统一处理代理与安全策略） |

两条结论直接落到本方案：**分域 + 时间戳 + deviceId 是同类实现的共同选择**，与 §8 的 LWW 一致；**整包覆盖在小数据量下够用，对片库（数千条、逐集进度）不够**，所以走 §7 的记录级模型。

## 4. 目标与非目标

**目标**

- G1 三端及以上（Windows / Android / 后续 macOS、Linux、iOS）共用一份远端数据，换设备后收藏、历史、进度、配置随之恢复。
- G2 远端由插件提供：WebDAV、自建 HTTP、对象存储都能写成一个插件，宿主不内置任何服务商知识。
- G3 冲突可预测：默认不打扰用户，只在需要人工决定时提示。
- G4 删除也同步：清空历史、删除某部作品的历史，在其它设备上同样生效，不会"复活"。
- G5 失败不伤本机：同步失败只影响同步状态，播放、片库读写一切照旧。

**非目标**

- N1 不同步插件文件本体、插件安装清单与更新来源（属于分发链路，见 §15）。
- N2 不同步插件存储中的令牌、Cookie 与网页登录会话。
- N3 不同步媒体缓存、封面缓存、日志。
- N4 不做实时协同，不做多端同时编辑同一记录的字段级合并。
- N5 不引入官方同步服务；宿主不收集、不上传任何数据（[03 §4](plugin-protocol/03-host-rules.md) 不变）。

## 5. 架构

```text
WebView（React）
  SettingsSync / SyncStatus / 偏好桥
      │ hpp_manage("sync.run", { appPrefs, scope })   同步触发点都在这里
      ▼
宿主同步服务（hpp::sync）
  ├─ 记录化   library.json + index.json + 传入的 appPrefs → Vec<SyncRecord>
  ├─ 合并     LWW / 并集 / 墓碑，产出 merge plan
  ├─ 应用     原子写回 library.json、index.json，返回需要写回前端的偏好
  └─ 状态     sync/state.json：deviceId、上次成功时间、上次结果
      │ 一次插件调用：sync.list / sync.get / sync.put
      ▼
同步插件（单文件 .js，kind: "sync"）
  hg.http + hg.storage → WebDAV / 自建 HTTP / 对象存储
```

职责划分：

| 层 | 负责 | 不负责 |
| --- | --- | --- |
| 界面 | 触发时机、范围开关、状态展示、账号表单、手动操作 | 记录形状与合并规则 |
| 宿主 `sync` | 记录键与值、合并、墓碑、校验、限频、状态持久化 | 远端协议、凭据 |
| 插件 | 远端读写、认证、分块、目录创建 | 数据语义、冲突决策、UI |

为什么合并必须留在宿主：合并规则属于片库/设置的数据语义。换一个同步插件、或从 WebDAV 换到自建服务时，远端记录必须仍然可用；把合并写进插件会让换插件等于丢数据。

### 5.1 一次同步的步骤

1. 读 `sync/state.json`，确认启用状态与插件已就绪。
2. `sync.list({ prefix })` 取远端键与 `updatedAt`（分页，直到 `next` 为空）。
3. 本地记录化，与远端列表比对：远端有而本地缺失或更新的键 → 需要拉取；本地有而远端没有或更旧的键 → 需要推送。
4. `sync.get({ keys })` 拉取待合并记录（每批 ≤ 200）。
5. 按 §8 合并，得到"要写回本地的记录"与"要推送的记录"。
6. 写回本地（原子替换 `library.json`、`index.json`），应用偏好记录返回给前端。
7. `sync.put({ records })` 分批推送，含墓碑。
8. 写 `sync/state.json`；界面派发 `hpp.sync.changed` 事件，片库与设置各自刷新。
9. 记录数超限或中途失败时保存进度，下次同步从剩余批次继续（可中断、可重入）。

## 6. 协议增量（HPP 1.1，次版本）

### 6.1 `meta.kind`

```js
export const meta = {
  id: "sync-webdav", name: "WebDAV 同步", version: "1.0.0", protocol: 1,
  kind: "sync",                          // 新增取值
  description: "把片库、进度与配置同步到自己的 WebDAV 目录",
  settings: [
    { key: "endpoint", type: "text", label: "服务器地址", placeholder: "https://dav.example.com/dav/" },
    { key: "root", type: "text", label: "目录", default: "hghub-sync" },
    { key: "user", type: "text", label: "用户名" },
    { key: "password", type: "password", label: "密码或应用专用密码" },
  ],
};
```

规则：

- `kind: "sync"` 的插件**不**实现 `media`/`live`/`resolver`，启用检查改为要求 `sync` 的三个方法齐全。
- 同步插件不进入首页、搜索、聚合、换源的候选范围；界面只在设置页的"同步"分组里出现。
- `mature`、`linkDomains`、`matches`、`defaultHeaders`、`timeouts` 对同步插件无意义，宿主忽略。

### 6.2 `sync` 能力

```ts
sync: {
  list(params: { prefix?: string; cursor?: string }, ctx): Page<{ key: string; updatedAt: number }>   // 不含值
  get(params: { keys: string[] }, ctx): { records: SyncRecord[]; missing: string[] }                  // keys ≤ 200
  put(params: { records: SyncRecord[] }, ctx): { ignored?: { key: string; reason: string }[] }        // records ≤ 200，≤ 1 MiB
}

interface SyncRecord {
  key: string;          // 1–256 字节 UTF-8，由宿主生成，插件不得改写
  updatedAt: number;    // 写入设备的 Unix 毫秒
  deviceId: string;     // 写入设备的随机标识，≤ 64 字符
  deleted?: true;       // 墓碑；为 true 时省略 value
  value?: Json;         // ≤ 16 KiB，纯 JSON（不允许 Uint8Array）
}
```

语义要求：

- `put` 是**覆盖写**：同键后到者覆盖先到者。插件可以选择用 `If-Match`/`ETag` 之类机制保护，但**不得**因为并发冲突而丢弃整批；单条失败放进 `ignored` 由宿主处理。
- `list` 的分页上限由插件决定，宿主按 `next` 循环；游标失效（`INVALID_ARGUMENT`）时宿主重头再列一次，最多两次。
- 三个方法都必须能在无凭据时抛出 `AUTH_REQUIRED`，在凭据失效时抛 `AUTH_EXPIRED`（沿用 [02 §8](plugin-protocol/02-runtime.md) 的错误码，不新增错误码）。
- `key` 是宿主命名空间内的稳定字符串；插件不得解析其含义，只当作不透明键。允许插件把它映射为文件名（建议 `base64url(sha256(key))`）。

### 6.3 启用、调度与限额

- 启用检查：`kind === "sync"` 时校验 `sync.list/get/put` 三个方法存在；缺失则初始化失败，报缺少的方法（[02 §6](plugin-protocol/02-runtime.md) 同款提示）。
- 宿主只允许**一个**同步插件处于启用状态；切换时保留远端数据不动，只切换读取来源。
- 调用形态与其它能力一致：`(params, ctx)`，受调用截止时间、取消与内存预算约束（[02 §5](plugin-protocol/02-runtime.md)）。
- 上游友好（补进 [03 §3](plugin-protocol/03-host-rules.md)）：同一设备的同步写入间隔 ≥ 30 秒；单次同步最多 3 轮 `list` 分页、每轮 `get`/`put` 各 ≤ 200 条；失败后 1 分钟内不自动重试。

### 6.4 兼容

- 1.0 宿主：不认 `kind: "sync"`，导入后在插件列表标"需要更新应用"，不执行工厂（[07 §1.3](plugin-protocol/07-ecosystem.md) 的 requires 同款处理）。
- 1.1 宿主：旧插件不受影响；没有同步插件时设置页的"同步"分组只显示"安装一个同步插件"的引导。
- `hg.env.protocol` 变为 `1.1.0`；插件用能力/方法探测，不比较版本号（[07 §1.2](plugin-protocol/07-ecosystem.md) 不变）。

## 7. 同步记录模型

### 7.1 记录键

键由宿主生成，命名空间 + 与 `library.rs` 一致的 JSON 数组编码，避免 ID 里的 `/`、空格破坏键结构：

| 记录键 | 值 | 默认 | 合并 |
| --- | --- | --- | --- |
| `lib.entry` + `[pluginId, mediaId]` | `{ item, favorite, tracking, latestLabel?, updatedAt }` | 开 | LWW（按 `updatedAt`） |
| `lib.progress` + `[pluginId, mediaId, playlistId?, episodeId]` | `{ positionSec, durationSec?, at }` | 开 | 取 `at` 较大者 |
| `lib.assoc` + `[pluginId, mediaId]` | `{ group: [key...] }` | 开 | 并集 |
| `pref.app` + `<localStorage key>` | 该键的值（见 §7.3） | 开 | LWW |
| `pref.plugin` + `[pluginId, settingKey]` | 设置值 | 开（非 `password`） | LWW |
| `pref.plugin` + `[pluginId, "*"]` | 该插件设置的删除墓碑集合 | 开 | 并集 |

- 条目记录**不带** `lastProgress`；它是 `lib.progress` 的冗余投影，合并后由进度记录重建，避免两份数据不一致。
- 历史 = 进度记录的集合，宿主按 `at` 倒序在"我的"里呈现，不需要单独的 history 记录。

### 7.2 应用偏好白名单

| 键 | 内容 | 默认 |
| --- | --- | --- |
| `hpp.theme` | 深/浅色 | 同步 |
| `hpp.startPage` | 启动后打开 | 同步 |
| `hpp.cardColumns` | 每行卡片数 | 同步 |
| `hpp.startMuted` / `hpp.volume` | 启动静音、音量记忆 | 同步（可按设备关闭） |
| `hpp.preferences` | 首页来源、搜索范围、分区隐藏与排序、成人开关、自动播放、播放失败回退 | 同步（缺插件的 ID 在目标设备忽略） |
| `hpp.playback.servers` | 按站点记住的解析器 | **不同步**（按站点与设备相关） |
| `hpp.searchHistory` | 搜索历史 | **不同步**（隐私、设备相关） |
| 严格安全模式 | Rust 侧 | **不同步**（取决于本机网络环境） |

白名单写在宿主里（一份 `sync/scope.ts` 常量），不在插件里；新增 `hpp.*` 键时必须在同一提交里决定是否加入白名单。

### 7.3 插件设置

- 按 `[pluginId, settingKey]` 拆分记录，避免一个插件改一个开关整包覆盖。
- `password` 类型、以及 `meta.settings` 里已不存在的键不同步；目标设备未安装该插件时**保留远端记录**不应用（重新安装后自动生效）。
- 应用前按目标设备该插件当前的 `meta.settings` 校验类型与选项；非法值丢弃并计入告警，不阻断其余记录。

### 7.4 上限

| 项 | 上限 |
| --- | --- |
| 单记录值 | 16 KiB |
| 单次 `get`/`put` | 200 条 / 1 MiB |
| 单次同步（一个方向） | 2000 条，超出留待下次 |
| 墓碑保留 | 90 天（`put` 成功后本地裁剪） |

## 8. 合并与冲突

| 情形 | 处理 |
| --- | --- |
| 同键两端版本不同 | `updatedAt` 大者胜；完全相等时按 `deviceId` 字典序大者胜（保证收敛） |
| 进度两端不同 | 取 `at` 大者；`at` 相同取位置更大者（避免"看到一半被回退"） |
| 收藏/追更标记 | 随条目记录整体 LWW；不单独合并布尔值 |
| 来源关联 | 并集；现有实现只增不删（`library.rs` 只提供 `sources.link`），故并集即正确语义 |
| 删除（清空历史、删除某作品历史） | 写墓碑 `deleted: true`，本地同时删除；对端收到后删除并保留墓碑 |
| 远端记录值非法 | 丢弃该条并计数，不中断整次同步（宽进严出） |
| 本地缺少插件 | 保留记录，标记"来源不可用"，不应用 |

- **不做**三向字段级合并、不做"最远进度优先"（那是猜测用户意图）。
- 幂等：同一次 `pull` 重复应用结果不变；重放安全。写入本地一律走 `atomic_write`。
- 时钟偏差：记录时间来自写入设备。宿主估算本机与远端最新记录的偏差，超过 5 分钟时在状态行提示"设备时间可能不准"，**不**据此拒绝写入。
- 用户可在设置页执行"以本机覆盖远端"（把本地全部记录推为当前时间）与"清空远端记录"（生成全量墓碑），两个操作都要二次确认。

## 9. 触发、限频与失败

| 触发点 | 时机 | 说明 |
| --- | --- | --- |
| 启动后 | 首次进入界面 5 秒后 | 仅当已启用同步插件、非首次启动、有网络 |
| 手动 | 设置页"立即同步" | 绕过所有间隔限制 |
| 片库写入后 | `put`/`progress.set`/`history.*` 之后去抖 20 秒 | 合并成一次 push |
| 播放暂停/结束 | 进度落盘后 | 只 push 受影响记录 |
| 退出前 | 窗口关闭事件（已有 `window_state::save` 钩子） | 尽力而为，不阻塞退出，不等结果 |
| 定时（可选） | 应用运行期间，默认关闭，最短 30 分钟 | 由宿主调度，不是插件后台；与 `updates` 的启动自动检查同性质（[03 §3](plugin-protocol/03-host-rules.md)）。参照 any-listen 的 180 秒轮询，这里把间隔放大到分钟级并默认关闭 |
| 拉取 | 启动后、手动、每次 push 前各一次 | 保证先合并再推送，减少互相覆盖 |

- 默认无后台轮询、无可自由支配的定时器（03 §3 不变）；可选的定时同步由宿主在应用运行期间调度（最短 30 分钟、默认关闭、设置页可关），插件侧仍然只在被调用时执行。
- 失败处理：状态写入 `state.json`（时间、错误码、错误消息），设置页与"我的"显示；播放与片库读写不受影响。
- `AUTH_REQUIRED`/`AUTH_EXPIRED`：进入插件页的登录引导，与现有 `auth` 流程一致（`client.ts` 已有 `onPluginAuthFailure`）。
- `STORAGE_FULL`/`RATE_LIMITED`/`TIMEOUT`：按现有错误码展示，1 分钟内不自动重试。

## 10. 宿主实现清单

| 文件 | 改动 |
| --- | --- |
| `src-tauri/crates/hpp/src/sync.rs`（新增） | 记录编解码、合并、墓碑、作用域白名单、`state.json`、批次与限频 |
| `.../src/manager.rs` | 能力发现与调度 `sync.list/get/put`；`kind: "sync"` 的启用检查；同步插件不进内容候选 |
| `.../src/library.rs` | 新增"按合并结果应用"的入口：整批校验后原子写回 entries/progress/associations，禁止绕过现有校验 |
| `.../src/store.rs` | 复用 `atomic_write`/`now`；`state.json` 同款落盘 |
| `.../src/ipc.rs` | 内部动作 `sync.state`、`sync.configure`、`sync.passphrase.set`、`sync.run`、`sync.reset.remote`、`sync.overwrite.remote`、`sync.forget`（见 [sync-contract.md](sync-contract.md) §7） |
| `src-tauri/src/lib.rs` | 若需独立命令则补 `sync_*`；否则全部走现有 `hpp_manage` |
| `src/plugins/protocol.ts` | `kind` 联合类型加 `"sync"`；`SyncRecord`、`sync` 能力类型 |
| `src/plugins/syncClient.ts`（新增） | 触发与去抖、调用 `sync.run`、偏好的收集与写回 |
| `src/plugins/syncScope.ts`（新增） | `localStorage` 白名单常量与读写 |
| `src/plugins/SettingsSync.tsx`（新增） | 设置页"同步"分组 |
| `src/plugins/mockHost.ts` | 假宿主支持 `sync`，供插件作者单测 |
| `examples/plugin-sync-webdav.js`（新增） | 参考实现（§11） |
| `tests/`、`src-tauri/crates/hpp/tests/sync.rs`（新增） | 合并、墓碑、非法值、限频、换插件、迁移回归 |

保留现有约束：界面只经宿主命令与插件交互（[08 §9](plugin-protocol/08-frontend.md)）；插件侧不改任何现有 `hg.*` 语义。

## 11. 插件侧交付：WebDAV 参考实现

远端布局（`root` 目录下）：

记录由**宿主**加密，插件只看到不透明键与密文（§11.1）：

```text
hghub-sync/
  v1/
    lock.json                              { deviceId, at }
    records/<不透明键>.json                  { key, updatedAt, deviceId, deleted?, value: {v,iv,ct} }
    records/meta.encryption.json           { v: 1, salt, iterations, check }   // 明文，用于派生校验
```

### 11.1 端到端加密（宿主实现，v1 必做）

- 口令派生密钥、按记录 AES-256-GCM 加密、远端键名不透明化，全部在 `hpp::sync` 内完成（细节见 [sync-contract.md](sync-contract.md) §3）。
- 插件既不需要也不应该实现加密：换插件、换远端都不影响已加密数据；插件作者也拿不到明文片库。
- 口令只在本机派生一次，`sync/secret.json` 存派生结果（不存口令）；口令错误在同步前用校验记录判定，报 `AUTH_INVALID`。

- 一条记录一个文件：单条失败只影响该条，`put` 返回的 `ignored` 精确到键；不需要 `MOVE` 之类的原子重命名保障，后写覆盖即可（LWW 语义与文件覆盖天然一致）。
- 多设备并发：**v1 不加锁**。插件协议没有「同步开始 / 结束」钩子，拿到的锁无法保证释放，反而会把另一台设备卡死；记录级 LWW 加「下一次同步收敛」已足够（any-listen 能加锁是因为它的同步跑在应用侧而不是插件里）。加锁需要宿主提供 begin/end 钩子，列为 v2 候选。
- `list` = `PROPFIND Depth: 1` 读目录，文件名可解析出键片段，但**真正的时间戳**必须读文件内容或依赖 `getlastmodified`；实现选后者，缺失时降级为"全部拉取"。
- 首次同步自动 `MKCOL` 建目录；凭据用 `hg.settings`（用户填）或 `hg.webview`（网页登录）两种方式，二选一，不做自动探测。
- 全部请求走 `hg.http`（`retry: 2`、`timeoutMs: 15000`、`credentials: "omit"`，凭据走请求头），不碰 Cookie 罐。
- 分发：与 `HGhub-Plugin` 同款单文件 + `manifest.json` 订阅；README 里写清"这是插件，不是官方服务"。

## 12. 界面

设置页新增"同步"分组（[08 §8](plugin-protocol/08-frontend.md) 表内加一行）：

| 控件 | 行为 |
| --- | --- |
| 启用同步 | 开关；未安装同步插件时显示"安装同步插件" |
| 同步插件 | 单选，来自已安装的 `kind: "sync"` 插件 |
| 连接状态 | 账号（`auth.getProfile`）、上次成功时间、最近错误（错误码 + 一句话） |
| 立即同步 / 拉取远端 | 两个按钮，前者双向、后者只拉；进行中禁用并显示进度 |
| 同步范围 | 分组开关：片库与进度（默认开）、应用偏好（开）、插件设置（开）、插件安装清单（开）；音量与静音属于应用偏好白名单 |
| 设备名 | 可编辑，用于"上次由哪台设备写入"的展示；`deviceId` 不可编辑 |
| 同步口令 | 设置 / 更改进度口令（`password` 输入，仅本机派生保存）；未设置时同步按钮禁用并提示 |
| 自动同步 | 关闭 / 30 分钟 / 60 分钟 / 120 分钟，默认关闭 |
| 待补齐插件 | 远端有、本机没有的插件列成清单，点击用现有导入流程补齐（不同步文件本体） |
| 危险操作 | "以本机覆盖远端"、"清空远端记录"，二次确认 + 明确后果 |

"我的"页顶部一行同步状态（最近同步时间 / 同步中 / 失败），点进去跳到设置页的同步分组。

应用偏好写回：宿主返回需要写回的偏好集合后，前端写入 `localStorage` 并派发 `hpp.sync.applied`；各 Provider 重读自己的键。**只有**在偏好确有变化时才触发一次界面重载，避免每轮同步都刷新。

## 13. 里程碑与验收

| 阶段 | 内容 | 完成标志 |
| --- | --- | --- |
| M1 | 协议与类型：`protocol.ts`、01/06/07 草案段落、假宿主支持 `sync` | 类型可编译；假宿主能跑通一个虚构同步插件 |
| M2 | 宿主记录层：`sync.rs` 编解码、合并、墓碑、上限 | Rust 单测覆盖 LWW、并集、墓碑、非法值、时钟相等 |
| M3 | 调用与状态机 + WebDAV 参考实现 + 本地夹具 | 两个数据目录互相同步成功；断网/401/超大记录各自可复现 |
| M4 | 偏好桥与界面（设置页、我的页） | 三端手测清单通过；关闭同步后无任何插件调用 |
| M5 | 文档与分发：01/02/03/04/06/07/08、IMPLEMENTATION、status、`docs/developers/` 教程、示例插件 README | `pnpm docs:build`、`pnpm docs:test` 通过 |

验证命令：

```bash
cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test sync
cargo test --manifest-path src-tauri/crates/hpp/Cargo.toml --test content_library
pnpm test:plugins          # 含新增同步用例
pnpm build
pnpm docs:build && pnpm docs:test
```

端到端手测清单（Windows 起两个数据目录的实例）：

1. A 端收藏一部作品并播到 120 秒 → B 端同步后出现同一收藏、续播位置 120 秒。
2. B 端删除该作品历史 → A 端同步后历史消失，收藏仍在。
3. A 端改主题与卡片列数 → B 端同步后界面生效。
4. A 端改某插件设置（非密码项）→ B 端同步后该值变化；`password` 项不动。
5. 断网一次 → 两端都只显示同步失败，播放与片库读写正常；恢复后自动补齐。

## 14. 风险与取舍

| 风险 | 应对 |
| --- | --- |
| WebDAV 无事务、无 CAS | 一记录一文件 + 覆盖写；LWW 语义与文件覆盖一致，重放安全 |
| 设备时钟不准 | 以记录内 `updatedAt` 比较，偏差 > 5 分钟提示，不拒绝写入 |
| 大库（数千条） | `list`/`put` 分页，单次 200 条，可中断续传；首次全量提示耗时 |
| 墓碑膨胀 | 90 天保留，`put` 成功后本地裁剪 |
| 远端被第三方读到 | 默认不含令牌与密码；端到端加密列为 §15 的可选增强 |
| 换同步插件 | 记录模型在宿主，换远端不改变语义；`deviceId` 保留 |
| 恶意/损坏远端 | 全部记录按不可信输入校验，越界丢弃并计数，不写坏本地 |
| 两台设备同时同步 | v1 不加锁（§11）：同一记录可能被对方覆盖，LWW 会在下一轮同步收敛到时间较新的值；被覆盖的一方不会丢消息，只丢一次中间状态 |

## 15. 已定决策与版本划分

| 决策 | 结论 |
| --- | --- |
| 远端类型 | v1 只做 WebDAV（`https://dav.jianguoyun.com/dav/` 这类；坚果云用应用专用密码） |
| 端到端加密 | **v1 必做，由宿主实现**：PBKDF2-HMAC-SHA256 → AES-256-GCM，逐记录加密，远端键名不透明化 |
| 插件安装清单 | 纳入 v1：只同步 `id / name / version / source / updateUrl`，目标设备列出"待补齐"并用现有导入流程装，**不同步文件本体** |
| 应用偏好 | 默认包含成人开关与首页来源选择；目标设备缺对应插件时忽略未知 ID |

v1 交付：协议与类型、宿主同步服务、WebDAV 参考插件、设置页与"我的"同步状态、应用偏好与插件设置同步、安装清单、加密、文档。
**v2 已完成**（2026-11-30）：

- 增量同步：`pushedAt` 水位 + `meta.encryption` 时间戳，第二次同步不再全量 `get`；口令变更时强制重验。
- 可选加锁：`sync.begin` / `sync.end` 钩子；`RATE_LIMITED` 时自动同步跳过、手动同步直接提示；失败不发 `end`，避免释放别人的锁。
- 同步历史：最近 20 次结果（时间、成败、四类计数、错误码），设置页折叠面板展示。
- 自建服务：`examples/plugin-sync-http.js` + `tests/sync-http-fixture.mjs` 参考服务；`pnpm test:sync-plugins` 一个命令跑通两个插件的 12 项检查。

**v3 内置化（2026-12-01）**：同步不再依赖插件——宿主内置 WebDAV 传输（同一套 `list`/`get`/`put`/`begin`-`end` 语义，走既有网络层），设置页直接填地址与账号；插件通道与 sync 能力已于同日移除，只保留内置 WebDAV。同批交付 v2.1 的五项：

1. 换口令重加密（旧口令校验 → 远端全量重写 → 失败回滚）；
2. 同步范围拆成六类记录（收藏与条目 / 进度与历史 / 换源关联 / 应用偏好 / 插件设置 / 安装清单）；
3. 单方向 2000 条上限的余量提示与续传（`remaining`/`complete`）；
4. `examples/plugin-sync-s3.js`（S3 兼容对象存储，SigV4 已用 AWS 官方示例向量校验）；
5. `pluginSettings` 冲突的人工选择（两端 5 分钟内都改且值不同时列出）。

**内置化已落地并验证（2026-12-01）**：新增 `sync_transport.rs` 与 `sync.transport.get/set/test`，设置页可直接填 WebDAV 地址；关闭同步插件、`pluginId` 置空的条件下仍完成同步（坚果云，pushed 28）。

**仍未做**：跨版本记录迁移（密文里保留 `v` 字段）、S3/对象存储的内置化、同步日志导出、大库首轮的分片预取、五端（尤其 Android/macOS/Linux/iOS）同步验收。
