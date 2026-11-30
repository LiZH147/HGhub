import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { IChevR, IDownload, ILockF, IPhone, IRefresh, ITrash } from "../icons";
import { Toggle } from "../components/ui";
import { Notice } from "./BrowsePages";
import { useHost } from "./HostContext";
import type { SyncHistoryEntry, SyncScope } from "./protocol";
import {
  configureSync, consumeSyncFocus, formatSyncTime, loadSyncState, overwriteRemote, resetRemote, runSync,
  setSyncPassphrase, subscribeSync, syncSnapshot, syncErrorMessage, syncFailureText, syncStatusLine, type SyncConfigureChanges,
} from "./syncClient";

const SCOPES: { key: keyof SyncScope; title: string; description: string }[] = [
  { key: "library", title: "片库与进度", description: "收藏、追更与续播位置" },
  { key: "prefs", title: "应用偏好", description: "外观、启动页、卡片列数、音量与片库设置" },
  { key: "pluginSettings", title: "插件设置", description: "各插件的非密码项" },
  { key: "installed", title: "插件安装清单", description: "远端有而本机没有的插件列在待补齐" },
];
const INTERVALS: [number, string][] = [[0, "关闭"], [30, "30 分钟"], [60, "60 分钟"], [120, "120 分钟"]];

export default function SettingsSync({ manage, manageImport }: { manage: () => void; manageImport: (location?: string) => void }) {
  const host = useHost(), group = useRef<HTMLDivElement>(null);
  const [snapshot, setSnapshot] = useState(syncSnapshot());
  const [busy, setBusy] = useState(""), [error, setError] = useState(""), [notice, setNotice] = useState("");
  const [passphrase, setPassphrase] = useState(""), [label, setLabel] = useState("");
  useEffect(() => {
    const off = subscribeSync(() => setSnapshot(syncSnapshot()));
    void loadSyncState().catch(e => setError(syncErrorMessage(e)));
    return off;
  }, []);
  useEffect(() => { if (consumeSyncFocus()) requestAnimationFrame(() => group.current?.scrollIntoView({ block: "start" })); }, []);
  const state = snapshot.state, plugins = host.plugins.filter(plugin => plugin.meta.kind === "sync");
  useEffect(() => { setLabel(state?.deviceLabel || ""); }, [state?.deviceLabel]);
  const task = async (name: string, work: () => Promise<unknown>) => {
    setBusy(name); setError(""); setNotice("");
    try { await work(); } catch (e) { setError(syncErrorMessage(e)); } finally { setBusy(""); }
  };
  const configure = (changes: SyncConfigureChanges) => task("配置", () => configureSync(changes));
  const selected = plugins.find(plugin => plugin.meta.id === state?.pluginId)?.meta.id ?? plugins[0]?.meta.id ?? "";
  const loaded = !!state, ready = !!state?.enabled && !!state?.passphraseSet && !!state?.pluginId;
  const hint = !state ? "" : !state.pluginId ? "先选择同步插件" : !state.passphraseSet ? "先设置同步口令" : !state.enabled ? "启用同步后可手动触发" : "";
  const status = syncStatusLine(snapshot), history = state?.history ?? [];
  const counts = (entry: SyncHistoryEntry) => [`推送 ${entry.pushed}`, `拉取 ${entry.pulled}`, ...(entry.removed ? [`删除 ${entry.removed}`] : []), ...(entry.ignored ? [`忽略 ${entry.ignored}`] : [])].join(" · ");
  if (!plugins.length) return <div ref={group}><Section title="同步">
    <Setting icon={<IRefresh size={16}/>} title="安装同步插件" description="同步需要 kind 为 sync 的插件，记录存在你自己的服务器上"><button className="pressable text-[12px] text-primary" onClick={manage}>前往插件中心</button></Setting>
  </Section></div>;
  return <div ref={group}><Section title="同步">
    <Setting icon={<IRefresh size={16}/>} title="启用同步" description={status.text}>
      <Toggle label="启用同步" on={!!state?.enabled} disabled={!!busy || !loaded} onChange={enabled => void configure({ enabled, pluginId: selected })}/>
    </Setting>
    <Setting icon={<IChevR size={16}/>} title="同步插件" description={plugins.length > 1 ? "只使用一个" : `v${plugins[0].meta.version}`}>
      <select className="settings-select" aria-label="同步插件" disabled={!!busy || plugins.length < 2} value={selected} onChange={e => void configure({ pluginId: e.target.value })}>
        {plugins.map(plugin => <option key={plugin.meta.id} value={plugin.meta.id}>{plugin.meta.name}</option>)}
      </select>
    </Setting>
    <Setting icon={<IDownload size={16}/>} title="同步" description={hint || "先合并再推送；只拉取不改动远端"}>
      <div className="flex flex-col items-end gap-2 text-[12px] text-primary">
        <button className="pressable disabled:opacity-50" aria-label="立即同步" disabled={!ready || !!busy} onClick={() => void task("full", () => runSync("full"))}>{busy === "full" ? "同步中…" : "立即同步"}</button>
        <button className="pressable disabled:opacity-50" aria-label="只拉取" disabled={!ready || !!busy} onClick={() => void task("pull", () => runSync("pull"))}>{busy === "pull" ? "拉取中…" : "只拉取"}</button>
      </div>
    </Setting>
    <Setting icon={<ILockF size={16}/>} title="同步口令" description={state?.passphraseSet ? "已设置；口令只在本机派生密钥，不上传" : "各设备用同一口令才能读到同一份数据"}>
      <div className="flex items-center gap-2">
        <input className="settings-select w-[132px]" aria-label="同步口令" type="password" autoComplete="new-password" spellCheck={false} placeholder={state?.passphraseSet ? "更换口令" : "设置口令"} value={passphrase} disabled={!!busy} onChange={e => setPassphrase(e.target.value)}/>
        <button className="pressable text-[12px] text-primary disabled:opacity-50" disabled={!!busy || !passphrase} onClick={() => void task("口令", async () => { await setSyncPassphrase(passphrase); setPassphrase(""); setNotice("已设置同步口令"); })}>{busy === "口令" ? "保存中…" : "保存"}</button>
      </div>
    </Setting>
    <Setting icon={<IPhone size={16}/>} title="设备名" description={state ? `设备 ID ${state.deviceId.slice(0, 8)}` : undefined}>
      <input className="settings-select w-[132px]" aria-label="设备名" value={label} maxLength={40} disabled={!!busy} onChange={e => setLabel(e.target.value)} onBlur={() => { if (state && label.trim() && label.trim() !== state.deviceLabel) void configure({ deviceLabel: label.trim() }); }} onKeyDown={e => { if (e.key === "Enter") e.currentTarget.blur(); }}/>
    </Setting>
    {SCOPES.map(scope => <Setting key={scope.key} icon={<IChevR size={16}/>} title={scope.title} description={scope.description}>
      <Toggle label={scope.title} on={!!state?.scope[scope.key]} disabled={!!busy || !loaded} onChange={on => { if (state) void configure({ scope: { ...state.scope, [scope.key]: on } as SyncScope }); }}/>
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
  </Section>
  {error && <div className="mt-2 px-1"><Notice error={error}/></div>}
  {notice && <p role="status" className="mt-2 px-1 text-[11px] text-mut">{notice}</p>}
  </div>;
}

// Same row and group structure as the other settings groups.
function Section({title,children}:{title:string;children:ReactNode}) {return <div className="refined-settings-group"><h2 className="text-[10.5px] font-semibold text-dim tracking-wide px-1 mt-4 mb-1.5">{title}</h2><section className="rounded-(--r-md) bg-s2 divide-y divide-s3">{children}</section></div>;}
function Setting({icon,title,description,children}:{icon:ReactNode;title:string;description?:ReactNode;children?:ReactNode}) {return <div className="flex items-center gap-3 px-3.5 py-3"><span className="shrink-0 w-8 h-8 rounded-full bg-s3 flex items-center justify-center text-primary">{icon}</span><div className="flex-1 min-w-0"><div className="text-[12.5px] text-on">{title}</div>{description&&<div className="text-[10.5px] text-mut">{description}</div>}</div><div className="shrink-0 flex">{children}</div></div>;}
