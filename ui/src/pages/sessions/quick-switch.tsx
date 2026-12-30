import { useCallback, useEffect, useMemo, useState, type KeyboardEvent } from "react";
import { IconBolt, IconFolder } from "@tabler/icons-react";
import { AgentMark, EmptyState, OutlineNav, SearchField, Sheet } from "@ui/kit";
import { createSessionsModel, getGlobals, getSettingsHost, showView, useSessionsHost, useWorkbenchExtensions, type SessionRow } from "@ui/data";
import { projectNavigation, useProjectSelection } from "@ui/data/project-host";
import { useUsageHost } from "@ui/data/usage-host";
import { openRecapSheet } from "../stats/recap-sheet";

// Ctrl+K from anywhere: commands (`>`), direct project workbench jump, recent sessions (`Ctrl+Enter` side-by-side), and pages.
type Entry = { key: string; kind: "command" | "project" | "session" | "page"; label: string; meta?: string; agent?: string; before?: string; run: (beside: boolean) => void };
const PAGES: { view: "quota" | "usage" | "cost" | "logs" | "projects" | "sessions" | "sources" | "settings"; label: string }[] = [
  { view: "quota", label: "概览" }, { view: "usage", label: "统计 · 用量" }, { view: "cost", label: "统计 · 费用" }, { view: "logs", label: "统计 · 请求日志" }, { view: "projects", label: "项目" }, { view: "sessions", label: "会话" }, { view: "sources", label: "Agent 管理" }, { view: "settings", label: "设置" },
];
const RECENT = 8, SESSIONS = 24, PROJECTS = 8;

function Switcher({ onClose }: { onClose: () => void }) {
  const host = useSessionsHost(), usageHost = useUsageHost(false), extensionsEnabled = useWorkbenchExtensions(), data = host.get(), agents = getGlobals().agentCatalog.agents, [query, setQuery] = useState(""), [at, setAt] = useState(0);
  const projState = useProjectSelection();
  const rawTrim = query.trim();
  const commandOnly = rawTrim.startsWith(">");
  const needle = (commandOnly ? rawTrim.slice(1).trim() : rawTrim).toLowerCase();

  const focusSearch = useCallback((node: HTMLDivElement | null) => { node?.querySelector<HTMLInputElement>("input")?.focus({ preventScroll: true }); }, []);
  useEffect(() => {
    const release = host.holdAll();
    void projectNavigation.ensureList();
    return release;
  }, [host]);

  const list = data.all ?? data.list;
  const model = useMemo(() => createSessionsModel({ list, agent: "all", range: "all", sort: "recent", query: "", group: "time", labels: data.labels }), [list, data.labels]);
  const sessions = useMemo(() => model.groups().flatMap(group => group.sessions).sort((a, b) => b.end.localeCompare(a.end)), [model]);
  const openSession = (session: SessionRow, beside: boolean) => {
    onClose(); showView("sessions");
    if (!host.readable(session.agent)) { host.read(null); host.drillDown(session.agent, "all", session.name || session.project || ""); return; }
    if (beside && host.get().reading) host.readAlso(session); else host.read(session);
  };

  const commands = useMemo<Entry[]>(() => [
    {
      key: "cmd:theme",
      kind: "command",
      label: "切换深浅色主题",
      meta: "在浅色与深色外观间即时切换",
      run: () => {
        onClose();
        const isDark = document.documentElement.classList.contains("dark");
        getSettingsHost().theme.set(isDark ? "light" : "dark");
      },
    },
    ...(extensionsEnabled ? [{
      key: "cmd:board",
      kind: "command" as const,
      label: "打开 Agent 互联看板",
      meta: "查看多 Agent 实时动态与手动通知",
      run: () => {
        onClose();
        (window as unknown as { __helmPendingOpenBoard?: boolean }).__helmPendingOpenBoard = true;
        showView("projects");
        window.dispatchEvent(new Event("projects-open-board"));
      },
    }] : []),
    {
      key: "cmd:recap-today",
      kind: "command",
      label: "打开今日工作复盘卡",
      meta: "汇总今日 Token、费用、缓存与 Git 提交",
      run: () => {
        onClose();
        openRecapSheet("today");
        showView("usage");
      },
    },
    {
      key: "cmd:recap-week",
      kind: "command",
      label: "打开近 7 天工作复盘卡",
      meta: "汇总本周效率并支持导出 Markdown",
      run: () => {
        onClose();
        openRecapSheet("7");
        showView("usage");
      },
    },
    {
      key: "cmd:storage",
      kind: "command",
      label: "打开全机冷缓存清理",
      meta: "定位过期构建产物与孤儿编译目录",
      run: () => {
        onClose();
        showView("projects");
        window.dispatchEvent(new Event("projects-open-workbench"));
        projectNavigation.focusProject({ tab: "storage" });
      },
    },
    {
      key: "cmd:refresh",
      kind: "command",
      label: "刷新全量用量与额度",
      meta: "重新扫描本机 Agent 日志",
      run: () => {
        onClose();
        void usageHost.refresh();
      },
    },
    ...(window.windowBridge?.toggleMini ? [{
      key: "cmd:mini",
      kind: "command" as const,
      label: "切换托盘迷你卡",
      meta: "呼出或隐藏右下角桌面迷你卡",
      run: () => {
        onClose();
        void window.windowBridge?.toggleMini?.();
      },
    }] : []),
  ], [extensionsEnabled, onClose, usageHost]);

  const entries = useMemo<Entry[]>(() => {
    const has = (...values: (string | null | undefined)[]) => !needle || values.some(value => value?.toLowerCase().includes(needle));
    const rows: Entry[] = [];

    const matchedCmds = commands.filter(cmd => has(cmd.label, cmd.meta));
    if (commandOnly || needle) {
      matchedCmds.forEach((cmd, idx) => rows.push({ ...cmd, before: idx === 0 ? "快捷命令" : undefined }));
    }
    if (commandOnly) return rows;

    const matchedProjects = projState.projects
      .filter(p => has(p.name, p.root, p.branch))
      .slice(0, needle ? PROJECTS : 4);
    matchedProjects.forEach((proj, idx) => {
      rows.push({
        key: "proj:" + proj.id,
        kind: "project",
        before: idx === 0 ? "项目工作台" : undefined,
        label: proj.name,
        meta: [proj.branch, proj.dirtyCount > 0 ? `${proj.dirtyCount} 改动` : proj.isGit ? "干净" : "目录"].filter(Boolean).join(" · "),
        run: () => {
          onClose();
          showView("projects");
          window.dispatchEvent(new Event("projects-open-workbench"));
          projectNavigation.focusProject({ projectId: proj.id, tab: "overview" });
        },
      });
    });

    const found = sessions.filter(session => has(session.name, session.title, session.project, session.cwd, session.id, agents[session.agent]?.name, ...session.models)).slice(0, needle ? SESSIONS : RECENT);
    found.forEach((session, index) => {
      rows.push({
        key: "s:" + session.key,
        kind: "session",
        agent: session.agent,
        before: index ? undefined : needle ? "会话" : "最近的会话",
        label: session.name || session.project || model.span(session),
        meta: (agents[session.agent]?.name ?? session.agent) + (session.project && session.name ? " · " + session.project : "") + " · " + model.span(session),
        run: beside => openSession(session, beside),
      });
    });

    if (!needle) {
      matchedCmds.slice(0, 4).forEach((cmd, idx) => rows.push({ ...cmd, before: idx === 0 ? "常用命令（输入 > 看全部）" : undefined }));
    }

    PAGES.filter(page => has(page.label)).forEach((page, index) => rows.push({
      key: "v:" + page.view,
      kind: "page",
      before: index ? undefined : "页面",
      label: page.label,
      run: () => { onClose(); if (page.view === "sessions") host.read(null); showView(page.view); },
    }));
    return rows;
  }, [sessions, projState.projects, commands, needle, commandOnly, agents, model, host, onClose]);

  useEffect(() => { setAt(0); }, [needle, commandOnly]);
  const current = entries[Math.min(at, entries.length - 1)];
  const keyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.nativeEvent.isComposing) return;
    if (event.key === "ArrowDown") { event.preventDefault(); setAt(value => (value + 1) % Math.max(1, entries.length)); }
    else if (event.key === "ArrowUp") { event.preventDefault(); setAt(value => (value - 1 + entries.length) % Math.max(1, entries.length)); }
    else if (event.key === "Enter" && current) { event.preventDefault(); current.run(event.ctrlKey || event.metaKey); }
  };
  return <div ref={focusSearch} className="ff-quick-switch-sheet flex min-h-0 flex-col gap-3" data-quick-switch onKeyDown={keyDown}>
    <div className="shrink-0">
      <SearchField value={query} onChange={value => setQuery(value.slice(0, 120))} maxLength={120} placeholder="搜项目、会话、页面，或输入 > 运行快捷命令…" aria-label="全站命令与快速切换" />
    </div>
    <div className="min-h-0 flex-1 overflow-y-auto pr-0.5" data-quick-switch-results>
      {entries.length ? <OutlineNav fill={false} aria-label="结果" active={current?.key ?? null} onSelect={key => entries.find(entry => entry.key === key)?.run(false)}
        items={entries.map(entry => ({
          key: entry.key,
          label: entry.label,
          meta: entry.meta,
          before: entry.before,
          lead: entry.agent
            ? <AgentMark agent={entry.agent} variant="icon" size={16} />
            : entry.kind === "command"
              ? <IconBolt size={15} className="text-muted-foreground" aria-hidden />
              : entry.kind === "project"
                ? <IconFolder size={15} className="text-muted-foreground" aria-hidden />
                : undefined,
        }))} /> : <EmptyState message={"没有匹配“" + query.trim() + "”的内容。"} />}
    </div>
  </div>;
}
export function QuickSwitch() {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const key = (event: globalThis.KeyboardEvent) => { if ((event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "k" && !event.isComposing) { event.preventDefault(); setOpen(value => !value); } };
    const ask = () => setOpen(true);
    window.addEventListener("keydown", key); window.addEventListener("quick-switch", ask);
    return () => { window.removeEventListener("keydown", key); window.removeEventListener("quick-switch", ask); };
  }, []);
  return <Sheet open={open} onOpenChange={setOpen} size="lg" scrollable={false} title="快速切换">{open ? <Switcher onClose={() => setOpen(false)} /> : null}</Sheet>;
}
