import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  IconAlertTriangle,
  IconCheck,
  IconChevronDown,
  IconCircleDot,
  IconDots,
  IconPlugConnected,
  IconPlus,
  IconRefresh,
  IconSend,
  IconSparkles,
} from "@tabler/icons-react";
import {
  AgentMark,
  Appear,
  Button,
  Disclosure,
  DockMorph,
  EmptyState,
  IconButton,
  Marquee,
  Menu,
  PositionRail,
  PresenceItem,
  PresenceList,
  Segmented,
  SideRow,
  TextArea,
  toast,
  type RailMark,
} from "@ui/kit";
import { isComposing } from "@ui/kit/ime";
import { useKitMotion } from "@ui/kit/motion-mode";
import {
  agentCommStore,
  getProjectBridge,
  type AgentMcpStatus,
  type CommActionLink,
  type CommPolicyPatch,
  type CommSnapshot,
  type DeliveryMode,
  type MeshSnapshot,
  type PendingNotice,
  type ProjectEntry,
  type ProjectGovernanceState,
  type StorageScanResult,
} from "@ui/data";
import { HandoffBundleSheet, SessionBloatSheet } from "./handoff-drawer";

type LeftNavSelection =
  | { kind: "feed"; scope: "all" | "pending" | "sync" }
  | { kind: "agent"; agent: string };

type CenterMode = "feed" | "pending";

const CONTEXT_TAG_OPTIONS = ["空间发现", "路径护栏", "工作区", "额度"] as const;

function formatClock(iso?: string | null): string {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

function formatShortAge(iso?: string | null): string {
  if (!iso) return "";
  const mins = Math.floor((Date.now() - Date.parse(iso)) / 60_000);
  if (!Number.isFinite(mins) || mins < 1) return "刚刚";
  if (mins < 60) return `${mins}分前`;
  if (mins < 1440) return `${Math.floor(mins / 60)}时前`;
  return new Date(iso).toLocaleDateString(undefined, { month: "numeric", day: "numeric" });
}

function formatDayDivider(iso?: string | null): string {
  if (!iso) return "";
  const dt = new Date(iso);
  if (Number.isNaN(dt.getTime())) return "";
  const now = new Date();
  const sameDay = (a: Date, b: Date) =>
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate();
  if (sameDay(dt, now)) return "今天";
  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  if (sameDay(dt, yesterday)) return "昨天";
  return `${dt.getMonth() + 1}月${dt.getDate()}日`;
}

function LazyJsonDisclosure({
  summary,
  payload,
}: {
  summary: React.ReactNode;
  payload: unknown;
}) {
  const [open, setOpen] = useState(false);
  const formatted = useMemo(() => (open ? prettyJson(payload) : ""), [open, payload]);
  return (
    <Disclosure flush highlight="trigger" open={open} onOpenChange={setOpen} summary={summary}>
      {open ? <pre className="pj-comm-json">{formatted}</pre> : null}
    </Disclosure>
  );
}

function prettyJson(value: unknown): string {
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return "{}";
  }
}

function isAgentEligibleForScope(ag: AgentMcpStatus, hasScopedProject: boolean): boolean {
  return hasScopedProject || ag.scope !== "project";
}

function defaultChannelForAgents(agents: AgentMcpStatus[], hasScopedProject: boolean): string | null {
  const eligible = agents.filter(a => isAgentEligibleForScope(a, hasScopedProject));
  const connected = eligible.find(
    a => a.mcpConnected && a.health !== "stale_path" && a.health !== "shadow_config",
  );
  if (connected) return connected.agent;
  const installed = eligible.find(a => a.installed);
  return installed?.agent ?? eligible[0]?.agent ?? agents[0]?.agent ?? null;
}

function channelDisplayStatus(
  ag: AgentMcpStatus,
  lastActiveAt?: string | null,
  hasScopedProject = true,
): { label: string; tone: "ok" | "warn" | "muted"; dot: boolean } {
  if (!isAgentEligibleForScope(ag, hasScopedProject)) {
    return { label: "需选项目", tone: "muted", dot: false };
  }
  if (ag.health === "stale_path" || ag.health === "shadow_config") {
    return { label: "异常", tone: "warn", dot: false };
  }
  if (ag.mcpConnected) {
    const age = formatShortAge(lastActiveAt);
    return { label: age || "在线", tone: "ok", dot: true };
  }
  return { label: "", tone: "muted", dot: false };
}

export function AgentBoard({
  project,
  projects,
  meshSnapshot,
  meshLoading,
  governance = null,
  storage = null,
  query,
  onRefreshMesh,
  onCommUpdated,
  onOpenConnect,
  onNavigateStorage,
  onNavigateWorkbench,
  onNavigatePage,
}: {
  project: ProjectEntry | null;
  projects: ProjectEntry[];
  meshSnapshot: MeshSnapshot | null;
  meshLoading: boolean;
  governance?: ProjectGovernanceState | null;
  storage?: StorageScanResult | null;
  query: string;
  onRefreshMesh: () => Promise<void> | void;
  onCommUpdated?: (comm: CommSnapshot) => void;
  onOpenConnect: () => void;
  onNavigateStorage: () => void;
  onNavigateWorkbench?: () => void;
  onNavigatePage?: (page: string) => void;
}) {
  const bridge = getProjectBridge();
  const { full } = useKitMotion();
  const hasScopedProject = Boolean(project);
  const actionProject = project ?? projects[0] ?? null;
  const agents = meshSnapshot?.agents ?? [];
  const comm = meshSnapshot?.comm ?? null;

  const [nav, setNav] = useState<LeftNavSelection>(() => {
    const first = defaultChannelForAgents(agents, hasScopedProject);
    return first ? { kind: "agent", agent: first } : { kind: "feed", scope: "all" };
  });
  const [centerMode, setCenterMode] = useState<CenterMode>("feed");
  const [showAllCli, setShowAllCli] = useState(false);
  const [showAllEditor, setShowAllEditor] = useState(false);

  // Inline pending notice edit state (borderless in-place @ui/kit TextArea)
  const [editingNoticeId, setEditingNoticeId] = useState<string | null>(null);
  const [editingNoticeBody, setEditingNoticeBody] = useState("");
  const [editingNoticeDelivery, setEditingNoticeDelivery] = useState<DeliveryMode>("inbox");
  const [busyNoticeIds, setBusyNoticeIds] = useState<Set<string>>(() => new Set());
  const sendingNoticeRef = useRef<Set<string>>(new Set());

  // Bottom spatial-continuity manual notice dock
  const [dockOpen, setDockOpen] = useState(false);
  const [dockDelivery, setDockDelivery] = useState<DeliveryMode>("inbox");
  const [dockText, setDockText] = useState("");
  const [dockTags, setDockTags] = useState<string[]>(["空间发现", "路径护栏", "工作区"]);
  const [dockSending, setDockSending] = useState(false);
  const dockSendingRef = useRef(false);

  // PositionRail active tracking (updated by both rail clicks and stream scroll)
  const scrollRef = useRef<HTMLDivElement>(null);
  const [activeRailKey, setActiveRailKey] = useState<string | null>(null);

  // Drawers preserved losslessly
  const [bloatSessionKey, setBloatSessionKey] = useState<string | null>(null);
  const [handoffTarget, setHandoffTarget] = useState<{
    projectId: string | null;
    projectName?: string | null;
    worktreeId?: string | null;
    sessionKey?: string | null;
    sessionTitle?: string | null;
  } | null>(null);

  // Select default connected channel once agents arrive on first mount
  const initializedAgentRef = useRef(false);
  useEffect(() => {
    if (initializedAgentRef.current || agents.length === 0) return;
    initializedAgentRef.current = true;
    const first = defaultChannelForAgents(agents, hasScopedProject);
    if (first) setNav({ kind: "agent", agent: first });
  }, [agents, hasScopedProject]);

  // Data-driven CLI vs Editor channels (zero hardcoding!)
  const { cliChannels, editorChannels, connectedAgents } = useMemo(() => {
    const sortByRelevance = (list: AgentMcpStatus[]) =>
      [...list].sort((a, b) => {
        const rank = (x: AgentMcpStatus) => {
          if (!isAgentEligibleForScope(x, hasScopedProject)) return 2.5;
          if (x.mcpConnected && x.health === "connected") return 0;
          if (x.health === "stale_path" || x.health === "shadow_config") return 1;
          return x.installed ? 2 : 3;
        };
        return rank(a) - rank(b);
      });
    const cli = sortByRelevance(agents.filter(a => a.channelKind === "cli"));
    const editor = sortByRelevance(agents.filter(a => a.channelKind !== "cli"));
    const connected = agents.filter(
      a =>
        isAgentEligibleForScope(a, hasScopedProject) &&
        a.mcpConnected &&
        a.health !== "stale_path" &&
        a.health !== "shadow_config",
    );
    return { cliChannels: cli, editorChannels: editor, connectedAgents: connected };
  }, [agents, hasScopedProject]);

  const baseCliCount = Math.max(3, cliChannels.filter(a => a.installed || a.mcpConnected).length);
  const baseEditorCount = Math.max(3, editorChannels.filter(a => a.installed || a.mcpConnected).length);
  const visibleCli = showAllCli ? cliChannels : cliChannels.slice(0, baseCliCount);
  const visibleEditor = showAllEditor ? editorChannels : editorChannels.slice(0, baseEditorCount);

  const selectedAgentId = nav.kind === "agent" ? nav.agent : null;
  const selectedAgentObj = useMemo(
    () => (selectedAgentId ? agents.find(a => a.agent === selectedAgentId) ?? null : null),
    [agents, selectedAgentId],
  );
  const targetNoticeAgent = useMemo(() => {
    if (selectedAgentObj) return selectedAgentObj;
    const fallbackId = defaultChannelForAgents(agents, hasScopedProject);
    return agents.find(a => a.agent === fallbackId) ?? null;
  }, [selectedAgentObj, agents, hasScopedProject]);
  const targetCanCliTrigger = Boolean(targetNoticeAgent?.cliAvailable);

  // Clear draft text when switching target agent so messages never go to the wrong channel by mistake
  const prevTargetAgentRef = useRef<string | null>(targetNoticeAgent?.agent ?? null);
  useEffect(() => {
    const nextId = targetNoticeAgent?.agent ?? null;
    if (prevTargetAgentRef.current && nextId && prevTargetAgentRef.current !== nextId) {
      setDockText("");
      setEditingNoticeId(null);
    }
    prevTargetAgentRef.current = nextId;
  }, [targetNoticeAgent?.agent]);

  useEffect(() => {
    if (!targetCanCliTrigger && dockDelivery === "cli_trigger") {
      setDockDelivery("inbox");
    }
  }, [targetCanCliTrigger, dockDelivery]);

  // Scroll inline notice editor into view when opened so actions stay 100% visible
  useEffect(() => {
    if (!editingNoticeId || !scrollRef.current) return;
    const el = scrollRef.current.querySelector<HTMLElement>(
      `[data-pending-notice="${CSS.escape(editingNoticeId)}"]`,
    );
    el?.scrollIntoView({ behavior: full ? "smooth" : "auto", block: "nearest" });
  }, [editingNoticeId, full]);

  const handleUpdatePolicy = useCallback(
    async (patch: CommPolicyPatch) => {
      if (!bridge?.meshCommUpdatePolicy) return;
      try {
        const res = await bridge.meshCommUpdatePolicy(patch, project?.id ?? null);
        if (res.ok) {
          onCommUpdated?.(res.comm);
        } else {
          toast.show("同步策略更新失败，请重试", { tone: "warn" });
        }
      } catch {
        toast.show("同步策略更新异常，请重试", { tone: "warn" });
      }
    },
    [bridge, project?.id, onCommUpdated],
  );

  const handleRepairAgent = useCallback(
    async (ag: AgentMcpStatus) => {
      if (!bridge?.meshConnectMcp || (ag.scope === "project" && !project)) {
        onOpenConnect();
        return;
      }
      try {
        const res = await bridge.meshConnectMcp(ag.agent, true, project?.id ?? null);
        if (res.ok) {
          toast.show(`已修复 ${ag.label} 连接配置`);
          await onRefreshMesh();
        } else {
          onOpenConnect();
        }
      } catch {
        toast.show(`修复 ${ag.label} 连接失败，请在连接管理中重试`, { tone: "warn" });
        onOpenConnect();
      }
    },
    [bridge, project, onOpenConnect, onRefreshMesh],
  );

  // Publish live state & actions into the unified shell right summary panel (#summaryPanel)
  useEffect(() => {
    agentCommStore.publish({
      project,
      projects,
      selectedAgent: selectedAgentId,
      meshSnapshot,
      commSnapshot: comm,
      governance,
      storage,
      loading: meshLoading,
      onSelectAgent: agentId => {
        if (agentId) {
          setNav({ kind: "agent", agent: agentId });
          setCenterMode("feed");
        } else {
          setNav({ kind: "feed", scope: "all" });
          setCenterMode("feed");
        }
      },
      onSelectPending: () => {
        setNav({ kind: "feed", scope: "pending" });
        setCenterMode("pending");
      },
      onRefresh: () => {
        void onRefreshMesh();
      },
      onOpenConnect,
      onOpenHandoff: () =>
        setHandoffTarget({
          projectId: actionProject?.id ?? null,
          projectName: actionProject?.name ?? null,
        }),
      onNavigateStorage,
      onNavigateWorkbench: () => {
        onNavigateWorkbench?.();
      },
      onUpdatePolicy: handleUpdatePolicy,
      onRepairAgent: ag => void handleRepairAgent(ag),
    });
    return () => {
      agentCommStore.clear();
    };
  }, [
    project,
    actionProject,
    projects,
    selectedAgentId,
    meshSnapshot,
    comm,
    governance,
    storage,
    meshLoading,
    onRefreshMesh,
    onOpenConnect,
    onNavigateStorage,
    onNavigateWorkbench,
    handleUpdatePolicy,
    handleRepairAgent,
  ]);

  const needle = query.trim().toLowerCase();

  const allEvents = comm?.events ?? [];
  const allPending = comm?.pendingNotices ?? [];

  const matchesNeedle = useCallback(
    (parts: (string | null | undefined)[]) =>
      !needle || parts.some(p => (p ?? "").toLowerCase().includes(needle)),
    [needle],
  );

  // Scoped events & pending notices for current selection
  const scopedEvents = useMemo(() => {
    return allEvents
      .filter(ev => {
        if (nav.kind === "agent" && ev.agent !== nav.agent && ev.agent !== "all") return false;
        if (nav.kind === "feed" && nav.scope === "sync" && ev.kind !== "sync_write" && ev.kind !== "agent_reply") {
          return false;
        }
        return matchesNeedle([ev.title, ev.body, ev.agent, ev.projectName, ...ev.contextTags]);
      })
      .slice()
      .reverse();
  }, [allEvents, nav, matchesNeedle]);

  const scopedPending = useMemo(() => {
    return allPending.filter(n => {
      if (nav.kind === "agent" && n.agent !== nav.agent && n.agent !== "all") return false;
      return matchesNeedle([n.title, n.body, n.agent, n.sourceReason, ...n.contextTags]);
    });
  }, [allPending, nav, matchesNeedle]);

  const effectiveCenterMode: CenterMode =
    nav.kind === "feed" && nav.scope === "pending" ? "pending" : centerMode;

  const railMarks: RailMark[] = useMemo(() => {
    const list: RailMark[] = [];
    if (effectiveCenterMode === "feed") {
      for (const ev of scopedEvents) {
        list.push({
          key: `ev:${ev.id}`,
          weight: Math.max(1, Math.min(4, Math.ceil(ev.body.length / 60))),
          flag: ev.kind === "hot_alert" || ev.status === "failed",
          hit: Boolean(needle),
          tip: () => (
            <span className="text-micro">
              {`${ev.title} · ${formatClock(ev.createdAt)}`}
            </span>
          ),
        });
      }
    }
    for (const ntc of scopedPending) {
      list.push({
        key: `ntc:${ntc.id}`,
        weight: 2,
        flag: true,
        hit: Boolean(needle),
        tip: () => <span className="text-micro">{ntc.title}</span>,
      });
    }
    return list;
  }, [effectiveCenterMode, scopedEvents, scopedPending, needle]);

  const jumpToRailKey = useCallback(
    (key: string) => {
      setActiveRailKey(key);
      const container = scrollRef.current;
      if (!container) return;
      const target = container.querySelector<HTMLElement>(`[data-comm-item="${CSS.escape(key)}"]`);
      target?.scrollIntoView({ behavior: full ? "smooth" : "auto", block: "center" });
    },
    [full],
  );

  // Keep PositionRail active mark synced with scroll viewport via root-scoped IntersectionObserver (zero scroll-frame layout reads)
  useEffect(() => {
    const container = scrollRef.current;
    if (!container || railMarks.length < 2 || typeof IntersectionObserver === "undefined") return;
    const visible = new Set<string>();
    const order = new Map<string, number>();
    const items = container.querySelectorAll<HTMLElement>("[data-comm-item]");
    items.forEach((el, idx) => {
      const key = el.dataset.commItem;
      if (key) order.set(key, idx);
    });
    const observer = new IntersectionObserver(
      entries => {
        for (const entry of entries) {
          const key = (entry.target as HTMLElement).dataset.commItem;
          if (!key) continue;
          if (entry.isIntersecting) visible.add(key);
          else visible.delete(key);
        }
        let bestKey: string | null = null;
        let bestIdx = Infinity;
        for (const key of visible) {
          const idx = order.get(key) ?? Infinity;
          if (idx < bestIdx) {
            bestIdx = idx;
            bestKey = key;
          }
        }
        if (bestKey) setActiveRailKey(prev => (prev === bestKey ? prev : bestKey));
      },
      { root: container, rootMargin: "-30% 0px -55% 0px", threshold: 0 },
    );
    items.forEach(el => observer.observe(el));
    return () => observer.disconnect();
  }, [railMarks, effectiveCenterMode, nav]);

  const handleLinkAction = useCallback(
    (link: CommActionLink) => {
      switch (link.target) {
        case "storage":
          onNavigateStorage();
          break;
        case "connect":
          onOpenConnect();
          break;
        case "quota":
          onNavigatePage?.("quota");
          break;
        case "governance":
        case "git":
          onNavigateWorkbench?.();
          break;
        default:
          break;
      }
    },
    [onNavigateStorage, onOpenConnect, onNavigatePage, onNavigateWorkbench],
  );

  const handleSendPendingNotice = useCallback(
    async (ntc: PendingNotice, bodyOverride?: string, deliveryOverride?: DeliveryMode) => {
      if (!bridge?.meshCommSend || sendingNoticeRef.current.has(ntc.id)) return;
      const body = (bodyOverride ?? ntc.body).trim();
      if (!body) {
        toast.show("通知内容不能为空", { tone: "warn" });
        return;
      }
      sendingNoticeRef.current.add(ntc.id);
      setBusyNoticeIds(prev => new Set(prev).add(ntc.id));
      try {
        const delivery = deliveryOverride ?? ntc.suggestedDelivery ?? "inbox";
        const res = await bridge.meshCommSend({
          agent: ntc.agent,
          body,
          delivery,
          projectId: ntc.projectId ?? project?.id ?? null,
          projectName: ntc.projectName ?? project?.name ?? null,
          contextTags: ntc.contextTags,
          pendingNoticeId: ntc.id,
        });
        if (res.ok) {
          onCommUpdated?.(res.comm);
          setEditingNoticeId(prev => (prev === ntc.id ? null : prev));
          toast.show(
            delivery === "cli_trigger"
              ? "已触发命令行并记录回执"
              : "已写入留言信箱，对方下次读取时自动接收",
          );
        } else {
          toast.show(
            res.error === "CLI_DISPATCH_UNAVAILABLE"
              ? "当前通道不支持命令行直发，请改用留言信箱"
              : "发送失败，请重试",
            { tone: "warn" },
          );
        }
      } catch {
        toast.show("发送通知异常，请重试", { tone: "warn" });
      } finally {
        sendingNoticeRef.current.delete(ntc.id);
        setBusyNoticeIds(prev => {
          const next = new Set(prev);
          next.delete(ntc.id);
          return next;
        });
      }
    },
    [bridge, project?.id, project?.name, onCommUpdated],
  );

  const handleDismissPendingNotice = useCallback(
    async (ntc: PendingNotice) => {
      if (!bridge?.meshCommDismissNotice || sendingNoticeRef.current.has(ntc.id)) return;
      sendingNoticeRef.current.add(ntc.id);
      setBusyNoticeIds(prev => new Set(prev).add(ntc.id));
      try {
        const res = await bridge.meshCommDismissNotice(ntc.id, project?.id ?? null);
        if (res.ok) {
          onCommUpdated?.(res.comm);
          setEditingNoticeId(prev => (prev === ntc.id ? null : prev));
          toast.show("已忽略该待确认通知");
        } else {
          toast.show("忽略通知失败，请重试", { tone: "warn" });
        }
      } catch {
        toast.show("忽略通知异常，请重试", { tone: "warn" });
      } finally {
        sendingNoticeRef.current.delete(ntc.id);
        setBusyNoticeIds(prev => {
          const next = new Set(prev);
          next.delete(ntc.id);
          return next;
        });
      }
    },
    [bridge, project?.id, onCommUpdated],
  );

  const handleSendManualDock = useCallback(async () => {
    if (!bridge?.meshCommSend || !targetNoticeAgent || dockSendingRef.current) return;
    const text = dockText.trim();
    if (!text) {
      toast.show("请先输入通知内容", { tone: "warn" });
      return;
    }
    dockSendingRef.current = true;
    setDockSending(true);
    try {
      const res = await bridge.meshCommSend({
        agent: targetNoticeAgent.agent,
        body: text,
        delivery: dockDelivery,
        projectId: project?.id ?? null,
        projectName: project?.name ?? null,
        contextTags: dockTags,
      });
      if (res.ok) {
        onCommUpdated?.(res.comm);
        setDockText("");
        setDockOpen(false);
        toast.show(
          dockDelivery === "cli_trigger"
            ? `已向 ${targetNoticeAgent.label} 发起只读命令行触发`
            : `已将通知放入 ${targetNoticeAgent.label} 留言信箱`,
        );
      } else {
        toast.show(
          res.error === "CLI_DISPATCH_BUSY"
            ? "该命令行通道正在执行上一条指令，请稍候"
            : res.error === "CLI_DISPATCH_UNAVAILABLE"
              ? "未检测到该工具本机命令行，已建议改用留言信箱"
              : "发送未完成，请重试",
          { tone: "warn" },
        );
      }
    } catch {
      toast.show("发送手动通知异常，请重试", { tone: "warn" });
    } finally {
      dockSendingRef.current = false;
      setDockSending(false);
    }
  }, [bridge, targetNoticeAgent, dockText, dockDelivery, project?.id, project?.name, dockTags, onCommUpdated]);

  const handleAckAll = useCallback(async () => {
    if (!bridge?.meshCommAckAll) return;
    try {
      const res = await bridge.meshCommAckAll({
        agent: selectedAgentId,
        projectId: project?.id ?? null,
      });
      if (res.ok) {
        onCommUpdated?.(res.comm);
        toast.show(res.updated > 0 ? `已将 ${res.updated} 条通知标为已读` : "当前没有未读通知");
      } else {
        toast.show("标记已读失败，请重试", { tone: "warn" });
      }
    } catch {
      toast.show("标记已读异常，请重试", { tone: "warn" });
    }
  }, [bridge, selectedAgentId, project?.id, onCommUpdated]);

  const channelTodayCount = selectedAgentId
    ? (comm?.stats.perAgentToday?.[selectedAgentId] ?? 0)
    : (comm?.stats.totalToday ?? 0);

  const allSyncCount = useMemo(
    () => allEvents.filter(ev => ev.kind === "sync_write" || ev.kind === "agent_reply").length,
    [allEvents],
  );

  const scopeLabel = project ? project.name : "全部项目";

  const headerTitle =
    nav.kind === "agent"
      ? (selectedAgentObj?.label ?? nav.agent)
      : nav.scope === "pending"
        ? "待确认通知"
        : nav.scope === "sync"
          ? "同步记录"
          : "全部通道动态";

  const headerSub =
    channelTodayCount > 0
      ? `${scopeLabel} · 今日 ${channelTodayCount} 次`
      : scopedEvents.length > 0
        ? `${scopeLabel} · 共 ${scopedEvents.length} 条记录`
        : `${scopeLabel} · 今日 0 次`;

  const toggleDockTag = (tag: string) => {
    setDockTags(prev => (prev.includes(tag) ? prev.filter(t => t !== tag) : [...prev, tag]));
  };

  const renderChannelRow = (ag: AgentMcpStatus) => {
    const selected = nav.kind === "agent" && nav.agent === ag.agent;
    const status = channelDisplayStatus(ag, comm?.stats.lastActiveAt?.[ag.agent], hasScopedProject);
    const eligible = isAgentEligibleForScope(ag, hasScopedProject);
    return (
      <SideRow
        key={ag.agent}
        level={0}
        selected={selected}
        onClick={() => {
          setNav({ kind: "agent", agent: ag.agent });
          setCenterMode("feed");
        }}
        lead={<AgentMark agent={ag.agent} variant="icon" size={16} />}
        tail={
          status.label ? (
            <span className="pj-comm-tree-status" data-tone={status.tone}>
              {status.dot ? <span className="pj-comm-tree-dot" aria-hidden="true" /> : null}
              <span>{status.label}</span>
            </span>
          ) : undefined
        }
        title={ag.note || ag.label}
      >
        <Marquee
          text={ag.label}
          className={
            "block truncate " +
            (eligible && (ag.mcpConnected || ag.installed) ? "text-foreground" : "text-muted-foreground")
          }
        />
      </SideRow>
    );
  };

  return (
    <div className="pj-comm-stage" data-agent-comm-board>
      {/* Left Floating Card: Flat Thin-Line Tree Address Book (100% @ui/kit SideRow + Button) */}
      <aside className="pj-comm-nav-card" aria-label="通道导航" data-comm-nav>
        <div className="pj-comm-nav-scroll">
          <div className="pj-comm-nav-group">
            <SideRow
              selected={nav.kind === "feed" && nav.scope === "all"}
              onClick={() => {
                setNav({ kind: "feed", scope: "all" });
                setCenterMode("feed");
              }}
              lead={<IconCircleDot size={14} className="text-muted-foreground" aria-hidden="true" />}
              tail={String(allEvents.length)}
            >
              {"全部"}
            </SideRow>
            <SideRow
              selected={nav.kind === "feed" && nav.scope === "pending"}
              onClick={() => {
                setNav({ kind: "feed", scope: "pending" });
                setCenterMode("pending");
              }}
              lead={<IconAlertTriangle size={14} className="text-muted-foreground" aria-hidden="true" />}
              tail={
                <span className={allPending.length > 0 ? "font-semibold text-warn-text" : undefined}>
                  {allPending.length}
                </span>
              }
            >
              {"待确认"}
            </SideRow>
            <SideRow
              selected={nav.kind === "feed" && nav.scope === "sync"}
              onClick={() => {
                setNav({ kind: "feed", scope: "sync" });
                setCenterMode("feed");
              }}
              lead={<IconRefresh size={14} className="text-muted-foreground" aria-hidden="true" />}
              tail={String(allSyncCount)}
            >
              {"同步记录"}
            </SideRow>
          </div>

          <div className="pj-comm-nav-group">
            <div className="pj-comm-nav-heading">{"命令行"}</div>
            <div className="pj-comm-tree-branch">
              {visibleCli.map(renderChannelRow)}
              {cliChannels.length > baseCliCount ? (
                <Button
                  variant="ghost"
                  size="compact"
                  className="pj-comm-tree-more"
                  onClick={() => setShowAllCli(v => !v)}
                >
                  {showAllCli ? "收起" : `更多 (${cliChannels.length - baseCliCount})`}
                </Button>
              ) : null}
            </div>
          </div>

          <div className="pj-comm-nav-group">
            <div className="pj-comm-nav-heading">{"编辑器"}</div>
            <div className="pj-comm-tree-branch">
              {visibleEditor.map(renderChannelRow)}
              {editorChannels.length > baseEditorCount ? (
                <Button
                  variant="ghost"
                  size="compact"
                  className="pj-comm-tree-more"
                  onClick={() => setShowAllEditor(v => !v)}
                >
                  {showAllEditor ? "收起" : `更多 (${editorChannels.length - baseEditorCount})`}
                </Button>
              ) : null}
            </div>
          </div>
        </div>

        <footer className="pj-comm-nav-foot">
          <span className="inline-flex items-center gap-1.5 text-caption text-muted-foreground tabular-nums">
            <span
              className="pj-comm-tree-dot"
              data-tone={connectedAgents.length > 0 ? "ok" : "muted"}
              aria-hidden="true"
            />
            <span>{`已连 ${connectedAgents.length} 个`}</span>
          </span>
          <Button variant="ghost" size="compact" onClick={onOpenConnect}>
            {"管理 ›"}
          </Button>
        </footer>
      </aside>

      {/* Center Floating Card: Unified Communication Stream + Rail + Flex-Flow Bottom Morph Dock */}
      <section className="pj-comm-main-card" aria-label="Agent 互联主视图" data-comm-main>
        <header className="pj-comm-main-head">
          <div className="flex min-w-0 items-center gap-3">
            <div className="pj-comm-avatar-badge" aria-hidden="true">
              {selectedAgentObj ? (
                <AgentMark agent={selectedAgentObj.agent} variant="icon" size={20} />
              ) : (
                <IconSparkles size={18} className="text-foreground" />
              )}
            </div>
            <div className="flex min-w-0 flex-col">
              <h2 className="truncate text-subtitle font-semibold text-foreground">{headerTitle}</h2>
              <span className="truncate text-micro text-muted-foreground tabular-nums">{headerSub}</span>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-2">
            <Segmented<CenterMode>
              size="compact"
              value={effectiveCenterMode}
              onChange={next => {
                if (nav.kind === "feed" && nav.scope === "pending" && next !== "pending") {
                  setNav({ kind: "feed", scope: "all" });
                }
                setCenterMode(next);
              }}
              aria-label="主区视图切换"
              items={[
                { value: "feed", label: "动态" },
                {
                  value: "pending",
                  label: "待确认",
                  count: scopedPending.length > 0 ? scopedPending.length : undefined,
                  countTone: scopedPending.length > 0 ? "warn" : undefined,
                },
              ]}
            />

            <Menu
              align="end"
              trigger={
                <IconButton icon={IconDots} label="更多操作" size="compact" onClick={() => {}} />
              }
              items={[
                { label: "全部标为已读", onSelect: () => void handleAckAll() },
                {
                  label: "生成交接包",
                  onSelect: () =>
                    setHandoffTarget({
                      projectId: actionProject?.id ?? null,
                      projectName: actionProject?.name ?? null,
                    }),
                },
                { label: "连接管理", onSelect: onOpenConnect },
              ]}
            />
          </div>
        </header>

        {/* Body */}
        <div className="pj-comm-stream-shell">
            <div className="pj-comm-stream-row">
              <div
                ref={scrollRef}
                className="pj-comm-stream"
              >
                <Appear
                  from="up"
                  key={`${nav.kind}:${nav.kind === "agent" ? nav.agent : nav.scope}:${effectiveCenterMode}`}
                  className="pj-comm-stream-inner"
                >
                  {effectiveCenterMode === "feed"
                    ? scopedEvents.map((ev, evIdx) => {
                        const dayLabel = formatDayDivider(ev.createdAt);
                        const prevDayLabel = evIdx > 0 ? formatDayDivider(scopedEvents[evIdx - 1]?.createdAt) : "";
                        const dayHeader =
                          dayLabel && dayLabel !== prevDayLabel ? (
                            <div className="pj-comm-day-label">{dayLabel}</div>
                          ) : null;
                        const railKey = `ev:${ev.id}`;
                        const agentLabel =
                          agents.find(a => a.agent === ev.agent)?.label ?? ev.agent;
                        const showAgentTarget = nav.kind !== "agent" && ev.agent !== "all";

                        // 1. Quiet aggregated read record
                        if (ev.kind === "read_info" && ev.direction === "read_aggregate") {
                          return (
                            <div key={ev.id} className="contents">
                              {dayHeader}
                              <div className="pj-comm-read-row" data-comm-item={railKey}>
                                <LazyJsonDisclosure
                                  payload={ev.wireDetail ?? { agent: ev.agent, calls: ev.callCount }}
                                  summary={
                                    <span className="flex min-w-0 flex-1 items-center justify-between gap-3">
                                      <span className="flex min-w-0 items-center gap-2.5">
                                        <span className="pj-comm-soft-tag">{"读取信息"}</span>
                                        <span className="truncate text-caption text-muted-foreground">
                                          {ev.body}
                                        </span>
                                      </span>
                                      <span className="shrink-0 text-micro text-muted-foreground tabular-nums">
                                        {`${ev.callCount} 次调用`}
                                      </span>
                                    </span>
                                  }
                                />
                              </div>
                            </div>
                          );
                        }

                        // 2. Outbound Helm reminder / manual notice (right-aligned soft card, zero border)
                        if (ev.direction === "helm_to_agent" || ev.direction === "manual_notice") {
                          const senderLabel =
                            ev.direction === "manual_notice" ? "手动通知" : "Helm 自动提醒";
                          return (
                            <div key={ev.id} className="contents">
                              {dayHeader}
                              <div className="pj-comm-outbound" data-comm-item={railKey}>
                                <div className="pj-comm-outbound-meta tabular-nums">
                                  <span>{showAgentTarget ? `${senderLabel} → ${agentLabel}` : senderLabel}</span>
                                  <span>{formatClock(ev.createdAt)}</span>
                                </div>
                                <div className="pj-comm-outbound-bubble">
                                  <p className="whitespace-pre-wrap text-body leading-relaxed text-foreground">
                                    {ev.body}
                                  </p>
                                </div>
                                <div className="pj-comm-outbound-foot">
                                  <LazyJsonDisclosure
                                    payload={
                                      ev.wireDetail ?? {
                                        delivery: ev.delivery,
                                        status: ev.status,
                                        contextTags: ev.contextTags,
                                      }
                                    }
                                    summary={
                                      <span className="text-micro text-muted-foreground tabular-nums">
                                        {`${ev.status === "read" ? "已读" : "已投递"}${ev.delivery === "cli_trigger" ? " · 命令行" : ""} · 详情`}
                                      </span>
                                    }
                                  />
                                </div>
                              </div>
                            </div>
                          );
                        }

                        // 3. Inbound Agent report / reply (borderless prose directly on card surface)
                        return (
                          <div key={ev.id} className="contents">
                            {dayHeader}
                            <article className="pj-comm-inbound" data-comm-item={railKey}>
                              <div className="pj-comm-inbound-head">
                                <span className="text-caption font-semibold text-foreground">{agentLabel}</span>
                                <span className="text-micro text-muted-foreground tabular-nums">
                                  {formatClock(ev.createdAt)}
                                </span>
                              </div>
                              <p className="whitespace-pre-wrap text-body leading-relaxed text-foreground">
                                {ev.body}
                              </p>
                              {ev.links.length > 0 ? (
                                <div className="pj-comm-links">
                                  {ev.links.map((lk, idx) => (
                                    <div key={`${ev.id}-lk-${idx}`} className="pj-comm-link-row">
                                      <span className="flex min-w-0 items-baseline gap-2.5">
                                        <span className="shrink-0 text-caption font-medium text-foreground">
                                          {lk.target === "governance"
                                            ? "路径护栏提醒"
                                            : lk.target === "storage"
                                              ? "过期构建产物"
                                              : "关联项目项"}
                                        </span>
                                        {lk.detail ? (
                                          <span className="truncate text-caption text-muted-foreground">
                                            {lk.detail}
                                          </span>
                                        ) : null}
                                      </span>
                                      <Button
                                        variant="ghost"
                                        size="compact"
                                        onClick={() => handleLinkAction(lk)}
                                      >
                                        {`${lk.label} ›`}
                                      </Button>
                                    </div>
                                  ))}
                                </div>
                              ) : null}
                              {ev.wireDetail ? (
                                <div className="pj-comm-detail-wrap">
                                  <LazyJsonDisclosure
                                    payload={ev.wireDetail}
                                    summary={
                                      <span className="text-micro text-muted-foreground tabular-nums">
                                        {`调用详情 · ${ev.callCount} 次${ev.durationMs ? ` · ${ev.durationMs}ms` : ""}`}
                                      </span>
                                    }
                                  />
                                </div>
                              ) : null}
                            </article>
                          </div>
                        );
                      })
                    : null}

                  {/* Pending Notices — ZERO outer box, ZERO hard top divider, sits directly on card paper */}
                  <PresenceList>
                    {scopedPending.map(ntc => {
                      const isEditing = editingNoticeId === ntc.id;
                      const busy = busyNoticeIds.has(ntc.id);
                      const ntcAgentObj = agents.find(a => a.agent === ntc.agent);
                      const ntcCanCli = Boolean(ntcAgentObj?.cliAvailable);
                      const attachSummary = [
                        ...ntc.contextTags,
                        (isEditing ? editingNoticeDelivery : ntc.suggestedDelivery) === "cli_trigger"
                          ? "命令行触发"
                          : "留言信箱",
                      ].join(" · ");

                      return (
                        <PresenceItem
                          key={ntc.id}
                          itemKey={ntc.id}
                          className="pj-comm-pending"
                          attributes={{
                            "data-comm-item": `ntc:${ntc.id}`,
                            "data-pending-notice": ntc.id,
                          }}
                        >
                          <div className="pj-comm-pending-head">
                            <span className="inline-flex min-w-0 items-center gap-2">
                              <span className="pj-comm-pending-dot" aria-hidden="true" />
                              <span className="truncate text-caption font-semibold text-foreground">
                                {ntc.title}
                              </span>
                            </span>
                            <span className="shrink-0 text-micro text-muted-foreground tabular-nums">
                              {formatShortAge(ntc.updatedAt) || "刚刚"}
                            </span>
                          </div>

                          {isEditing ? (
                            <div className="flex flex-col gap-2">
                              <TextArea
                                label="编辑待确认通知内容"
                                labelHidden
                                appearance="soft"
                                rows={3}
                                fullWidth
                                autoFocus
                                value={editingNoticeBody}
                                onChange={setEditingNoticeBody}
                                onKeyDown={e => {
                                  if (isComposing(e)) return;
                                  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                                    e.preventDefault();
                                    void handleSendPendingNotice(ntc, editingNoticeBody, editingNoticeDelivery);
                                  } else if (e.key === "Escape") {
                                    e.preventDefault();
                                    setEditingNoticeId(null);
                                  }
                                }}
                              />
                              <div className="flex flex-wrap items-center justify-between gap-2">
                                <div className="flex flex-wrap items-center gap-2">
                                  <span className="text-micro text-muted-foreground">
                                    {`附带：${ntc.contextTags.join(" · ") || "当前项目"}`}
                                  </span>
                                  {ntcCanCli ? (
                                    <Segmented<DeliveryMode>
                                      size="compact"
                                      value={editingNoticeDelivery}
                                      onChange={setEditingNoticeDelivery}
                                      aria-label="选择通知送达方式"
                                      items={[
                                        { value: "inbox", label: "留言信箱" },
                                        { value: "cli_trigger", label: "命令行触发" },
                                      ]}
                                    />
                                  ) : null}
                                </div>
                                <div className="flex shrink-0 items-center gap-1.5">
                                  <Button
                                    variant="ghost"
                                    size="compact"
                                    disabled={busy}
                                    onClick={() => void handleDismissPendingNotice(ntc)}
                                  >
                                    {"忽略"}
                                  </Button>
                                  <Button
                                    variant="ghost"
                                    size="compact"
                                    disabled={busy}
                                    onClick={() => setEditingNoticeId(null)}
                                  >
                                    {"取消编辑"}
                                  </Button>
                                  <Button
                                    variant="primary"
                                    size="compact"
                                    loading={busy}
                                    onClick={() =>
                                      void handleSendPendingNotice(
                                        ntc,
                                        editingNoticeBody,
                                        editingNoticeDelivery,
                                      )
                                    }
                                  >
                                    {"发送"}
                                  </Button>
                                </div>
                              </div>
                            </div>
                          ) : (
                            <>
                              <p className="whitespace-pre-wrap text-body leading-relaxed text-foreground">
                                {ntc.body}
                              </p>
                              <div className="pj-comm-pending-foot">
                                <span className="truncate text-micro text-muted-foreground">
                                  {`附带：${attachSummary}`}
                                </span>
                                <div className="flex shrink-0 items-center gap-1.5">
                                  <Button
                                    variant="ghost"
                                    size="compact"
                                    disabled={busy}
                                    onClick={() => void handleDismissPendingNotice(ntc)}
                                  >
                                    {"忽略"}
                                  </Button>
                                  <Button
                                    variant="ghost"
                                    size="compact"
                                    disabled={busy}
                                    onClick={() => {
                                      setDockOpen(false);
                                      setEditingNoticeId(ntc.id);
                                      setEditingNoticeBody(ntc.body);
                                      setEditingNoticeDelivery(ntc.suggestedDelivery ?? "inbox");
                                    }}
                                  >
                                    {"修改"}
                                  </Button>
                                  <Button
                                    variant="primary"
                                    size="compact"
                                    loading={busy}
                                    onClick={() => void handleSendPendingNotice(ntc)}
                                  >
                                    {"发送"}
                                  </Button>
                                </div>
                              </div>
                            </>
                          )}
                        </PresenceItem>
                      );
                    })}
                  </PresenceList>

                  {((effectiveCenterMode === "feed" && scopedEvents.length === 0 && scopedPending.length === 0) ||
                    (effectiveCenterMode === "pending" && scopedPending.length === 0)) ? (
                    <div className="py-12">
                      <EmptyState
                        message={
                          effectiveCenterMode === "pending"
                            ? "当前没有待确认的通知。"
                            : connectedAgents.length === 0
                              ? "还没有已连接的 Agent 通道，先接入后即可自动同步动态。"
                              : needle
                                ? "没有匹配的互联记录。"
                                : "当前通道暂无新的互联动态。"
                        }
                        action={
                          connectedAgents.length === 0 ? (
                            <Button variant="primary" size="compact" leadingIcon={IconPlugConnected} onClick={onOpenConnect}>
                              {"连接 Agent"}
                            </Button>
                          ) : null
                        }
                      />
                    </div>
                  ) : null}
                </Appear>
              </div>

              {/* Right-edge genuine @ui/kit PositionRail */}
              {railMarks.length >= 2 ? (
                <div className="pj-comm-rail-wrap">
                  <PositionRail
                    marks={railMarks}
                    active={activeRailKey}
                    onPick={jumpToRailKey}
                    aria-label="互联动态快速定位"
                  />
                </div>
              ) : null}
            </div>

            {/* Bottom Flex-Flow Spatial-Continuity Dock (ZERO occlusion, ZERO layout padding transitions, 100% @ui/kit) */}
            <div
              className="pj-comm-dock"
              data-comm-dock
              data-open={dockOpen && editingNoticeId === null ? "true" : "false"}
              hidden={editingNoticeId !== null}
            >
              <DockMorph
                open={dockOpen}
                hidden={editingNoticeId !== null}
                onDismiss={() => setDockOpen(false)}
                dismissDisabled={dockSending}
                collapsedClassName="flex justify-center"
                expandedClassName="pj-comm-dock-card"
                expandedLabel={`手动通知 ${targetNoticeAgent?.label ?? "Agent"}`}
                collapsed={
                  <Button
                    variant="secondary"
                    size="compact"
                    leadingIcon={IconSend}
                    className="pj-comm-dock-pill"
                    onClick={() => setDockOpen(true)}
                  >
                    {`手动通知 ${targetNoticeAgent?.label ?? "Agent"}`}
                  </Button>
                }
                expanded={
                  <>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex min-w-0 flex-wrap items-center gap-2.5">
                        <span className="shrink-0 text-caption font-semibold text-foreground">
                          {`通知 ${targetNoticeAgent?.label ?? "Agent"}`}
                        </span>
                        {targetCanCliTrigger ? (
                          <Segmented<DeliveryMode>
                            size="compact"
                            value={dockDelivery}
                            onChange={setDockDelivery}
                            aria-label="选择通知送达方式"
                            items={[
                              { value: "inbox", label: "留言信箱 · 不耗额度" },
                              { value: "cli_trigger", label: "命令行触发 · 耗额度" },
                            ]}
                          />
                        ) : (
                          <span className="inline-flex flex-wrap items-center gap-2">
                            <span className="pj-comm-delivery-pill">{"留言信箱 · 不耗额度"}</span>
                            <span className="text-micro text-muted-foreground">
                              {targetNoticeAgent?.channelKind === "editor"
                                ? "编辑器仅支持留言同步"
                                : "未检测到本机命令行"}
                            </span>
                          </span>
                        )}
                      </div>
                      <IconButton
                        icon={IconChevronDown}
                        label="收起手动通知"
                        size="compact"
                        onClick={() => setDockOpen(false)}
                      />
                    </div>

                    <TextArea
                      label="手动通知内容"
                      labelHidden
                      appearance="soft"
                      rows={3}
                      fullWidth
                      autoFocus
                      value={dockText}
                      onChange={setDockText}
                      placeholder="输入要通知对方的复核要点或提醒（只读协作，处理前先征求确认）…"
                      onKeyDown={e => {
                        if (isComposing(e)) return;
                        if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                          e.preventDefault();
                          void handleSendManualDock();
                        } else if (e.key === "Escape") {
                          e.preventDefault();
                          setDockOpen(false);
                        }
                      }}
                    />

                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex flex-wrap items-center gap-1.5">
                        {CONTEXT_TAG_OPTIONS.map(tag => {
                          const picked = dockTags.includes(tag);
                          return (
                            <Button
                              key={tag}
                              variant={picked ? "secondary" : "ghost"}
                              size="compact"
                              leadingIcon={picked ? IconCheck : IconPlus}
                              aria-pressed={picked}
                              onClick={() => toggleDockTag(tag)}
                            >
                              {tag}
                            </Button>
                          );
                        })}
                      </div>
                      <div className="flex shrink-0 items-center gap-1.5">
                        <Button
                          variant="ghost"
                          size="compact"
                          disabled={dockSending}
                          onClick={() => setDockOpen(false)}
                        >
                          {"取消"}
                        </Button>
                        <Button
                          variant="primary"
                          size="compact"
                          loading={dockSending}
                          disabled={!dockText.trim() || !targetNoticeAgent}
                          onClick={() => void handleSendManualDock()}
                        >
                          {"发送"}
                        </Button>
                      </div>
                    </div>
                  </>
                }
              />
            </div>
          </div>
      </section>

      <SessionBloatSheet
        open={Boolean(bloatSessionKey)}
        onOpenChange={open => {
          if (!open) setBloatSessionKey(null);
        }}
        sessionKey={bloatSessionKey}
        onStartHandoff={(sk, title) =>
          setHandoffTarget({
            projectId: actionProject?.id ?? null,
            projectName: actionProject?.name ?? null,
            sessionKey: sk,
            sessionTitle: title,
          })
        }
      />

      <HandoffBundleSheet
        open={Boolean(handoffTarget)}
        onOpenChange={open => {
          if (!open) setHandoffTarget(null);
        }}
        projectId={handoffTarget?.projectId ?? actionProject?.id ?? null}
        projectName={handoffTarget?.projectName ?? actionProject?.name ?? null}
        worktreeId={handoffTarget?.worktreeId ?? null}
        sessionKey={handoffTarget?.sessionKey ?? null}
        sessionTitle={handoffTarget?.sessionTitle ?? null}
      />
    </div>
  );
}
