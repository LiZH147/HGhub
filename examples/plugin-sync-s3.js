export const meta = {
  id: "sync-s3",
  name: "S3 / 对象存储同步",
  version: "1.0.0",
  protocol: 1,
  kind: "sync",
  description: "把同步记录存到 S3 兼容的对象存储（AWS S3、MinIO、R2、七牛等）",
  settings: [
    { key: "endpoint", type: "text", label: "服务地址", placeholder: "https://s3.us-east-1.amazonaws.com" },
    { key: "region", type: "text", label: "区域", default: "us-east-1" },
    { key: "bucket", type: "text", label: "存储桶" },
    { key: "prefix", type: "text", label: "前缀", default: "hghub-sync" },
    { key: "accessKey", type: "text", label: "Access Key" },
    { key: "secretKey", type: "password", label: "Secret Key" },
    { key: "pathStyle", type: "switch", label: "路径风格（MinIO 等自建服务）", default: false },
  ],
};

const EMPTY_SHA256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

export default function (hg) {
  const hex = bytes => Array.from(bytes, b => b.toString(16).padStart(2, "0")).join("");
  // SigV4 要求查询串按键名字典序排列并按 RFC3986 编码，否则签名与 URL 不一致。
  const rfc3986 = value => encodeURIComponent(value).replace(/[!'()*]/g, c => "%" + c.charCodeAt(0).toString(16).toUpperCase());
  const canonicalQuery = raw => raw.split("&").filter(Boolean)
    .map(pair => pair.split("="))
    .map(([k, v]) => [rfc3986(k), rfc3986(v || "")])
    .sort((a, b) => (a[0] === b[0] ? (a[1] < b[1] ? -1 : 1) : a[0] < b[0] ? -1 : 1))
    .map(([k, v]) => k + "=" + v)
    .join("&");
  const sha256 = data => hex(hg.crypto.digest("sha256", data));
  const hmac = (key, data) => hg.crypto.hmac("sha256", key, data);

  const config = () => {
    const read = key => hg.settings.get(key);
    const endpoint = read("endpoint"), bucket = read("bucket");
    const accessKey = read("accessKey"), secretKey = read("secretKey");
    if (typeof endpoint !== "string" || !/^https?:\/\/[^\s]+$/i.test(endpoint.trim())) {
      throw new hg.PluginError("INVALID_ARGUMENT", "请先在插件设置里填写服务地址");
    }
    if (typeof bucket !== "string" || !bucket.trim()) throw new hg.PluginError("INVALID_ARGUMENT", "请填写存储桶");
    if (typeof accessKey !== "string" || !accessKey || typeof secretKey !== "string" || !secretKey) {
      throw new hg.PluginError("INVALID_ARGUMENT", "请填写 Access Key 与 Secret Key");
    }
    return {
      endpoint: endpoint.trim().replace(/\/+$/, ""),
      region: (read("region") || "us-east-1").trim(),
      bucket: bucket.trim(),
      prefix: (read("prefix") || "hghub-sync").replace(/^\/+|\/+$/g, ""),
      accessKey, secretKey,
      pathStyle: read("pathStyle") === true,
    };
  };

  // Minimal AWS SigV4 for GET/PUT/DELETE on a single object or bucket listing.
  const request = async (cfg, { method, key, query = "", payload = "", contentType }) => {
    const host = new URL(cfg.endpoint).host;
    const basePath = cfg.pathStyle ? "/" + cfg.bucket : "";
    const objectPath = key ? "/" + key.split("/").map(encodeURIComponent).join("/") : "";
    const path = (basePath + objectPath) || "/";
    const signedQuery = query ? canonicalQuery(query) : "";
    const url = cfg.endpoint + path + (signedQuery ? "?" + signedQuery : "");
    const at = new Date();
    const amzDate = at.toISOString().replace(/[:-]|\.\d{3}/g, "");
    const dateStamp = amzDate.slice(0, 8);
    const payloadHash = payload ? sha256(payload) : EMPTY_SHA256;
    const canonicalHeaders = "host:" + host + "\n" + "x-amz-content-sha256:" + payloadHash + "\n" + "x-amz-date:" + amzDate + "\n";
    const signedHeaders = "host;x-amz-content-sha256;x-amz-date";
    const canonicalRequest = [method, path, signedQuery, canonicalHeaders, signedHeaders, payloadHash].join("\n");
    const scope = dateStamp + "/" + cfg.region + "/s3/aws4_request";
    const stringToSign = ["AWS4-HMAC-SHA256", amzDate, scope, sha256(canonicalRequest)].join("\n");
    const dayKey = hmac("AWS4" + cfg.secretKey, dateStamp);
    const regionKey = hmac(dayKey, cfg.region);
    const serviceKey = hmac(regionKey, "s3");
    const signingKey = hmac(serviceKey, "aws4_request");
    const signature = hex(hmac(signingKey, stringToSign));
    const headers = {
      Host: host,
      "x-amz-content-sha256": payloadHash,
      "x-amz-date": amzDate,
      Authorization: "AWS4-HMAC-SHA256 Credential=" + cfg.accessKey + "/" + scope +
        ", SignedHeaders=" + signedHeaders + ", Signature=" + signature,
    };
    if (contentType) headers["Content-Type"] = contentType;
    const res = await hg.http.fetch({
      url, method, headers,
      body: payload || undefined,
      credentials: "omit", responseType: "text", timeoutMs: 20000, maxBytes: 4 * 1024 * 1024,
    });
    if (res.status === 403) throw new hg.PluginError("AUTH_INVALID", "对象存储拒绝访问：请检查 Access Key / Secret Key 与权限");
    return res;
  };

  const recordKey = (cfg, key) => cfg.prefix + "/v1/records/" + key + ".json";
  const lockKey = cfg => cfg.prefix + "/v1/lock.json";

  const parseList = text => {
    const keys = [], times = [];
    for (const block of String(text).split(/<\/Contents>/)) {
      const key = /<Key>([^<]+)<\/Key>/.exec(block);
      if (!key) continue;
      const when = /<LastModified>([^<]+)<\/LastModified>/.exec(block);
      keys.push(key[1]);
      times.push(when ? Date.parse(when[1]) : 0);
    }
    const truncated = /<IsTruncated>true<\/IsTruncated>/.test(String(text));
    const token = /<NextContinuationToken>([^<]+)<\/NextContinuationToken>/.exec(String(text));
    return { keys, times, next: truncated && token ? token[1] : null };
  };

  return {
    sync: {
      async begin({ deviceId }) {
        const cfg = config();
        const current = await request(cfg, { method: "GET", key: lockKey(cfg) });
        if (current.status === 200) {
          let lock = null;
          try { lock = JSON.parse(current.data); } catch { lock = null; }
          if (lock && typeof lock.at === "number" && Date.now() - lock.at < 10 * 60 * 1000 && lock.deviceId !== deviceId) {
            throw new hg.PluginError("RATE_LIMITED", "另一台设备正在同步，请稍后再试");
          }
        } else if (current.status !== 404) {
          // 403 已在 request 内抛出；其余状态按"无锁"处理
        }
        const body = JSON.stringify({ deviceId, at: Date.now() });
        const res = await request(cfg, { method: "PUT", key: lockKey(cfg), payload: body, contentType: "application/json" });
        if (res.status >= 300) throw new hg.PluginError("UPSTREAM_ERROR", "无法写入同步锁（HTTP " + res.status + "）");
        return {};
      },

      async end() {
        const cfg = config();
        await request(cfg, { method: "DELETE", key: lockKey(cfg) }).catch(() => {});
        return {};
      },

      async list({ cursor }) {
        const cfg = config();
        const items = [];
        let token = cursor || null;
        for (let page = 0; page < 3; page++) {
          const query = "list-type=2&prefix=" + encodeURIComponent(cfg.prefix + "/v1/records/") + (token ? "&continuation-token=" + encodeURIComponent(token) : "");
          const res = await request(cfg, { method: "GET", query });
          if (res.status === 404) return { items, next: null };
          if (res.status !== 200) throw new hg.PluginError("UPSTREAM_ERROR", "列取记录失败（HTTP " + res.status + "）");
          const pageResult = parseList(res.data);
          pageResult.keys.forEach((key, index) => {
            const name = key.split("/").pop();
            if (!name || !name.endsWith(".json")) return;
            items.push({ key: name.slice(0, -5), updatedAt: pageResult.times[index] || 0 });
          });
          if (!pageResult.next) return { items, next: null };
          token = pageResult.next;
        }
        return { items, next: null };
      },

      async get({ keys }) {
        const cfg = config();
        if (!Array.isArray(keys) || !keys.length) return { records: [], missing: [] };
        const records = [], missing = [];
        for (const key of keys) {
          if (typeof key !== "string" || !key) continue;
          const res = await request(cfg, { method: "GET", key: recordKey(cfg, key) });
          if (res.status === 404) { missing.push(key); continue; }
          if (res.status !== 200) throw new hg.PluginError("UPSTREAM_ERROR", "读取记录失败（HTTP " + res.status + "）");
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
          const res = await request(cfg, {
            method: "PUT", key: recordKey(cfg, record.key),
            payload: JSON.stringify(record), contentType: "application/json",
          });
          if (res.status >= 300) ignored.push({ key: record.key, reason: "HTTP " + res.status });
        }
        return ignored.length ? { ignored } : {};
      },
    },
  };
}
