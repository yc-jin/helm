import { useEffect, useState } from "react";

// The app beside its window (src/quota/desktop-shell.js): tray, starting at login, quota notices. A browser preview has none of it.
export interface DesktopWatchState {
  enabled: boolean;
  low: number;
  reset: boolean;
  dndEnabled?: boolean;
  dndStart?: string;
  dndEnd?: string;
  minSeverity?: "info" | "warn" | "critical";
  allowCriticalInDnd?: boolean;
}
export interface DesktopHotkeyState {
  enabled: boolean;
  accelerator: string;
  target: "mini" | "main";
}
export interface DesktopShellState {
  tray: boolean;
  closeToTray: boolean;
  guided: boolean;
  onboardingVersion?: number;
  needsOnboarding?: boolean;
  notices: boolean;
  login: { available: boolean; open: boolean };
  watch: DesktopWatchState;
  hotkey?: DesktopHotkeyState;
  lows: number[];
}
export interface DesktopShellPatch {
  closeToTray?: boolean;
  guided?: boolean;
  onboardingVersion?: number;
  login?: boolean;
  watch?: Partial<DesktopWatchState>;
  hotkey?: Partial<DesktopHotkeyState>;
}
/** One line of a connection's recent reads, newest first; several reads with the same end share a line. */
export interface ReadLine { at: string; ok: boolean; code?: string; message?: string | null; automatic: boolean; quiet?: boolean; count?: number }
export interface ShellBridge { get(): Promise<DesktopShellState>; set(patch: DesktopShellPatch): Promise<DesktopShellState>; readHistory(id: string): Promise<ReadLine[]> }
declare global { interface Window { shellBridge?: ShellBridge } }

let current: DesktopShellState | null = null;
let inflight: Promise<void> | null = null;
let failCount = 0;
let retryBackoffTimer: ReturnType<typeof setTimeout> | null = null;
const listeners = new Set<() => void>();
const publish = (value: DesktopShellState) => {
  failCount = 0;
  current = value;
  for (const listener of listeners) listener();
};

function fetchDesktopShellOnce() {
  if (current || inflight || !window.shellBridge) return;
  inflight = window.shellBridge
    .get()
    .then(publish)
    .catch(() => {
      if (!current && failCount < 5) {
        failCount += 1;
        if (retryBackoffTimer) clearTimeout(retryBackoffTimer);
        retryBackoffTimer = setTimeout(() => {
          retryBackoffTimer = null;
          fetchDesktopShellOnce();
        }, 250 * failCount);
      }
    })
    .finally(() => { inflight = null; });
}

export function useDesktopShell() {
  const [, redraw] = useState(0);
  useEffect(() => {
    const listener = () => redraw(count => count + 1);
    listeners.add(listener);
    fetchDesktopShellOnce();
    // Retry briefly if flushSync mounted components before Tauri bridge registration completed.
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    if (!current && !window.shellBridge) {
      let attempts = 0;
      const poll = () => {
        if (current) return;
        if (window.shellBridge) {
          fetchDesktopShellOnce();
          return;
        }
        if (++attempts < 20) retryTimer = setTimeout(poll, 120);
      };
      retryTimer = setTimeout(poll, 80);
    }
    const onFocus = () => {
      if (!current) fetchDesktopShellOnce();
    };
    window.addEventListener("focus", onFocus);
    return () => {
      listeners.delete(listener);
      window.removeEventListener("focus", onFocus);
      if (retryTimer) clearTimeout(retryTimer);
    };
  }, []);
  const set = (patch: DesktopShellPatch): Promise<boolean> => {
    if (!window.shellBridge) return Promise.resolve(false);
    return window.shellBridge.set(patch).then(value => {
      publish(value);
      return true;
    }).catch((err: unknown) => {
      const code = String(err ?? "");
      if (code.includes("HOTKEY_CONFLICT")) {
        window.usageData?.toast("该快捷键已被系统或其他程序占用，请换一个组合");
      } else if (code.includes("HOTKEY_MODIFIER_REQUIRED")) {
        window.usageData?.toast("全局热键至少需要包含 Ctrl / Alt / Shift 之一");
      } else if (code.includes("HOTKEY_RESERVED") || code.includes("HOTKEY_INVALID")) {
        window.usageData?.toast("该快捷键组合不可用，请重新选择");
      } else {
        window.usageData?.toast("保存桌面设置失败，请稍后重试");
      }
      return false;
    });
  };
  return { state: current, set };
}
