import type { ImageRef } from "./protocol";

export interface AssetTransport {
  prepare: (pluginId: string, assets: ImageRef[]) => Promise<{ sessionId: string; urls: string[] }>;
  release: (sessionId: string) => void;
}

interface SharedBatch {
  sessionId: string;
  keys: string[];
  holders: Set<symbol>;
}

interface Subscriber {
  pluginId: string;
  assets: ImageRef[];
  keys: string[];
  token: symbol;
  active: boolean;
  batches: Set<SharedBatch>;
  onChange: (urls: string[]) => void;
}

const MAX_BATCH = 200;

/**
 * Coalesces small image requests from many mounted items (history cards, avatars, etc.)
 * into shared assets.prepare sessions with reference counting, instead of one host
 * session per card. Returned urls keep input positions ("" until resolved).
 */
export class AssetPool {
  private transport: AssetTransport;
  private known = new Map<string, { batch: SharedBatch; url: string }>();
  private pending: Subscriber[] = [];
  private scheduled = false;

  constructor(transport: AssetTransport) { this.transport = transport; }

  subscribe(pluginId: string, assets: ImageRef[], onChange: (urls: string[]) => void): () => void {
    const sub: Subscriber = {
      pluginId, assets, keys: assets.map(asset => JSON.stringify([pluginId, asset])),
      token: Symbol("assets"), active: true, batches: new Set(), onChange,
    };
    this.pending.push(sub);
    if (!this.scheduled) {
      this.scheduled = true;
      queueMicrotask(() => { this.scheduled = false; void this.flush(); });
    }
    return () => {
      if (!sub.active) return;
      sub.active = false;
      for (const batch of sub.batches) {
        batch.holders.delete(sub.token);
        if (!batch.holders.size) this.releaseBatch(batch);
      }
      sub.batches.clear();
    };
  }

  private releaseBatch(batch: SharedBatch) {
    for (const key of batch.keys) {
      const entry = this.known.get(key);
      if (entry && entry.batch === batch) this.known.delete(key);
    }
    this.transport.release(batch.sessionId);
  }

  private async flush() {
    const live = this.pending.filter(s => s.active);
    this.pending = [];
    const groups = new Map<string, Subscriber[]>();
    for (const sub of live) {
      const list = groups.get(sub.pluginId) ?? [];
      list.push(sub);
      groups.set(sub.pluginId, list);
    }
    await Promise.all([...groups.values()].map(group => this.flushGroup(group)));
  }

  private async flushGroup(group: Subscriber[]) {
    if (!group.length) return;
    const pluginId = group[0].pluginId;
    for (const sub of group) {
      for (const key of sub.keys) {
        const entry = this.known.get(key);
        if (entry && !sub.batches.has(entry.batch)) {
          sub.batches.add(entry.batch);
          entry.batch.holders.add(sub.token);
        }
      }
    }
    const missing = new Map<string, ImageRef>();
    for (const sub of group) {
      for (let i = 0; i < sub.keys.length; i++) {
        if (!this.known.has(sub.keys[i]) && !missing.has(sub.keys[i])) missing.set(sub.keys[i], sub.assets[i]);
      }
    }
    const entries = [...missing.entries()];
    const chunks: [string, ImageRef][][] = [];
    for (let i = 0; i < entries.length; i += MAX_BATCH) chunks.push(entries.slice(i, i + MAX_BATCH));
    await Promise.all(chunks.map(async chunk => {
      const keys = chunk.map(([key]) => key);
      let result: { sessionId: string; urls: string[] };
      try { result = await this.transport.prepare(pluginId, chunk.map(([, asset]) => asset)); }
      catch { return; }
      const wanted = new Set(keys);
      const refs: Subscriber[] = [];
      for (const sub of group) {
        if (sub.active && sub.keys.some(key => wanted.has(key))) refs.push(sub);
      }
      if (!refs.length) { this.transport.release(result.sessionId); return; }
      const batch: SharedBatch = { sessionId: result.sessionId, keys, holders: new Set(refs.map(r => r.token)) };
      keys.forEach((key, index) => { this.known.set(key, { batch, url: result.urls[index] ?? "" }); });
      for (const sub of refs) sub.batches.add(batch);
    }));
    for (const sub of group) {
      if (sub.active) sub.onChange(sub.keys.map(key => this.known.get(key)?.url ?? ""));
    }
  }
}