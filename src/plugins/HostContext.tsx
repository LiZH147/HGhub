import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { onPluginAuthFailure, onPluginAuthSuccess, pluginCommand, pluginError, type InstalledPlugin } from "./client";
import type { MediaItem } from "./protocol";
import type { EpisodeProgress, WatchCatalogue } from "./watchStatus";
import { clearMetadataCache } from './metadataCache';
import { emptyUpdateState, pendingUpdates, tickPluginUpdates, type UpdateState } from "./updateClient";
import { noteLibraryWrite, startSyncScheduler, stopSyncScheduler } from "./syncClient";

import { readSourceTags, writeSourceTags, type SourceTag } from "./sourceTags";

export interface LocalProgress { pluginId: string; mediaId: string; playlistId?: string; episodeId: string; positionSec: number; durationSec?: number; at: number }
export interface LibraryEntry { pluginId: string; mediaId: string; item: MediaItem; favorite: boolean; tracking: boolean; updatedAt: number; lastProgress?: LocalProgress; latestLabel?: string; episodeProgress?: EpisodeProgress[] }
interface WatchMetadata { count: number; catalogue?: WatchCatalogue }
export interface Preferences { homeMode: "all" | "single" | "multiple"; homeIds: string[]; order: string[]; hiddenHomeIds: string[]; hiddenSections: string[]; sectionOrder: Record<string, string[]>; searchMode: "all" | "single" | "multiple"; searchIds: string[]; mature: boolean; playbackFallback: boolean; autoNext: boolean; homeAutoPlay: boolean }
const defaults: Preferences = { homeMode: "all", homeIds: [], order: [], hiddenHomeIds: [], hiddenSections: [], sectionOrder: {}, searchMode: "all", searchIds: [], mature: false, playbackFallback: true, autoNext: true, homeAutoPlay: true };
// 看过的元数据缓存（hpp.watchMetadata.v1）只为本机记进度服务，超长历史与已卸载插件要清掉。
const WATCH_METADATA_LIMIT = 2000;
function readPreferences(): Preferences {
  try {
    const raw = JSON.parse(localStorage.getItem("hpp.preferences") || "{}"), p = { ...defaults };
    for (const key of ["homeMode", "searchMode"] as const) if (["all", "single", "multiple"].includes(raw[key])) p[key] = raw[key];
    for (const key of ["homeIds", "searchIds", "order", "hiddenHomeIds", "hiddenSections"] as const) if (Array.isArray(raw[key])) p[key] = [...new Set<string>(raw[key].filter((v: unknown) => typeof v === "string"))];
    if (raw.sectionOrder && typeof raw.sectionOrder === "object" && !Array.isArray(raw.sectionOrder)) p.sectionOrder = Object.fromEntries(Object.entries(raw.sectionOrder).filter(([,v]) => Array.isArray(v)).map(([id,v]) => [id, [...new Set((v as unknown[]).filter((id): id is string => typeof id === "string"))]]));
    p.mature = raw.mature === true; p.playbackFallback = raw.playbackFallback !== false; p.autoNext = raw.autoNext !== false; p.homeAutoPlay = raw.homeAutoPlay !== false; return p;
  } catch { return defaults; }
}
// Cold start paints from the last known plugin list while `list` re-validates in the background.
function readCachedPlugins(): InstalledPlugin[] {
  try {
    const raw = JSON.parse(localStorage.getItem("hpp.plugins") || "[]");
    return Array.isArray(raw) ? raw.filter(p => p && typeof p === "object" && p.meta?.id) : [];
  } catch { return []; }
}
const Ctx = createContext<{
  watchMetadata: Record<string, WatchMetadata>;
  observeWatchMetadata: (items: { pluginId: string; item: MediaItem; catalogue?: WatchCatalogue }[]) => void;
  sourceTags: SourceTag[]; saveSourceTags: (tags: SourceTag[]) => void;
  plugins: InstalledPlugin[]; sources: InstalledPlugin[]; library: LibraryEntry[]; error: string; ready: boolean; reloading: boolean;
  reload: () => Promise<void>; refreshLibrary: () => Promise<void>; prefs: Preferences; setPrefs: (p: Partial<Preferences>) => void;
  put: (pluginId: string, item: MediaItem, changes?: { favorite?: boolean; tracking?: boolean; latestLabel?: string }) => Promise<void>;
  authPrompt: { id: string; message: string } | null; clearAuth: () => void;
  updates: UpdateState; refreshUpdates: () => Promise<void>;
}>(null!);
export const useHost = () => useContext(Ctx);
export const libraryKey = (pluginId: string, mediaId: string) => JSON.stringify([pluginId, mediaId]);
export function HostProvider({ children }: { children: React.ReactNode }) {
  const [cached] = useState(readCachedPlugins);
  const [plugins, setPlugins] = useState<InstalledPlugin[]>(cached), [library, setLibrary] = useState<LibraryEntry[]>([]), [error, setError] = useState("");
  // Cache may paint the list early, but home must wait for a real list() round-trip.
  const [ready, setReady] = useState(false), [reloading, setReloading] = useState(false);
  const [authPrompt, setAuthPrompt] = useState<{ id: string; message: string } | null>(null);
  const [updates, setUpdates] = useState(emptyUpdateState), startup = useRef<Promise<UpdateState> | null>(null), updateBusy = useRef(false);
  const refreshUpdates = useCallback(async () => { setUpdates(await pluginCommand<UpdateState>("updates.state")); }, []);
  useEffect(() => {
    let live = true;
    // Defer startup update checks so first-screen render and media startup stay uncontested.
    const runStartup = () => {
      if (!startup.current) startup.current = pluginCommand<UpdateState>("updates.startup", { requestId: crypto.randomUUID() });
      void startup.current.then(state => { if (live) setUpdates(state); }).catch(e => { if (live) setError(pluginError(e)); });
    };
    const timer = startup.current ? undefined : window.setTimeout(runStartup, 6000);
    if (startup.current) runStartup();
    const changed = () => { void refreshUpdates().catch(e => setError(pluginError(e))); };
    window.addEventListener("hpp.updates.changed", changed);
    return () => { live = false; if (timer !== undefined) clearTimeout(timer); window.removeEventListener("hpp.updates.changed", changed); };
  }, [refreshUpdates]);
  useEffect(() => {
    if (!updates.policy.autoInstall || !pendingUpdates(updates).length) return;
    let live = true;
    const tick = async () => {
      if (updateBusy.current) return; updateBusy.current = true;
      try { const state = await tickPluginUpdates(); if (live) setUpdates(state); }
      catch (e) { if (live) setError(pluginError(e)); } finally { updateBusy.current = false; }
    };
    const timer = window.setInterval(() => void tick(), 5000);
    const idle = () => { void tick(); };
    window.addEventListener("hpp.playback.idle", idle);
    return () => { live = false; clearInterval(timer); window.removeEventListener("hpp.playback.idle", idle); };
  }, [updates.policy.autoInstall, updates.items.map(i => `${i.id}:${i.status}:${i.version}`).join("|")]);
  const [sourceTags, setSourceTags] = useState(readSourceTags);
  const saveSourceTags = useCallback((tags: SourceTag[]) => {
    writeSourceTags(tags);
    setSourceTags(tags);
  }, []);
  const [prefs, setPreferences] = useState<Preferences>(readPreferences);
  const setPrefs = useCallback((p: Partial<Preferences>) => setPreferences(old => ({ ...old, ...p })), []);
  useEffect(() => { try { localStorage.setItem("hpp.preferences", JSON.stringify(prefs)); } catch { setError("无法保存显示偏好"); } }, [prefs]);
  const libraryRevision = useRef(0);
  const refreshLibrary = useCallback(async () => {
    const revision = ++libraryRevision.current;
    const updated = await pluginCommand<LibraryEntry[]>("library.list");
    if (revision === libraryRevision.current) setLibrary(updated);
  }, []);
  const [watchMetadata, setWatchMetadata] = useState<Record<string, WatchMetadata>>(() => {
    try { return JSON.parse(localStorage.getItem("hpp.watchMetadata.v1") || "{}") || {}; }
    catch { return {}; }
  });
  const observeWatchMetadata = useCallback((items: { pluginId: string; item: MediaItem; catalogue?: WatchCatalogue }[]) => {
    setWatchMetadata(old => {
      let next = old;
      for (const { pluginId, item, catalogue } of items) {
        const key = libraryKey(pluginId, item.id);
        const previous = next[key];
        const count = Math.max(previous?.count || 0, item.episodeCount || 0,
          catalogue?.numbered.length ?? 0, ...(catalogue?.routes.map(route => route.keys.length) ?? []));
        const current = { count, catalogue: catalogue ?? previous?.catalogue };
        if ((!count && !catalogue) || JSON.stringify(current) === JSON.stringify(previous)) continue;
        if (next === old) next = { ...old };
        next[key] = current;
      }
      return next;
    });
  }, []);
  useEffect(() => {
    try { localStorage.setItem("hpp.watchMetadata.v1", JSON.stringify(watchMetadata)); } catch { /* metadata cache is best-effort */ }
  }, [watchMetadata]);
  const installedPluginIds = useMemo(() => plugins.map(p => p.meta.id).join("|"), [plugins]);
  useEffect(() => {
    if (!installedPluginIds) return;
    const ids = new Set(installedPluginIds.split("|"));
    setWatchMetadata(old => {
      const entries = Object.entries(old);
      const kept = entries.filter(([key]) => { try { return ids.has(JSON.parse(key)[0]); } catch { return false; } });
      const bounded = kept.slice(Math.max(0, kept.length - WATCH_METADATA_LIMIT));
      return bounded.length === entries.length ? old : Object.fromEntries(bounded);
    });
  }, [installedPluginIds]);
  const reload = useCallback(async () => {
    let timer: number | undefined;
    setReloading(true);
    try {
      // A hung list() must not leave home on「正在加载…」forever; surface a retryable error instead.
      const list = await Promise.race([
        pluginCommand<InstalledPlugin[]>("list"),
        new Promise<never>((_, reject) => { timer = window.setTimeout(() => reject(new Error("读取片源列表超时，请重试。")), 20000); }),
      ]);
      setPlugins(list);
      try { localStorage.setItem("hpp.plugins", JSON.stringify(list)); } catch { /* cache is best-effort */ }
      setError("");
    }
    catch (e) {
      setError(pluginError(e));
      // A failed list() must not leave a stale cache painting as healthy sources.
      try { localStorage.removeItem("hpp.plugins"); } catch { /* ignore */ }
      setPlugins([]);
    }
    finally { window.clearTimeout(timer); setReloading(false); setReady(true); }
  }, []);
  useEffect(() => {
    void reload(); void refreshLibrary().catch(e => setError(pluginError(e)));
    const changed = () => { clearMetadataCache(); void reload(); void refreshLibrary().catch(e => setError(pluginError(e))); };
    // A sync rewrites the local library behind the interface, so every page must re-read it.
    // Sync scheduling lives for the app lifetime; the scheduler owns its own timers.
    startSyncScheduler();
    window.addEventListener("hpp.changed", changed);
    window.addEventListener("hpp.sync.changed", changed);
    return () => { window.removeEventListener("hpp.changed", changed); window.removeEventListener("hpp.sync.changed", changed); };
  }, [reload, refreshLibrary]);
  useEffect(() => onPluginAuthFailure(f => { clearMetadataCache(); if (!f.silent) setAuthPrompt(f); }), []);
  useEffect(() => onPluginAuthSuccess(id => { clearMetadataCache(); setAuthPrompt(old => old?.id === id ? null : old); }), []);
  const sources = useMemo(() => plugins.filter(p => p.enabled && p.meta.kind !== "resolver" && ["ready", "unloaded"].includes(p.status) && (prefs.mature || !p.meta.mature)).sort((a,b) => {
    const index = (id: string) => { const n=prefs.order.indexOf(id);return n<0?10000:n; }; return index(a.meta.id)-index(b.meta.id);
  }), [plugins, prefs]);
  const put = useCallback(async (pluginId: string, item: MediaItem, changes = {}) => { await pluginCommand("library.put", { pluginId, item, ...changes }); noteLibraryWrite(); await refreshLibrary(); }, [refreshLibrary]);
  return <Ctx.Provider value={{ watchMetadata, observeWatchMetadata, sourceTags, saveSourceTags, plugins, sources, library, error, ready, reloading, reload, refreshLibrary, prefs, setPrefs, put, authPrompt, clearAuth: () => setAuthPrompt(null), updates, refreshUpdates }}>{children}</Ctx.Provider>;
}
