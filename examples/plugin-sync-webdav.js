export const meta = {
  id: "sync-webdav",
  name: "WebDAV 同步",
  version: "1.0.0",
  protocol: 1,
  kind: "sync",
  // 自建 NAS 常见 http 部署；能用 https 就不要用 http，凭据在 http 下是明文。
  allowInsecureHttp: true,
  description: "把片库、播放进度、应用与插件配置同步到自己的 WebDAV 目录",
  settings: [
    { key: "endpoint", type: "text", label: "服务器地址", placeholder: "https://dav.jianguoyun.com/dav/", description: "坚果云请填 https://dav.jianguoyun.com/dav/" },
    { key: "root", type: "text", label: "目录", default: "hghub-sync" },
    { key: "user", type: "text", label: "用户名", description: "坚果云为账号邮箱" },
    { key: "password", type: "password", label: "应用专用密码", description: "坚果云：账户信息 → 安全选项 → 添加应用" },
  ],
};

/** Runtime: opaque keys in, opaque keys out. Never parses keys, never touches record values. */
export default function (hg) {
  const config = () => {
    const endpoint = hg.settings.get("endpoint");
    const user = hg.settings.get("user");
    const password = hg.settings.get("password");
    const root = hg.settings.get("root") || "hghub-sync";
    if (typeof endpoint !== "string" || !/^https:\/\/[^\s]+$/i.test(endpoint.trim())) {
      throw new hg.PluginError("INVALID_ARGUMENT", "请先在插件设置里填写 WebDAV 地址（https）");
    }
    if (typeof user !== "string" || !user.trim() || typeof password !== "string" || !password) {
      throw new hg.PluginError("INVALID_ARGUMENT", "请先在插件设置里填写 WebDAV 用户名与应用专用密码");
    }
    const base = endpoint.trim().replace(/\/+$/, "");
    const segments = String(root).split("/").map(s => s.trim()).filter(Boolean);
    return { base, segments, auth: "Basic " + hg.codec.base64Encode(user.trim() + ":" + password) };
  };

  const encode = parts => parts.map(p => encodeURIComponent(p)).join("/");

  const pathOf = (cfg, parts) => cfg.base + "/" + encode([...cfg.segments, ...parts]);

  const call = async (cfg, { method, parts, body, contentType, depth }) => {
    const headers = { Authorization: cfg.auth };
    if (depth) headers.Depth = depth;
    if (contentType) headers["Content-Type"] = contentType;
    const res = await hg.http.fetch({
      url: pathOf(cfg, parts),
      method,
      headers,
      body,
      credentials: "omit",
      responseType: "text",
      timeoutMs: 20000,
      maxBytes: 4 * 1024 * 1024,
    });
    if (res.status === 401 || res.status === 403) {
      throw new hg.PluginError("AUTH_INVALID", "WebDAV 拒绝登录：请检查用户名与应用专用密码");
    }
    return res;
  };

  const mkcol = async (cfg, parts) => {
    const res = await call(cfg, { method: "MKCOL", parts });
    if (![200, 201, 204, 301, 302, 405].includes(res.status)) {
      throw new hg.PluginError("UPSTREAM_ERROR", "无法创建 WebDAV 目录（HTTP " + res.status + "）");
    }
  };

  const ensureDirs = async cfg => {
    for (let i = 1; i <= cfg.segments.length; i++) await mkcol(cfg, cfg.segments.slice(0, i));
    await mkcol(cfg, [...cfg.segments, "v1"]);
    await mkcol(cfg, [...cfg.segments, "v1", "records"]);
  };

  const recordsDir = cfg => [...cfg.segments, "v1", "records"];
  // Keys are hex digests or "meta.encryption"; pathOf encodes each segment once.
  const fileName = key => key + ".json";

  const parsePropfind = text => {
    const out = [];
    for (const block of text.split(/<\/(?:[A-Za-z0-9]+:)?response>/i)) {
      const href = /<(?:[A-Za-z0-9]+:)?href[^>]*>([^<]+)</i.exec(block);
      if (!href) continue;
      let name;
      try { name = decodeURIComponent(href[1].trim().split("/").filter(Boolean).pop() || ""); }
      catch { continue; }
      if (!name || name.endsWith("/") || !name.endsWith(".json")) continue;
      const when = /<(?:[A-Za-z0-9]+:)?getlastmodified[^>]*>([^<]+)</i.exec(block);
      const stamp = when ? Date.parse(when[1].trim()) : NaN;
      out.push({ key: name.slice(0, -5), updatedAt: Number.isFinite(stamp) ? stamp : 0 });
    }
    return out;
  };

  return {
    sync: {
      async list() {
        const cfg = config();
        const res = await call(cfg, { method: "PROPFIND", parts: recordsDir(cfg), depth: "1" });
        if (res.status === 404) return { items: [], next: null };
        if (res.status !== 207 && res.status !== 200 && res.status !== 301) {
          throw new hg.PluginError("UPSTREAM_ERROR", "列目录失败（HTTP " + res.status + "）");
        }
        return { items: parsePropfind(res.data), next: null };
      },

      async get({ keys }) {
        const cfg = config();
        if (!Array.isArray(keys) || keys.length === 0) return { records: [], missing: [] };
        const records = [];
        const missing = [];
        for (const key of keys) {
          if (typeof key !== "string" || !key) continue;
          const res = await call(cfg, { method: "GET", parts: [...recordsDir(cfg), fileName(key)] });
          if (res.status === 404) { missing.push(key); continue; }
          if (res.status !== 200) {
            throw new hg.PluginError("UPSTREAM_ERROR", "读取同步记录失败（HTTP " + res.status + "）");
          }
          let record;
          try { record = JSON.parse(res.data); } catch { missing.push(key); continue; }
          if (!record || typeof record !== "object" || record.key !== key) { missing.push(key); continue; }
          records.push(record);
        }
        return { records, missing };
      },

      async put({ records }) {
        const cfg = config();
        if (!Array.isArray(records) || records.length === 0) return {};
        await ensureDirs(cfg);
        const ignored = [];
        for (const record of records) {
          if (!record || typeof record.key !== "string" || !record.key) continue;
          const res = await call(cfg, {
            method: "PUT",
            parts: [...recordsDir(cfg), fileName(record.key)],
            body: JSON.stringify(record),
            contentType: "application/json",
          });
          if (res.status >= 300) ignored.push({ key: record.key, reason: "HTTP " + res.status });
        }
        return ignored.length ? { ignored } : {};
      },
    },
  };
}
