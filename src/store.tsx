import { createContext, useCallback, useContext, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { platform } from "./environment";
import type { SourceStart } from "./plugins/sourceMatching";
export type Tab = "home" | "category" | "search" | "profile";
export type Theme = "dark" | "light";
export type PageInput = { kind: "plugins"; focusId?: string; importLocation?: string } | { kind: "settings" } | { kind: "media"; pluginId: string; mediaId: string; start?: SourceStart } | { kind: "section"; pluginId: string; sectionId: string; title?: string } | { kind: "live"; pluginId: string } | { kind: "articles"; pluginId: string } | { kind: "article"; pluginId: string; articleId: string } | { kind: "feed"; pluginId: string } | { kind: "recommendations"; pluginId: string };
export type Page = PageInput & { key: string };
function read<T>(key: string, fallback: T): T { try { return JSON.parse(localStorage.getItem(key) || "null") ?? fallback; } catch { return fallback; } }
const readTheme = (): Theme => read<string>("hpp.theme", "dark") === "light" ? "light" : "dark";
const readStartPage = (): Tab => { const value = read<string>("hpp.startPage", "home"); return ["home", "search", "category", "profile"].includes(value) ? value as Tab : "home"; };
const readCardColumns = () => { const value = read<number>("hpp.cardColumns", 0); return [4, 5, 6, 7, 8].includes(value) ? value : 0; };
const readMuteOnStartup = () => read<boolean>("hpp.startMuted", true) !== false;
const readVolume = () => { const value = read("hpp.volume", 0.7); return typeof value === "number" && Number.isFinite(value) ? Math.min(1, Math.max(0, value)) : 0.7; };
function useApplication() {
  const [theme, setTheme] = useState<Theme>(readTheme);
  const [startPage, setStartPage] = useState<Tab>(readStartPage);
  const [cardColumns, setCardColumns] = useState<number>(readCardColumns);
  const [tab, setTabRaw] = useState<Tab>(startPage), [stack, setStack] = useState<Page[]>([]);
  const [muteOnStartup, setMuteOnStartup] = useState(readMuteOnStartup);
  const [volume, setVolume] = useState(readVolume);
  const [watching, setWatching] = useState(false);
  const [muted, setMuted] = useState(muteOnStartup);
  const [theater, setTheater] = useState(false), [fs, setFs] = useState(false), [clean, setClean] = useState(false);
  const [strictSecurity, setStrict] = useState(true), [strictSecurityReady, setSecurityReady] = useState(false), [securityPending, setPending] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    document.documentElement.classList.toggle("theme-light", theme === "light"); document.documentElement.style.colorScheme = theme;
    try { localStorage.setItem("hpp.theme", JSON.stringify(theme)); localStorage.setItem("hpp.startMuted", JSON.stringify(muteOnStartup)); localStorage.setItem("hpp.volume", JSON.stringify(volume)); } catch { setError("无法保存应用偏好"); }
  }, [theme, muteOnStartup, volume]);
  useEffect(() => {
    try { localStorage.setItem("hpp.startPage", JSON.stringify(startPage)); localStorage.setItem("hpp.cardColumns", JSON.stringify(cardColumns)); }
    catch { setError("无法保存应用偏好"); }
  }, [startPage, cardColumns]);
  // Preferences written back by a sync are already in localStorage; re-read the whitelisted keys once.
  useEffect(() => {
    const applied = () => { setTheme(readTheme()); setStartPage(readStartPage()); setCardColumns(readCardColumns()); setMuteOnStartup(readMuteOnStartup()); setVolume(readVolume()); };
    window.addEventListener("hpp.sync.applied", applied);
    return () => window.removeEventListener("hpp.sync.applied", applied);
  }, []);
  useEffect(() => { void invoke<{strict_security:boolean}>("app_boot").then(v => { setStrict(v.strict_security); setSecurityReady(true); }).catch(() => setError("无法读取网络设置")); }, []);
  const setStrictSecurity = useCallback(async (strict: boolean) => { setPending(true); try { setStrict(await invoke<boolean>("security_set", { strict })); } finally { setPending(false); } }, []);
  const setTab = useCallback((tab: Tab) => { setTabRaw(tab); setStack([]); }, []);
  const push = useCallback((p: PageInput) => setStack(old => [...old, { ...p, key: crypto.randomUUID() }]), []);
  const replace = useCallback((p: PageInput) => setStack(old => [...old.slice(0, -1), { ...p, key: crypto.randomUUID() }]), []);
  const pop = useCallback(() => setStack(old => old.slice(0, -1)), []);
  return { watching, setWatching, platform, theme, setTheme, startPage, setStartPage, cardColumns, setCardColumns, tab, setTab, stack, push, replace, pop, muteOnStartup, setMuteOnStartup, volume, setVolume, muted, setMuted, theater, setTheater, fs, setFs, clean, setClean, strictSecurity, strictSecurityReady, securityPending, setStrictSecurity, error };
}
const Context = createContext<ReturnType<typeof useApplication>>(null!);
export const useStore = () => useContext(Context);
export function AppProvider({children}: {children: React.ReactNode}) { const value = useApplication(); return <Context.Provider value={value}>{children}</Context.Provider>; }
