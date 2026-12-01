# 写一个同步插件

多端同步由宿主完成，插件只负责把记录存到远端。（协议细节见[能力模块 §18](../plugin-protocol/06-capabilities.md#18-sync同步插件)。）
**同步现在是内置功能**：设置 → 同步 里直接把记录存到自己的 WebDAV（坚果云、Nextcloud、群晖都行），不需要装插件。插件通道仍然保留，供自建服务或对象存储使用——参考实现见 [examples/plugin-sync-webdav.js](https://github.com/Minireel/HGhub/blob/main/examples/plugin-sync-webdav.js)（WebDAV）、[examples/plugin-sync-http.js](https://github.com/Minireel/HGhub/blob/main/examples/plugin-sync-http.js)（自建 REST）与 [examples/plugin-sync-s3.js](https://github.com/Minireel/HGhub/blob/main/examples/plugin-sync-s3.js)（S3 兼容）。
本地回归：`pnpm test:sync-plugins`（用 `tests/webdav-fixture.mjs`、`tests/sync-http-fixture.mjs` 两个参考服务跑通 list/get/put、缺失键、错凭据与锁冲突）。

## 分工

| 谁 | 负责 |
| --- | --- |
| 宿主 | 收集片库、进度、应用偏好与插件设置；加密记录；合并冲突；写回本地；限频 |
| 插件 | 按不透明键读写记录：列目录、读、写、认证、建目录 |

插件**不**需要、也**不应该**做这些：解析键、解密、合并、判断生死、画界面、决定何时同步。

## 最小骨架

```js
export const meta = {
  id: "sync-demo", name: "示例同步", version: "1.0.0", protocol: 1,
  kind: "sync",
  settings: [{ key: "endpoint", type: "text", label: "服务器地址" }],
};

export default function (hg) {
  return {
    sync: {
      async list({ cursor }) { return { items: [], next: null }; },   // [{ key, updatedAt }]
      async get({ keys }) { return { records: [], missing: keys }; },  // 记录原样返回
      async put({ records }) { return {}; },                           // 覆盖写；失败进 ignored
    },
  };
}
```

## 三个方法

| 方法 | 入参 | 返回 | 限制 |
| --- | --- | --- | --- |
| `list` | `{ prefix?, cursor? }` | `{ items: [{ key, updatedAt }], next }` | 不需要返回值；分页用 `next` |
| `get` | `{ keys: string[] }` | `{ records, missing }` | `keys ≤ 200`；不存在放 `missing` |
| `put` | `{ records }` | `{ ignored?: [{ key, reason }] }` | ≤ 200 条 / 1 MiB；覆盖写 |

记录形状：`{ key, updatedAt, deviceId, deleted?, value? }`。`value` 是宿主加密后的不透明对象，原样存、原样取，不要改动也不要尝试解读。

- `key` 是 64 位十六进制摘要或 `meta.encryption`，**当作不透明字符串**：可以拿它当文件名（建议直接 `key + ".json"`），但不能假设它与作品 ID 有关。
- `updatedAt` 用服务器时间或文件修改时间回填都可以；返回 0 会让宿主做一次全量拉取（安全但慢）。
- 单条写失败放进 `ignored`，不要整批抛错：宿主会保留未推送的记录，下一次再发。

## 什么时候被调用

只在同步触发点被调用：应用启动后、用户点「立即同步」、片库写入去抖后、播放暂停/结束后、以及用户设置的自动同步间隔。插件不常驻、没有定时器，也不需要轮询。

## 配置项

用 `meta.settings` 声明，宿主渲染在设置页的同步分组里：

- `text`：服务器地址、目录、用户名。
- `password`：口令类凭据，界面掩码，且**不会**被同步到其他设备。

## 错误怎么抛

| 情形 | 错误码 | 用户看到 |
| --- | --- | --- |
| 没填配置 | `INVALID_ARGUMENT` | 提示去补设置 |
| 未登录/缺凭据 | `AUTH_REQUIRED` | 引导补凭据 |
| 凭据被拒（401/403） | `AUTH_INVALID` | 提示检查账号密码 |
| 远端限流或不可用 | `RATE_LIMITED` / `UPSTREAM_ERROR` | 状态行显示原因，60 秒内不再自动重试 |

同步失败不影响播放与片库读写，所以宁可抛明确错误，也不要用空结果伪装成功。

## WebDAV 要点

- 需要 `hg.http` 的 `PROPFIND`（列目录，带 `Depth: 1`）与 `MKCOL`（建目录），宿主 1.1 起支持。
- 首次同步逐级建目录时，已存在的集合会返回 `405`，按成功处理。
- 坚果云：地址填 `https://dav.jianguoyun.com/dav/`，密码用账号里的**应用专用密码**，不要用登录密码。
- 自建 NAS 只有 http 时可以声明 `allowInsecureHttp`，但凭据会明文上网；能上 https 就不要走 http。
- `credentials: "omit"` + 显式 `Authorization` 头，不要把凭据交给 Cookie 罐。

## 测试

- 假宿主：`src/plugins/mockHost.ts` 已实现 `sync`，可以在 Node 里直接跑三个方法。
- 真实宿主：导入插件 → 设置页填配置与口令 → 点「立即同步」→ 看状态行与远端目录。
- 两台设备用同一个同步口令才算同一份数据；口令不同会直接报「同步口令不正确」，不会写坏远端。

## 分发

单文件插件 + `manifest.json` 列表，和内容源插件一样导入与订阅。README 里写清楚：这是插件，不是官方同步服务；数据存在用户自己的服务器上。
