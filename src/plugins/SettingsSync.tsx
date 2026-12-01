import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { IChevR, IDownload, ILink, ILockF, IPhone, IRefresh, ITrash } from "../icons";
import { Toggle } from "../components/ui";
import { Notice } from "./BrowsePages";
import { useHost } from "./HostContext";
import type { Json, SyncHistoryEntry, SyncScope, SyncTransport } from "./protocol";
import {
  configureSync, consumeSyncFocus, formatSyncTime, loadSyncState, loadTransport, overwriteRemote, resetRemote,
  resolveConflict, runSync, saveTransport, setSyncPassphrase, subscribeSync, syncErrorMessage, syncFailureText,
  syncRemaining, syncSnapshot,
  syncStatusLine, testTransport, type SyncConfigureChanges, type SyncTransportDraft,
} from "./syncClient";

const SCOPES: { key: keyof SyncScope; title: string; description: string }[] = [
  { key: "libraryEntry", title: "收藏与追更", description: "收藏与追更标记" },
  { key: "progress", title: "播放进度与历史", description: "续播位置与观看历史" },
  { key: "assoc", title: "换源关联", description: "同一作品的不同来源" },
  { key: "prefs", title: "应用偏好", description: "外观、启动页、卡片列数、音量与片库设置" },
  { key: "pluginSettings", title: "插件设置", description: "各插件的非密码项" },
  { key: "installed", title: "插件安装清单", description: "远端有而本机没有的插件列在待补齐" },
];
const INTERVALS: [number, string][] = [[0, "关闭"], [30, "30 分钟"], [60, "60 分钟"], [120, "120 分钟"]];
/** One-line rendering of a persisted setting value; long objects are truncated by CSS and shown in the title. */
const showValue = (value: Json) => value === null ? "空" : typeof value === "boolean" ? (value ? "开" : "关") : typeof value === "string" ? value || "空" : JSON.stringify(value);

export default function SettingsSync({ manageImport }: { manageImport: (location?: string) => void }) {
  const host = useHost(), group = useRef<HTMLDivElement>(null);
  const [snapshot, setSnapshot] = useState(syncSnapshot());
  const [stored, setStored] = useState<SyncTransport | null>(null);
  const [draft, setDraft] = useState({ endpoint: "", root: "", user: "", password: "" });
  const [busy, setBusy] = useState(""), [error, setError] = useState(""), [notice, setNotice] = useState("");
  const [passphrase, setPassphrase] = useState(""), [confirm, setConfirm] = useState(""), [current, setCurrent] = useState(""), [label, setLabel] = useState("");
  const adopt = (next: SyncTransport) => { setStored(next); setDraft({ endpoint: next.endpoint || "", root: next.root || "", user: next.user || "", password: "" }); };
  useEffect(() => {
    const off = subscribeSync(() => setSnapshot(syncSnapshot()));
    void loadSyncState().catch(e => setError(syncErrorMessage(e)));
    void loadTransport().then(adopt).catch(e => setError(syncErrorMessage(e)));
    return off;
  }, []);
  useEffect(() => { if (consumeSyncFocus()) requestAnimationFrame(() => group.current?.scrollIntoView({ block: "start" })); }, []);
  const state = snapshot.state;
  const transport = stored ?? state?.transport ?? null;
  useEffect(() => { setLabel(state?.deviceLabel || ""); }, [state?.deviceLabel]);
  const task = async (name: string, work: () => Promise<unknown>) => {
    setBusy(name); setError(""); setNotice("");
    try { await work(); } catch (e) { setError(syncErrorMessage(e)); } finally { setBusy(""); }
  };
  const configure = (changes: SyncConfigureChanges) => task("配置", () => configureSync({ ...changes }));
  const loaded = !!state, remaining = syncRemaining(state);
  const ready = !!state?.enabled && !!state?.passphraseSet && !!transport?.endpoint;
  const hint = !state ? "" : !state.passphraseSet ? "先设置同步口令" : !transport?.endpoint ? "先填写 WebDAV 地址" : !state.enabled ? "启用同步后可手动触发" : "";
  const status = syncStatusLine(snapshot), history = state?.history ?? [], conflicts = state?.conflicts ?? [];
  const counts = (entry: SyncHistoryEntry) => [`推送 ${entry.pushed}`, `拉取 ${entry.pulled}`, ...(entry.removed ? [`删除 ${entry.removed}`] : []), ...(entry.ignored ? [`忽略 ${entry.ignored}`] : []), ...(entry.complete === false ? [`还有 ${entry.remaining ?? 0} 条未完成`] : [])].join(" · ");
  const connection = (): SyncTransportDraft => ({ endpoint: draft.endpoint.trim(), root: draft.root.trim(), user: draft.user.trim(), ...(draft.password ? { password: draft.password } : {}) });
  const saveConnection = () => task("transport", async () => { adopt(await saveTransport(connection())); setNotice("已保存连接设置"); });
  // 先保存再测试，保证测的就是用户眼前这份配置。
  const testConnection = () => task("test", async () => {
    adopt(await saveTransport(connection()));
    const result = await testTransport(connection());
    if (result.ok) setNotice(`连接成功（HTTP ${result.status ?? "?"}）`); else setError(result.message);
  });
  const changing = !!state?.passphraseSet, mismatch = changing && !!confirm && confirm !== passphrase;
  const savePassphrase = () => task("口令", async () => {
    await setSyncPassphrase(passphrase, changing ? current : undefined);
    setPassphrase(""); setConfirm(""); setCurrent("");
    setNotice(changing ? "远端已用新口令重写" : "已设置同步口令");
  });
  return <div ref={group}><Section title="同步">
    <div className="flex flex-col gap-2 px-3.5 py-3">
      <input className="settings-select w-full" aria-label="WebDAV 地址" placeholder="https://dav.jianguoyun.com/dav/" value={draft.endpoint} disabled={!!busy} spellCheck={false} onChange={e => setDraft({ ...draft, endpoint: e.target.value })}/>
      <div className="flex gap-2">
        <input className="settings-select flex-1" aria-label="WebDAV 目录" placeholder="hghub-sync" value={draft.root} disabled={!!busy} spellCheck={false} onChange={e => setDraft({ ...draft, root: e.target.value })}/>
        <input className="settings-select flex-1" aria-label="WebDAV 用户名" placeholder="用户名" value={draft.user} disabled={!!busy} spellCheck={false} autoComplete="off" onChange={e => setDraft({ ...draft, user: e.target.value })}/>
      </div>
      <input className="settings-select w-full" aria-label="WebDAV 应用密码" type="password" autoComplete="new-password" spellCheck={false} placeholder={transport?.hasPassword ? "已保存，留空表示不修改" : "应用专用密码"} value={draft.password} disabled={!!busy} onChange={e => setDraft({ ...draft, password: e.target.value })}/>
      <div className="flex items-center justify-end gap-4 text-[12px] text-primary">
        <button className="pressable disabled:opacity-50" disabled={!!busy} onClick={() => void saveConnection()}>{busy === "transport" ? "保存中…" : "保存连接"}</button>
        <button className="pressable disabled:opacity-50" disabled={!!busy} onClick={() => void testConnection()}>{busy === "test" ? "测试中…" : "测试连接"}</button>
      </div>
    </div>
    <Setting icon={<IRefresh size={16}/>} title="启用同步" description={status.text}>
      <Toggle label="启用同步" on={!!state?.enabled} disabled={!!busy || !loaded} onChange={enabled => void configure({ enabled })}/>
    </Setting>
    <Setting icon={<IDownload size={16}/>} title="同步" description={hint || "先合并再推送；只拉取不改动远端"}>
      <div className="flex flex-col items-end gap-2 text-[12px] text-primary">
        <button className="pressable disabled:opacity-50" aria-label="立即同步" disabled={!ready || !!busy} onClick={() => void task("full", () => runSync("full"))}>{busy === "full" ? "同步中…" : "立即同步"}</button>
        <button className="pressable disabled:opacity-50" aria-label="只拉取" disabled={!ready || !!busy} onClick={() => void task("pull", () => runSync("pull"))}>{busy === "pull" ? "拉取中…" : "只拉取"}</button>
        {remaining > 0 && <button className="pressable disabled:opacity-50" aria-label="继续同步" disabled={!ready || !!busy} onClick={() => void task("full", () => runSync("full"))}>{busy === "full" ? "同步中…" : `还有 ${remaining} 条，继续同步`}</button>}
      </div>
    </Setting>
    <div className="flex flex-col gap-2 px-3.5 py-3">
      <div className="flex items-baseline justify-between gap-3"><span className="text-[12.5px]">同步口令{state?.passphraseSet ? " · 已设置" : ""}</span><span className="text-[11px] text-mut">{state?.passphraseSet ? "更换会重写远端全部记录" : "各设备必须使用同一口令"}</span></div>
      <p className="text-[11px] text-mut">口令只在本机派生成加密密钥，不会上传；忘记后只能换成新口令重写远端。</p>
      {state?.passphraseSet && <>
        <label className="text-[11px] text-mut" htmlFor="sync-current">当前口令</label>
        <input id="sync-current" className="settings-select w-full" aria-label="当前口令" type="password" autoComplete="current-password" spellCheck={false} value={current} disabled={!!busy} onChange={e => setCurrent(e.target.value)}/>
      </>}
      <label className="text-[11px] text-mut" htmlFor="sync-new">{state?.passphraseSet ? "新口令" : "设置口令（至少 8 位）"}</label>
      <input id="sync-new" className="settings-select w-full" aria-label={state?.passphraseSet ? "新口令" : "设置口令"} type="password" autoComplete="new-password" spellCheck={false} value={passphrase} disabled={!!busy} onChange={e => setPassphrase(e.target.value)}/>
      {!!state?.passphraseSet && <>
        <label className="text-[11px] text-mut" htmlFor="sync-confirm">确认新口令</label>
        <input id="sync-confirm" className="settings-select w-full" aria-label="确认新口令" type="password" autoComplete="new-password" spellCheck={false} value={confirm} disabled={!!busy} onChange={e => setConfirm(e.target.value)}/>
        {mismatch && <p role="alert" className="text-[11px] text-danger">两次输入的新口令不一致</p>}
      </>}
      <div className="flex items-center justify-between gap-3 pt-1">
        <span className="text-[11px] text-mut">{state?.passphraseSet ? "换完后其他设备也要改成新口令" : "设置后即可开始同步"}</span>
        <button className="pressable text-[12px] text-primary disabled:opacity-50" disabled={!!busy || !passphrase || mismatch || (state?.passphraseSet === true && (!current || !confirm))} onClick={() => void savePassphrase()}>{busy === "口令" ? "保存中…" : (state?.passphraseSet ? "保存新口令" : "设置口令")}</button>
      </div>
    </div>
    <Setting icon={<IPhone size={16}/>} title="设备名" description={state ? `设备 ID ${state.deviceId.slice(0, 8)}` : undefined}>
      <input className="settings-select w-[132px]" aria-label="设备名" value={label} maxLength={40} disabled={!!busy} onChange={e => setLabel(e.target.value)} onBlur={() => { if (state && label.trim() && label.trim() !== state.deviceLabel) void configure({ deviceLabel: label.trim() }); }} onKeyDown={e => { if (e.key === "Enter") e.currentTarget.blur(); }}/>
    </Setting>
    {SCOPES.map(scope => <Setting key={scope.key} icon={<IChevR size={16}/>} title={scope.title} description={scope.description}>
      <Toggle label={scope.title} on={!!state?.scope[scope.key]} disabled={!!busy || !loaded} onChange={on => { if (state) void configure({ scope: { ...state.scope, [scope.key]: on } }); }}/>
    </Setting>)}
    <Setting icon={<IChevR size={16}/>} title="自动同步" description="应用运行期间按间隔同步">
      <select className="settings-select" aria-label="自动同步间隔" disabled={!!busy || !loaded} value={state?.autoIntervalMin ?? 0} onChange={e => void configure({ autoIntervalMin: Number(e.target.value) })}>
        {INTERVALS.map(([value, text]) => <option key={value} value={value}>{text}</option>)}
      </select>
    </Setting>
    {!!state?.pending.length && <details className="px-3.5 py-3"><summary className="text-[12.5px] cursor-pointer">待补齐插件 · {state.pending.length}</summary><div className="mt-2 text-[11px] text-mut">
      {state.pending.map(item => <div className="flex items-center gap-2 py-1.5" key={item.id}><span className="flex-1 break-all">{item.name} · v{item.version}</span><button className="pressable text-primary" onClick={() => manageImport(item.updateUrl || item.source)}>去补齐</button></div>)}
    </div></details>}
    <Setting icon={<ITrash size={16}/>} title="危险操作" description="不可撤销；其他设备在下次同步后跟随">
      <div className="flex flex-col items-end gap-2 text-[12px]">
        <button className="pressable disabled:opacity-50" disabled={!ready || !!busy} onClick={() => { if (window.confirm("用本机数据覆盖远端？其他设备的记录会被改成这台设备的版本。")) void task("overwrite", () => overwriteRemote()); }}>{busy === "overwrite" ? "推送中…" : "以本机覆盖远端"}</button>
        <button className="pressable disabled:opacity-50" disabled={!ready || !!busy} onClick={() => { if (window.confirm("清空远端全部记录？其他设备同步后会变成空数据，本机内容保留。")) void task("reset", () => resetRemote()); }}>{busy === "reset" ? "清空中…" : "清空远端记录"}</button>
      </div>
    </Setting>
    <details className="px-3.5 py-3"><summary className="text-[12.5px] cursor-pointer">同步历史</summary><div className="mt-2 text-[11px] text-mut">
      {history.length ? history.map((entry, index) => <div className="flex items-baseline gap-2 py-1" key={`${entry.at}-${index}`}>
        <span className="shrink-0">{formatSyncTime(entry.at)}</span>
        <span className={entry.ok ? "shrink-0" : "shrink-0 text-danger"}>{entry.ok ? "成功" : "失败"}</span>
        <span className="flex-1 break-all">{entry.ok ? counts(entry) : entry.error ? `${syncFailureText(entry.error.code, entry.error.message)}（${entry.error.code}）` : "同步失败"}</span>
      </div>) : <p>还没有同步记录</p>}
    </div></details>
    {!!conflicts.length && <div className="px-3.5 py-3"><div className="text-[12.5px] text-on">待处理冲突 {conflicts.length}</div><div className="mt-2 text-[11px] text-mut">
      {conflicts.map(conflict => <div className="py-1.5" key={conflict.key}>
        <div className="break-all">{host.plugins.find(plugin => plugin.meta.id === conflict.pluginId)?.meta.name || conflict.pluginId} · {conflict.settingKey}</div>
        <div className="mt-1 flex items-center gap-3 text-[12px] text-primary">
          <button className="pressable min-w-0 max-w-[44%] truncate text-left disabled:opacity-50" title={`本机：${showValue(conflict.local)}`} disabled={!!busy} onClick={() => void task("冲突", () => resolveConflict(conflict.key, "local"))}>本机：{showValue(conflict.local)}</button>
          <button className="pressable min-w-0 max-w-[44%] truncate text-left disabled:opacity-50" title={`远端：${showValue(conflict.remote)}`} disabled={!!busy} onClick={() => void task("冲突", () => resolveConflict(conflict.key, "remote"))}>远端：{showValue(conflict.remote)}</button>
        </div>
      </div>)}
    </div></div>}
  </Section>
  {error && <div className="mt-2 px-1"><Notice error={error}/></div>}
  {notice && <p role="status" className="mt-2 px-1 text-[11px] text-mut">{notice}</p>}
  </div>;
}

// Same row and group structure as the other settings groups.
function Section({title,children}:{title:string;children:ReactNode}) {return <div className="refined-settings-group"><h2 className="text-[10.5px] font-semibold text-dim tracking-wide px-1 mt-4 mb-1.5">{title}</h2><section className="rounded-(--r-md) bg-s2 divide-y divide-s3">{children}</section></div>;}
function Setting({icon,title,description,children}:{icon:ReactNode;title:string;description?:ReactNode;children?:ReactNode}) {return <div className="flex items-center gap-3 px-3.5 py-3"><span className="shrink-0 w-8 h-8 rounded-full bg-s3 flex items-center justify-center text-primary">{icon}</span><div className="flex-1 min-w-0"><div className="text-[12.5px] text-on">{title}</div>{description&&<div className="text-[10.5px] text-mut">{description}</div>}</div><div className="shrink-0 flex">{children}</div></div>;}
