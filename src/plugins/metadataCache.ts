import { pluginCommand, type InstalledPlugin } from './client';
import { createMetadataCache } from './metadataCacheCore';

// Only provider metadata is cached. Playback URLs and sessions are always resolved live.
const cache = createMetadataCache(pluginCommand);

export function clearMetadataCache() {
  cache.clearMetadataCache();
}
export function peekMetadata<T>(plugin: InstalledPlugin, method: string, args: Record<string, unknown>): T | undefined {
  return cache.peekMetadata<T>(plugin, method, args);
}
export function storeMetadata(plugin: InstalledPlugin, method: string, args: Record<string, unknown>, value: unknown) {
  cache.storeMetadata(plugin, method, args, value);
}
export function readMetadata<T>(plugin: InstalledPlugin, method: string, args: Record<string, unknown>, refresh = false, notifyAuth = true): Promise<T> {
  return cache.readMetadata<T>(plugin, method, args, refresh, notifyAuth);
}
