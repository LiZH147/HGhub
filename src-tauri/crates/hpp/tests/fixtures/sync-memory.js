// Element of the sync host tests: the plugin storage doubles as the remote store.
export const meta = {
  id: "fixture.sync",
  name: "内存同步",
  version: "1.0.0",
  protocol: 1,
  kind: "sync",
  description: "把插件存储当远端的内存同步，仅用于宿主同步测试",
  settings: [
    { key: "quality", type: "select", label: "画质", options: [{ value: "hd" }, { value: "sd" }] },
  ],
};

const PREFIX = "remote:";
const LOCK = PREFIX + "__lock__";

export default (hg) => {
  // Call counters and an order log let the tests see exactly what the host asked for.
  const bump = async (name) => {
    const current = await hg.storage.get("calls:" + name);
    await hg.storage.set("calls:" + name, typeof current === "number" ? current + 1 : 1);
  };
  const trace = async (entry) => {
    const current = await hg.storage.get("calls:log");
    await hg.storage.set("calls:log", (current ? current + "," : "") + entry);
  };
  return {
  sync: {
    async list() {
      const items = [];
      for (const key of await hg.storage.keys(PREFIX)) {
        const name = key.slice(PREFIX.length);
        if (name.startsWith("__")) continue;
        const record = await hg.storage.get(key);
        if (record && typeof record.updatedAt === "number") {
          items.push({ key: name, updatedAt: record.updatedAt });
        }
      }
      return { items };
    },
    async get({ keys }) {
      await bump("get");
      if (keys.includes("__calls__")) {
        const counts = [];
        for (const name of ["get", "put", "begin", "end"]) {
          counts.push(name + "=" + ((await hg.storage.get("calls:" + name)) || 0));
        }
        return { records: [], missing: [counts.join(",") + ",log=" + ((await hg.storage.get("calls:log")) || "")] };
      }
      if (keys.includes("__failput__")) {
        await hg.storage.set("calls:failput", true);
        return { records: [], missing: [] };
      }
      if (keys.includes("__failcheck__")) {
        await hg.storage.set("calls:failcheck", true);
        return { records: [], missing: [] };
      }
      const records = [];
      const missing = [];
      for (const key of keys) {
        const record = await hg.storage.get(PREFIX + key);
        if (record === undefined) {
          missing.push(key);
        } else {
          records.push(record);
        }
      }
      return { records, missing };
    },
    async put({ records }) {
      await bump("put");
      for (const record of records) {
        // Deterministic failure injection for the rotation rollback test.
        if (record.key === "meta.encryption" && (await hg.storage.get("calls:failcheck"))) {
          throw new hg.PluginError("UPSTREAM_ERROR", "虚构写入失败");
        }
        if (record.key !== "meta.encryption" && (await hg.storage.get("calls:failput"))) {
          throw new hg.PluginError("UPSTREAM_ERROR", "虚构写入失败");
        }
        await hg.storage.set(PREFIX + record.key, {
          key: record.key,
          updatedAt: record.updatedAt,
          deviceId: record.deviceId,
          ...(record.deleted ? { deleted: true } : {}),
          value: record.value,
        });
      }
      return {};
    },
    async begin() {
      await bump("begin");
      await trace("begin");
      if (await hg.storage.get(LOCK)) {
        throw new hg.PluginError("RATE_LIMITED", "另一台设备正在同步");
      }
      return {};
    },
    async end() {
      await bump("end");
      await trace("end");
      return {};
    },
  },
  };
};
