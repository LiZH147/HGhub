// Element of the sync host tests: the plugin storage doubles as the remote store.
export const meta = {
  id: "fixture.sync",
  name: "内存同步",
  version: "1.0.0",
  protocol: 1,
  kind: "sync",
  description: "把插件存储当远端的内存同步，仅用于宿主同步测试",
};

const PREFIX = "remote:";

export default (hg) => ({
  sync: {
    async list() {
      const items = [];
      const keys = await hg.storage.keys(PREFIX);
      for (const key of keys) {
        const record = await hg.storage.get(key);
        if (record && typeof record.updatedAt === "number") {
          items.push({ key: key.slice(PREFIX.length), updatedAt: record.updatedAt });
        }
      }
      return { items };
    },
    async get({ keys }) {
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
      for (const record of records) {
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
  },
});
