import assert from "node:assert/strict";
import { createMetadataCache } from "../src/plugins/metadataCacheCore.ts";
import type { InstalledPlugin } from "../src/plugins/client.ts";

const plugin: InstalledPlugin = {
  meta: { id: "p1", name: "P1", version: "1.0.0", protocol: 1 },
  enabled: true,
  status: "ready",
  methods: ["media.getDetail"],
  endpoint: { id: "e1", url: "https://example.test" },
  revision: "r1",
};

type Deferred<T> = { promise: Promise<T>; resolve: (v: T) => void; reject: (e: unknown) => void };
function deferred<T>(): Deferred<T> {
  let resolve!: (v: T) => void, reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

// 1. storeMetadata must not cancel an in-flight readMetadata refresh for the same key.
{
  const cancelled: string[] = [];
  const pending = new Map<string, Deferred<unknown>>();
  const cache = createMetadataCache(async <T,>(action: string, params: Record<string, unknown> = {}) => {
    if (action === "cancel") { cancelled.push(String(params.requestId)); return undefined as T; }
    const d = deferred<T>();
    pending.set(String(params.requestId), d as Deferred<unknown>);
    return d.promise;
  }, { limit: 2 });

  const inflight = cache.readMetadata<{ title: string }>(plugin, "media.getDetail", { id: "m1" }, true);
  assert.equal(pending.size, 1);
  cache.storeMetadata(plugin, "media.getDetail", { id: "m1" }, { title: "cached" });
  assert.deepEqual(cancelled, []);

  const [reqId, d] = [...pending.entries()][0];
  d.resolve({ title: "fresh" });
  assert.deepEqual(await inflight, { title: "fresh" });
  assert.deepEqual(cancelled, []);
  void reqId;
}

// 2. readMetadata(refresh=true) cancels superseded in-flight request and refreshes LRU order.
{
  const cancelled: string[] = [];
  const pending = new Map<string, Deferred<unknown>>();
  const cache = createMetadataCache(async <T,>(action: string, params: Record<string, unknown> = {}) => {
    if (action === "cancel") { cancelled.push(String(params.requestId)); return undefined as T; }
    const d = deferred<T>();
    pending.set(String(params.requestId), d as Deferred<unknown>);
    return d.promise;
  }, { limit: 2 });

  cache.storeMetadata(plugin, "media.getDetail", { id: "m1" }, { title: "old-1" });
  cache.storeMetadata(plugin, "media.getDetail", { id: "m2" }, { title: "old-2" });

  // Refresh m1 -> m1 must move to MRU so inserting m3 evicts m2, not m1.
  const firstRefresh = cache.readMetadata<{ title: string }>(plugin, "media.getDetail", { id: "m1" }, true);
  const firstReqId = [...pending.keys()][0];
  // Second refresh on m1 cancels the first in-flight request.
  const secondRefresh = cache.readMetadata<{ title: string }>(plugin, "media.getDetail", { id: "m1" }, true);
  assert.deepEqual(cancelled, [firstReqId]);

  cache.storeMetadata(plugin, "media.getDetail", { id: "m3" }, { title: "new-3" });
  assert.equal(cache.peekMetadata(plugin, "media.getDetail", { id: "m2" }), undefined);

  const secondReqId = [...pending.keys()][1];
  pending.get(firstReqId)!.resolve({ title: "stale" });
  pending.get(secondReqId)!.resolve({ title: "fresh-1" });
  assert.deepEqual(await firstRefresh, { title: "stale" });
  assert.deepEqual(await secondRefresh, { title: "fresh-1" });
  assert.deepEqual(cache.peekMetadata(plugin, "media.getDetail", { id: "m1" }), { title: "fresh-1" });
}

// 3. peekMetadata cancels an expired entry's in-flight request.
{
  let time = 1000;
  const cancelled: string[] = [];
  let capturedReqId = "";
  const cache = createMetadataCache(async <T,>(action: string, params: Record<string, unknown> = {}) => {
    if (action === "cancel") { cancelled.push(String(params.requestId)); return undefined as T; }
    capturedReqId = String(params.requestId);
    return new Promise<T>(() => {});
  }, { limit: 2, ttl: 100, now: () => time });

  void cache.readMetadata(plugin, "media.getDetail", { id: "m1" });
  time += 200;
  assert.equal(cache.peekMetadata(plugin, "media.getDetail", { id: "m1" }), undefined);
  assert.deepEqual(cancelled, [capturedReqId]);
}
