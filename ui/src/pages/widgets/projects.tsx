import { useMemo } from "react";
import { IconArrowUpRight } from "@tabler/icons-react";
import {
  AgentMark,
  IconButton,
  WidgetDetails,
  WidgetFigure,
  WidgetPill,
  WidgetRankBars,
  WidgetShares,
  WidgetTileGrid,
  widgetTone,
  type ChartTone,
  type DetailRow,
} from "@ui/kit";
import { showView } from "@ui/data";
import { projectNavigation } from "@ui/data/project-host";
import { useWidgetMesh, useWidgetStorage } from "@ui/data/widget-data";
import { type WidgetProps, frame, percent } from "./shared";

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let index = 0;
  while (value >= 1024 && index < units.length - 1) {
    value /= 1024;
    index++;
  }
  return (value >= 100 ? Math.round(value) : value >= 10 ? value.toFixed(1) : value.toFixed(2)) + " " + units[index];
}

function Empty({ text }: { text: string }) {
  return <p className="text-caption text-muted-foreground" data-widget-empty>{text}</p>;
}

const openProjects = () => showView("projects");
const openCommBoard = () => {
  window.__helmPendingOpenBoard = true;
  showView("projects");
  requestAnimationFrame(() => {
    window.dispatchEvent(new Event("projects-open-board"));
  });
};

function formatShortAge(iso?: string | null): string {
  if (!iso) return "";
  const mins = Math.floor((Date.now() - Date.parse(iso)) / 60_000);
  if (!Number.isFinite(mins) || mins < 1) return "刚刚";
  if (mins < 60) return `${mins}分前`;
  if (mins < 1440) return `${Math.floor(mins / 60)}时前`;
  return new Date(iso).toLocaleDateString(undefined, { month: "numeric", day: "numeric" });
}

/** Agent 互联: live dual-channel MCP status, today's calls, pending notices, and active agents. */
export function ProjectsComm({ config }: WidgetProps) {
  const { mesh, loading, error, available } = useWidgetMesh();
  const openBtn = <IconButton icon={IconArrowUpRight} size="compact" label="打开 Agent 互联看板" onClick={openCommBoard} />;

  const summary = useMemo(() => {
    const agents = (mesh?.agents ?? []).filter(a => a.scope !== "project");
    const connected = agents.filter(
      a => a.mcpConnected && a.health !== "stale_path" && a.health !== "shadow_config",
    );
    const broken = agents.filter(
      a => a.health === "stale_path" || a.health === "shadow_config",
    );
    const stats = mesh?.comm?.stats;
    return {
      eligibleCount: agents.length,
      connected,
      broken,
      totalToday: stats?.totalToday ?? 0,
      syncWritesToday: stats?.syncWritesToday ?? 0,
      pendingCount: stats?.pendingCount ?? (mesh?.comm?.pendingNotices?.length ?? 0),
      perAgentToday: stats?.perAgentToday ?? {},
      lastActiveAt: stats?.lastActiveAt ?? {},
    };
  }, [mesh]);

  if (!available) {
    return frame(config, { title: "Agent 互联", meta: openBtn }, <Empty text="桌面端运行后展示本机 Agent 互联状态" />);
  }
  if (!mesh) {
    return frame(
      config,
      { title: "Agent 互联", meta: openBtn },
      <Empty text={loading ? "正在读取通道状态…" : error ? "暂时无法读取互联状态" : "还没有连接任何 Agent"} />,
    );
  }

  const tiles = [
    {
      key: "connected",
      label: "已连通道",
      value: String(summary.connected.length),
      unit: `/${summary.eligibleCount}`,
      tone: widgetTone(config.color, 0, "antigravity"),
    },
    {
      key: "today",
      label: "今日互联",
      value: String(summary.totalToday),
      unit: "次",
      tone: widgetTone(config.color, 1, "codex"),
    },
    {
      key: "writes",
      label: "同步写入",
      value: String(summary.syncWritesToday),
      unit: "次",
      tone: widgetTone(config.color, 2, "claude"),
    },
    {
      key: "pending",
      label: "待确认",
      value: String(summary.pendingCount),
      unit: "项",
      tone: "warn" as ChartTone,
      warn: summary.pendingCount > 0,
    },
  ];

  const rows: DetailRow[] = [...summary.connected, ...summary.broken]
    .slice(0, config.size === "l" ? 5 : 3)
    .map(ag => {
      const broken = ag.health === "stale_path" || ag.health === "shadow_config";
      const count = summary.perAgentToday[ag.agent] ?? 0;
      const age = formatShortAge(summary.lastActiveAt[ag.agent]);
      return {
        key: ag.agent,
        lead: <AgentMark agent={ag.agent} variant="icon" size={16} />,
        name: ag.label,
        tone: broken ? "warn" : undefined,
        value: broken ? "路径异常" : count > 0 ? `今日 ${count} 次` : "已就绪",
        share: !broken && age ? age : undefined,
      };
    });

  return frame(
    config,
    {
      title: "Agent 互联",
      sub: summary.connected.length > 0 ? `${summary.connected.length} 个通道在线` : "未连接通道",
      meta: summary.pendingCount > 0
        ? <WidgetPill tone="warn">{summary.pendingCount} 待确认</WidgetPill>
        : summary.broken.length > 0
          ? <WidgetPill tone="warn">{summary.broken.length} 异常</WidgetPill>
          : openBtn,
    },
    config.size === "s" ? (
      <WidgetTileGrid tiles={tiles.slice(0, 2)} aria-label="Agent 互联概要" />
    ) : (
      <>
        <WidgetTileGrid tiles={tiles} aria-label="Agent 互联四项指标" />
        {rows.length ? (
          <WidgetDetails rows={rows} aria-label="在线通道列表" />
        ) : (
          <Empty text="前往看板「连接管理」接入 Codex、Antigravity 或 Cursor" />
        )}
      </>
    ),
  );
}

/** 产物与缓存: cross-project stale cold cache & reclaimable build directory breakdown. */
export function ProjectsStorage({ config }: WidgetProps) {
  const { report, loading, error, available } = useWidgetStorage();
  const openStorage = () => {
    projectNavigation.setTab("storage");
    openProjects();
  };
  const openBtn = <IconButton icon={IconArrowUpRight} size="compact" label="打开全机空间清理" onClick={openStorage} />;

  const view = useMemo(() => {
    if (!report) return null;
    const byCat = { build: 0, deps: 0, output: 0, cache: 0 };
    for (const g of report.groups) {
      for (const a of g.artifacts) {
        if (a.category in byCat) byCat[a.category] += a.sizeBytes;
      }
    }
    const groupsSorted = [...report.groups]
      .filter(g => g.totalBytes > 0)
      .sort((a, b) => b.reclaimableBytes - a.reclaimableBytes || b.totalBytes - a.totalBytes);
    const maxBytes = groupsSorted[0]?.totalBytes || report.totalBytes || 1;
    return { byCat, groupsSorted, maxBytes };
  }, [report]);

  if (!available) {
    return frame(config, { title: "产物与缓存", meta: openBtn }, <Empty text="桌面端运行后可扫描全机项目构建产物与冷缓存" />);
  }
  if (!report || !view) {
    return frame(
      config,
      { title: "产物与缓存", meta: openBtn },
      <Empty text={loading ? "正在扫描全机构建目录…" : error ? "扫描构建目录失败，稍后自动重试" : "暂无构建产物占用记录"} />,
    );
  }

  const segments = [
    { key: "build", value: view.byCat.build, tone: widgetTone(config.color, 0, "claude"), label: "构建产物 " + formatBytes(view.byCat.build) },
    { key: "deps", value: view.byCat.deps, tone: widgetTone(config.color, 1, "codex"), label: "依赖目录 " + formatBytes(view.byCat.deps) },
    { key: "output", value: view.byCat.output, tone: widgetTone(config.color, 2, "antigravity"), label: "输出包 " + formatBytes(view.byCat.output) },
    { key: "cache", value: view.byCat.cache, tone: widgetTone(config.color, 3, "cursor"), label: "本地缓存 " + formatBytes(view.byCat.cache) },
  ];

  const rankItems = view.groupsSorted.slice(0, config.size === "l" ? 5 : 3).map((group, idx) => ({
    key: group.projectId + ":" + group.worktreeId,
    name: group.projectName + (group.isMain ? "" : " · " + group.worktreeName),
    value: formatBytes(group.reclaimableBytes || group.totalBytes),
    share: percent(group.totalBytes, report.totalBytes),
    fraction: group.totalBytes / view.maxBytes,
    tone: widgetTone(config.color, idx, idx === 0 ? "claude" : "codex"),
  }));

  const staleBytes = report.staleBuildBytes ?? 0;

  return frame(
    config,
    {
      title: "产物与缓存",
      sub: staleBytes > 0
        ? `${report.scannedProjects} 个项目 · 7天冷缓存 ${formatBytes(staleBytes)}`
        : `${report.scannedProjects} 个项目`,
      meta: report.reclaimableBytes > 0 ? <WidgetPill tone="warn">可清理 {formatBytes(report.reclaimableBytes)}</WidgetPill> : openBtn,
    },
    config.size === "s" ? (
      <>
        <WidgetFigure size="md" value={formatBytes(report.totalBytes)} after="构建占用" />
        <WidgetShares segments={segments} aria-label="构建产物分类占比" />
      </>
    ) : (
      <>
        <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
          <WidgetFigure size="md" value={formatBytes(report.totalBytes)} after="全机总占用" />
          <span className="shrink-0 whitespace-nowrap text-caption text-muted-foreground tabular-nums">占用中 {formatBytes(report.inUseBytes)}</span>
        </div>
        <WidgetShares tall segments={segments} aria-label="构建产物分类占比" />
        {rankItems.length ? <WidgetRankBars items={rankItems} aria-label="各项目产物空间占用" /> : null}
      </>
    ),
  );
}
