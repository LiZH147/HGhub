import { pluginCommand, pluginError } from "./client";
import type { SyncRunResult, SyncScope, SyncState, SyncTransport, SyncTransportKind } from "./protocol";
import { applyAppPrefs, collectAppPrefs } from "./syncScope";

/** Trigger timings fixed by docs/sync-contract.md §9. Timers only exist while the application runs. */
const STARTUP_DELAY = 5_000, LIBRARY_DEBOUNCE = 20_000, PLAYBACK_DELAY = 30_000, FAILURE_COOLDOWN = 60_000;

type SyncMode = "full" | "pull";
export interface SyncConfigureChanges { enabled?: boolean; pluginId?: string | null; deviceLabel?: string; scope?: SyncScope; autoIntervalMin?: number }
/** Draft for one save or test call; omitted fields keep their stored value, an empty password keeps the saved one. */
export interface SyncTransportDraft { kind?: SyncTransportKind; endpoint?: string; root?: string; user?: string; password?: string; clearPassword?: boolean }
export interface SyncTransportTest { ok: boolean; status: number | null; message: string }
export interface SyncSnapshot { state: SyncState | null; running: boolean }
export interface SyncStatusLine { text: string; tone: "idle" | "busy" | "error" }

let state: SyncState | null = null, running = false, failureAt = 0, started = false;
let startupTimer: number | undefined, libraryTimer: number | undefined, playbackTimer: number | undefined, intervalTimer: number | undefined;
const listeners = new Set<() => void>();

let focusRequested = false;
/** The library page asks the settings page to scroll to the sync group. */
export function requestSyncFocus() { focusRequested = true; }
export function consumeSyncFocus() { const requested = focusRequested; focusRequested = false; return requested; }

function publish() { for (const listener of listeners) listener(); window.dispatchEvent(new Event("hpp.sync.changed")); }
export function subscribeSync(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener); }; }
export function syncSnapshot(): SyncSnapshot { return { state, running }; }
export function formatSyncTime(at: number) {
  const date = new Date(at), now = new Date(), time = `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
  return date.toDateString() === now.toDateString() ? `今天 ${time}` : `${date.getMonth() + 1}月${date.getDate()}日 ${time}`;
}
/** 用户能看懂的一句话。同步失败只影响同步本身，本机片库与偏好不动。 */
const FAILURE_TEXT: Record<string, string> = {
  RATE_LIMITED: "另一台设备正在同步，稍后再试",
  AUTH_REQUIRED: "请先设置同步口令",
  NETWORK: "网络不可用，稍后会自动重试",
  TIMEOUT: "网络超时，稍后会自动重试",
  STORAGE_FULL: "本机存储空间不足",
};
export function syncFailureText(code: string, message?: string): string {
  // 口令类错误的宿主原文（"当前同步口令不正确" / "同步口令不正确"）比通用文案有用。
  if (code === "AUTH_INVALID") return message || "同步口令或插件凭据不正确";
  return FAILURE_TEXT[code] || message || "同步失败";
}
export function syncErrorMessage(error: unknown): string {
  const failure = error as { code?: string; message?: string } | null;
  return failure?.code ? `${syncFailureText(failure.code, failure.message)}（${failure.code}）` : pluginError(error);
}
export function syncStatusLine(snapshot: SyncSnapshot): SyncStatusLine {
  if (snapshot.running) return { text: "正在同步…", tone: "busy" };
  const result = snapshot.state?.lastResult;
  if (result && !result.ok) return { text: result.error ? `${syncFailureText(result.error.code, result.error.message)}（${result.error.code}）` : "同步失败", tone: "error" };
  if (snapshot.state?.lastSyncAt) {
    const remaining = syncRemaining(snapshot.state);
    const text = `已同步 · ${formatSyncTime(snapshot.state.lastSyncAt)}`;
    return { text: remaining > 0 ? `${text} · 还有 ${remaining} 条，继续同步` : text, tone: "idle" };
  }
  return { text: snapshot.state?.enabled ? "尚未同步" : "未启用", tone: "idle" };
}

function applyState(next: SyncState) { state = next; scheduleInterval(); publish(); return next; }
export function loadSyncState() { return pluginCommand<SyncState>("sync.state").then(applyState); }
export function configureSync(changes: SyncConfigureChanges) { return pluginCommand<SyncState>("sync.configure", { ...changes }).then(applyState); }
export function setSyncPassphrase(passphrase: string, current?: string) { return pluginCommand<SyncState>("sync.passphrase.set", current ? { passphrase, current } : { passphrase }).then(applyState); }
/** The host runs a full sync inside this call, so it presents as a running sync and returns the refreshed state. */
export async function resolveConflict(key: string, choice: "local" | "remote") {
  if (running) throw new Error("同步仍在进行");
  running = true; publish();
  try {
    const next = await pluginCommand<SyncState>("sync.conflicts.resolve", { key, choice });
    applyState(next);
    return next;
  } finally { running = false; publish(); }
}
export function loadTransport() { return pluginCommand<SyncTransport>("sync.transport.get"); }
export function saveTransport(draft: SyncTransportDraft) { return pluginCommand<SyncTransport>("sync.transport.set", { ...draft }); }
/** Tests the stored configuration; callers save first so the test always covers what the user sees. */
export function testTransport(draft: SyncTransportDraft) { return pluginCommand<SyncTransportTest>("sync.transport.test", { ...draft }); }
/** Records left over the per-run limit; 0 when the last run finished. */
export function syncRemaining(state: SyncState | null): number {
  const result = state?.lastResult;
  return result?.ok && result.complete === false ? result.remaining ?? 0 : 0;
}

/** One run: sends the whitelisted preferences, writes back only what the host changed, then reloads the state. */
async function perform(action: "sync.run" | "sync.overwrite.remote" | "sync.reset.remote", mode?: SyncMode): Promise<SyncRunResult> {
  if (running) throw new Error("同步仍在进行");
  running = true; publish();
  try {
    const params = action === "sync.run" ? { requestId: crypto.randomUUID(), appPrefs: collectAppPrefs(), mode: mode || "full" } : { requestId: crypto.randomUUID() };
    const result = await pluginCommand<SyncRunResult>(action, params);
    failureAt = result.ok ? 0 : Date.now();
    if (result.applied?.appPrefs && applyAppPrefs(result.applied.appPrefs)) window.dispatchEvent(new Event("hpp.sync.applied"));
    applyState(await pluginCommand<SyncState>("sync.state"));
    return result;
  } finally { running = false; publish(); }
}
export const runSync = (mode: SyncMode = "full") => perform("sync.run", mode);
export const overwriteRemote = () => perform("sync.overwrite.remote");
export const resetRemote = () => perform("sync.reset.remote");

const shouldAutoRun = () => !!state?.enabled && state.passphraseSet && !!state.pluginId;
function scheduleInterval() {
  window.clearInterval(intervalTimer); intervalTimer = undefined;
  if (!state?.autoIntervalMin) return;
  intervalTimer = window.setInterval(() => void automatic(), state.autoIntervalMin * 60_000);
}
/** Background refresh: a failure here only means the settings page shows it when opened. */
function refreshQuietly() { void pluginCommand<SyncState>("sync.state").then(applyState).catch(() => {}); }
async function automatic() {
  if (!started || running || Date.now() - failureAt < FAILURE_COOLDOWN) return;
  if (state && !shouldAutoRun()) return;
  try {
    state = await pluginCommand<SyncState>("sync.state");
    if (!shouldAutoRun() || Date.now() - failureAt < FAILURE_COOLDOWN) { publish(); return; }
    await runSync("full");
  } catch { /* 业务失败已写进 lastResult；自动触发不向界面抛错。 */ }
}
export function noteLibraryWrite() {
  if (!started) return;
  window.clearTimeout(libraryTimer);
  libraryTimer = window.setTimeout(() => void automatic(), LIBRARY_DEBOUNCE);
}
/** Pause and end arrive as hpp.playback.paused; hpp.playback.idle also covers a released player. */
export function notePlaybackPause() {
  if (!started) return;
  window.clearTimeout(playbackTimer);
  playbackTimer = window.setTimeout(() => void automatic(), PLAYBACK_DELAY);
}
export function startSyncScheduler() {
  if (started) return;
  started = true;
  window.addEventListener("hpp.playback.paused", notePlaybackPause);
  window.addEventListener("hpp.playback.idle", notePlaybackPause);
  startupTimer = window.setTimeout(() => void automatic(), STARTUP_DELAY);
  refreshQuietly();
}
export function stopSyncScheduler() {
  started = false;
  window.removeEventListener("hpp.playback.paused", notePlaybackPause);
  window.removeEventListener("hpp.playback.idle", notePlaybackPause);
  window.clearTimeout(startupTimer); window.clearTimeout(libraryTimer); window.clearTimeout(playbackTimer); window.clearInterval(intervalTimer);
  startupTimer = libraryTimer = playbackTimer = intervalTimer = undefined;
}
