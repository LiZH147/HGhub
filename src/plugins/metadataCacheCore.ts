import type { InstalledPlugin } from './client';

export type MetadataCommand = <T>(
  action: string,
  params?: Record<string, unknown>,
  options?: { notifyAuth?: boolean },
) => Promise<T>;

const TTL = 5 * 60_000;
const methods = new Set([
  'media.getDetail',
  'media.listEpisodes',
  'catalog.getCategories',
  'catalog.getFilters',
  'catalog.list',
  'home.getSections',
  'home.listSection',
]);

type Entry = { expires: number; value?: unknown; pending?: Promise<unknown>; requestId?: string };

export function createMetadataCache(command: MetadataCommand, { limit = 128, ttl = TTL, now = Date.now } = {}) {
  const entries = new Map<string, Entry>();
  const key = (plugin: InstalledPlugin, method: string, args: Record<string, unknown>) =>
    JSON.stringify([plugin.meta.id, plugin.revision, plugin.endpoint?.url, method, args]);
  const cancel = (requestId?: string) => {
    if (requestId) void command('cancel', { requestId }).catch(() => {});
  };
  const trim = () => {
    while (entries.size > limit) {
      const id = entries.keys().next().value!, entry = entries.get(id)!;
      cancel(entry.requestId);
      entries.delete(id);
    }
  };
  const replace = (id: string, entry: Entry, cancelPrevious: boolean) => {
    const previous = entries.get(id);
    if (cancelPrevious) cancel(previous?.requestId);
    entries.delete(id);
    entries.set(id, entry);
    trim();
  };
  const peekMetadata = <T,>(plugin: InstalledPlugin, method: string, args: Record<string, unknown>): T | undefined => {
    const id = key(plugin, method, args), entry = entries.get(id);
    if (!entry || entry.expires <= now()) {
      cancel(entry?.requestId);
      entries.delete(id);
      return undefined;
    }
    entries.delete(id);
    entries.set(id, entry);
    return entry.value as T | undefined;
  };
  return {
    clearMetadataCache() {
      for (const entry of entries.values()) cancel(entry.requestId);
      entries.clear();
    },
    peekMetadata,
    storeMetadata(plugin: InstalledPlugin, method: string, args: Record<string, unknown>, value: unknown) {
      replace(key(plugin, method, args), { value, expires: now() + ttl }, false);
    },
    async readMetadata<T>(plugin: InstalledPlugin, method: string, args: Record<string, unknown>, refresh = false, notifyAuth = true): Promise<T> {
      if (!methods.has(method)) throw new Error('This method cannot be cached: ' + method);
      const id = key(plugin, method, args);
      if (!refresh) {
        const value = peekMetadata<T>(plugin, method, args);
        if (value !== undefined) return value;
        const pending = entries.get(id)?.pending;
        if (pending) return pending as Promise<T>;
      }
      const entry: Entry = { expires: now() + ttl, requestId: crypto.randomUUID() };
      // A shared read survives route changes; its result may only update a live consumer.
      entry.pending = command<T>('call', { id: plugin.meta.id, method, args, requestId: entry.requestId }, { notifyAuth }).then(value => {
        if (entries.get(id) === entry) { entry.value = value; entry.expires = now() + ttl; delete entry.pending; delete entry.requestId; }
        return value;
      }, error => { if (entries.get(id) === entry) entries.delete(id); throw error; });
      replace(id, entry, true);
      return entry.pending as Promise<T>;
    },
  };
}
