export const meta = {
  id: "sync-http",
  name: "自建同步服务",
  version: "1.0.0",
  protocol: 1,
  kind: "sync",
  description: "连接自建的 HGhub 同步服务（简单 REST，支持加锁）",
  settings: [
    { key: "endpoint", type: "text", label: "服务地址", placeholder: "https://sync.example.com/hghub" },
    { key: "token", type: "password", label: "访问令牌", description: "服务端与插件共享的随机串" },
  ],
};

/**
 * REST contract (see tests/sync-http-fixture.mjs):
 *   GET    /v1/records?since=ms      -> { items: [{ key, updatedAt }] }
 *   GET    /v1/records/{key}         -> record | 404
 *   PUT    /v1/records/{key}         -> 200/204
 *   POST   /v1/lock  { deviceId }    -> 204 | 409 busy
 *   DELETE /v1/lock?device={id}      -> 204
 * Records are opaque to the service: it stores whatever the host sealed.
 */
export default function (hg) {
  const config = () => {
    const endpoint = hg.settings.get("endpoint");
    const token = hg.settings.get("token");
    if (typeof endpoint !== "string" || !/^https?:\/\/[^\s]+$/i.test(endpoint.trim())) {
      throw new hg.PluginError("INVALID_ARGUMENT", "请先在插件设置里填写同步服务地址（http/https）");
    }
    if (typeof token !== "string" || !token) {
      throw new hg.PluginError("INVALID_ARGUMENT", "请先在插件设置里填写访问令牌");
    }
    return { base: endpoint.trim().replace(/\/+$/, ""), token };
  };

  const call = async (cfg, { method, path, body }) => {
    const headers = { Authorization: "Bearer " + cfg.token };
    if (body !== undefined) headers["Content-Type"] = "application/json";
    const res = await hg.http.fetch({
      url: cfg.base + path,
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      credentials: "omit",
      responseType: "text",
      timeoutMs: 20000,
      maxBytes: 4 * 1024 * 1024,
    });
    if (res.status === 401 || res.status === 403) {
      throw new hg.PluginError("AUTH_INVALID", "同步服务拒绝访问：请检查访问令牌");
    }
    return res;
  };

  const recordPath = key => "/v1/records/" + encodeURIComponent(key);
  // Remembered from begin so end releases the same holder; the host always pairs them.
  let lockHolder = "";

  return {
    sync: {
      async begin({ deviceId }) {
        const cfg = config();
        const res = await call(cfg, { method: "POST", path: "/v1/lock", body: { deviceId } });
        if (res.status === 409) throw new hg.PluginError("RATE_LIMITED", "另一台设备正在同步，请稍后再试");
        if (res.status >= 300) throw new hg.PluginError("UPSTREAM_ERROR", "无法获取同步锁（HTTP " + res.status + "）");
        lockHolder = typeof deviceId === "string" ? deviceId : "";
        return {};
      },

      async end() {
        const cfg = config();
        await call(cfg, { method: "DELETE", path: "/v1/lock?device=" + encodeURIComponent(lockHolder) }).catch(() => {});
        lockHolder = "";
        return {};
      },

      async list({ cursor }) {
        const cfg = config();
        const since = Number.parseInt(String(cursor || "0"), 10);
        const res = await call(cfg, { method: "GET", path: "/v1/records?since=" + (Number.isFinite(since) && since > 0 ? since : 0) });
        if (res.status === 404) return { items: [], next: null };
        if (res.status !== 200) throw new hg.PluginError("UPSTREAM_ERROR", "列取同步记录失败（HTTP " + res.status + "）");
        let body;
        try { body = JSON.parse(res.data); } catch { throw new hg.PluginError("UPSTREAM_CHANGED", "同步服务返回的不是 JSON"); }
        const items = Array.isArray(body?.items)
          ? body.items.filter(item => item && typeof item.key === "string").map(item => ({
            key: item.key,
            updatedAt: Number.isFinite(item.updatedAt) ? item.updatedAt : 0,
          }))
          : [];
        return { items, next: typeof body?.next === "string" ? body.next : null };
      },

      async get({ keys }) {
        const cfg = config();
        if (!Array.isArray(keys) || !keys.length) return { records: [], missing: [] };
        const records = [];
        const missing = [];
        for (const key of keys) {
          if (typeof key !== "string" || !key) continue;
          const res = await call(cfg, { method: "GET", path: recordPath(key) });
          if (res.status === 404) { missing.push(key); continue; }
          if (res.status !== 200) throw new hg.PluginError("UPSTREAM_ERROR", "读取同步记录失败（HTTP " + res.status + "）");
          let record;
          try { record = JSON.parse(res.data); } catch { missing.push(key); continue; }
          if (!record || record.key !== key) { missing.push(key); continue; }
          records.push(record);
        }
        return { records, missing };
      },

      async put({ records }) {
        const cfg = config();
        if (!Array.isArray(records) || !records.length) return {};
        const ignored = [];
        for (const record of records) {
          if (!record || typeof record.key !== "string" || !record.key) continue;
          const res = await call(cfg, { method: "PUT", path: recordPath(record.key), body: record });
          if (res.status >= 300) ignored.push({ key: record.key, reason: "HTTP " + res.status });
        }
        return ignored.length ? { ignored } : {};
      },
    },
  };
}
