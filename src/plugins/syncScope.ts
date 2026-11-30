/** Application preferences that may leave the device. The set is fixed by docs/sync-contract.md §9. */
import type { Json } from "./protocol";

export const SYNC_PREF_KEYS = ["hpp.theme", "hpp.startPage", "hpp.cardColumns", "hpp.startMuted", "hpp.volume", "hpp.preferences"] as const;

/** Reads the whitelisted keys as JSON values; nothing else is ever sent. */
export function collectAppPrefs(): Record<string, Json> {
  const values: Record<string, Json> = {};
  for (const key of SYNC_PREF_KEYS) {
    const raw = localStorage.getItem(key);
    if (raw === null) continue;
    try { values[key] = JSON.parse(raw) as Json; } catch { /* 非 JSON 的键不是可同步的值 */ }
  }
  return values;
}

/** Writes only whitelisted keys back and reports whether anything changed, so the interface reloads once. */
export function applyAppPrefs(appPrefs: Record<string, Json>): boolean {
  let changed = false;
  for (const key of SYNC_PREF_KEYS) {
    if (!Object.prototype.hasOwnProperty.call(appPrefs, key)) continue;
    const next = JSON.stringify(appPrefs[key]);
    if (localStorage.getItem(key) === next) continue;
    localStorage.setItem(key, next);
    changed = true;
  }
  return changed;
}
