import { useMemo, useState } from "react";
import {
  Button,
  Figure,
  LineChart,
  Segmented,
  StackBar,
  Switch,
  TabPanel,
  formatBytes,
  type ChartTone,
} from "@ui/kit";
import { useAgentCommSummary } from "@ui/data";
import { useWidgetQuota } from "@ui/data/widget-data";

type CommSummaryTab = "overview" | "links" | "rules";

function formatShortAge(iso?: string | null): string {
  if (!iso) return "";
  const diffMin = Math.floor((Date.now() - Date.parse(iso)) / 60_000);
  if (!Number.isFinite(diffMin) || diffMin < 1) return "刚刚";
  if (diffMin < 60) return `${diffMin} 分钟前`;
  if (diffMin < 1440) return `${Math.floor(diffMin / 60)} 小时前`;
  return new Date(iso).toLocaleDateString(undefined, { month: "numeric", day: "numeric" });
}

/** Unified shell right summary panel (#summaryPanel) for the Agent Communication Board.
 *  100% genuine @ui/kit components (Segmented, Figure, StackBar, LineChart, Switch, Button, TabPanel),
 *  zero hard dividers or 1px inner borders, crisp 2x2 tile grid, compact rhythm fitting 1440x900 cleanly. */
export function AgentCommSummary({ active }: { active: boolean }) {
  void active;
  const ctx = useAgentCommSummary();
  const quotaData = useWidgetQuota();
  const [tab, setTab] = useState<CommSummaryTab>("overview");
  const [activeHourIndex, setActiveHourIndex] = useState<number | null>(null);

  const comm = ctx.commSnapshot ?? ctx.meshSnapshot?.comm ?? null;
  const agents = ctx.meshSnapshot?.agents ?? [];
  const stats = comm?.stats;
  const policy = comm?.policy ?? {
    autoSyncEnabled: true,
    autoAlertGovernance: true,
    autoAlertStorage: true,
    autoAlertQuota: true,
    autoDraftDirtyReview: true,
  };

  const scopedProject = ctx.project;
  const hasScopedProject = Boolean(scopedProject);

  const eligibleAgents = useMemo(
    () => agents.filter(a => hasScopedProject || a.scope !== "project"),
    [agents, hasScopedProject],
  );
  const connectedAgents = useMemo(
    () =>
      eligibleAgents.filter(
        a => a.mcpConnected && a.health !== "stale_path" && a.health !== "shadow_config",
      ),
    [eligibleAgents],
  );
  const brokenAgents = useMemo(
    () =>
      eligibleAgents.filter(
        a => a.health === "stale_path" || a.health === "shadow_config",
      ),
    [eligibleAgents],
  );
  const displayChannels = useMemo(
    () => [...connectedAgents, ...brokenAgents].slice(0, 4),
    [connectedAgents, brokenAgents],
  );

  const liveViolations = ctx.governance?.liveViolations ?? [];
  const protectedPaths = ctx.governance?.policy?.protectedPaths ?? [];
  const hookAgents = useMemo(
    () => eligibleAgents.filter(a => a.hookSupported),
    [eligibleAgents],
  );
  const connectedHooksCount = useMemo(
    () => hookAgents.filter(a => a.hookConnected).length,
    [hookAgents],
  );
  const storageScanned = ctx.storage !== null;
  const reclaimableBytes = ctx.storage?.reclaimableBytes ?? 0;
  const staleArtifactHint = useMemo(() => {
    const groups = ctx.storage?.groups ?? [];
    for (const g of groups) {
      const top = g.artifacts.find(a => !a.inUse && a.sizeBytes > 0);
      if (top) return { relPath: top.relPath, sizeBytes: top.sizeBytes, sourceAgent: top.sourceAgent };
    }
    return null;
  }, [ctx.storage?.groups]);

  const lowestQuotaAlert = useMemo(() => {
    let best: { label: string; pct: number } | null = null;
    const dials = quotaData?.grid?.hero?.now?.dials ?? [];
    for (const dial of dials) {
      for (const w of dial.windows ?? []) {
        if (typeof w.remaining !== "number") continue;
        if (w.remaining <= 35 && (!best || w.remaining < best.pct)) {
          best = {
            label: dial.name || dial.agent,
            pct: Math.round(w.remaining * 10) / 10,
          };
        }
      }
    }
    return best;
  }, [quotaData?.grid?.hero?.now?.dials]);

  const totalToday = stats?.totalToday ?? 0;
  const readsToday = stats?.readsToday ?? 0;
  const syncWritesToday = stats?.syncWritesToday ?? 0;
  const alertsToday = stats?.alertsToday ?? 0;
  const manualToday = stats?.manualToday ?? 0;
  const pendingCount = stats?.pendingCount ?? 0;
  const denom = Math.max(1, readsToday + syncWritesToday + alertsToday + manualToday);

  const mixSegments = useMemo(
    () => [
      { key: "read", label: "读取信息", value: readsToday / denom, count: readsToday, tone: "cost:input" as ChartTone },
      { key: "sync", label: "同步与清理", value: syncWritesToday / denom, count: syncWritesToday, tone: "cost:output" as ChartTone },
      { key: "alert", label: "异常提醒", value: alertsToday / denom, count: alertsToday, tone: "cost:read" as ChartTone },
      { key: "manual", label: "手动通知", value: manualToday / denom, count: manualToday, tone: "cost:write" as ChartTone },
    ],
    [readsToday, syncWritesToday, alertsToday, manualToday, denom],
  );

  const hourlyBuckets = stats?.hourlyBuckets ?? [];
  const lineX = useMemo(
    () =>
      hourlyBuckets.length
        ? hourlyBuckets.map(b => ({ key: String(b.hour), label: b.label }))
        : Array.from({ length: 12 }, (_, idx) => ({
            key: String(idx * 2),
            label: `${String(idx * 2).padStart(2, "0")}:00`,
          })),
    [hourlyBuckets],
  );
  const lineValues = useMemo(
    () => (hourlyBuckets.length ? hourlyBuckets.map(b => b.count) : Array(12).fill(0)),
    [hourlyBuckets],
  );

  const linkedAttentionCount =
    liveViolations.length + (reclaimableBytes > 0 ? 1 : 0) + (brokenAgents.length > 0 ? 1 : 0);

  const totalText = String(totalToday);
  const totalDensity =
    totalText.length >= 10 ? "long" : totalText.length >= 7 ? "medium" : undefined;

  const totalDirtyCount = scopedProject
    ? scopedProject.dirtyCount
    : ctx.projects.reduce((sum, p) => sum + p.dirtyCount, 0);

  return (
    <section
      className="flex min-h-full w-full min-w-0 flex-1 flex-col gap-3.5 p-4 pb-4"
      data-summary-card
      data-comm-summary
    >
      <header className="flex min-w-0 items-center justify-between gap-2">
        <div className="flex min-w-0 items-baseline gap-2">
          <h2 className="shrink-0 text-subtitle font-semibold text-foreground">{"Agent 互联"}</h2>
          <span className="truncate text-caption text-muted-foreground">
            {scopedProject ? scopedProject.name : "全部项目"}
          </span>
        </div>
        <Button
          variant="ghost"
          size="compact"
          loading={ctx.loading}
          onClick={() => ctx.onRefresh?.()}
        >
          {"刷新"}
        </Button>
      </header>

      <Segmented<CommSummaryTab>
        size="compact"
        fullWidth
        value={tab}
        onChange={setTab}
        aria-label="互联概览分栏"
        items={[
          { value: "overview", label: "概览" },
          { value: "links", label: "项目联动" },
          { value: "rules", label: "规则" },
        ]}
      />

      <TabPanel panelKey={tab} className="flex min-h-0 flex-1 flex-col gap-3.5">
        {tab === "overview" ? (
          <>
            <div className="flex min-w-0 flex-col gap-0.5" data-summary-lead="">
              <div className="summary-lead-val" data-figure-density={totalDensity}>
                <Figure text={totalText} unit="次" size={totalDensity ? "inherit" : "md"} />
              </div>
              <span className="text-caption text-muted-foreground tabular-nums">
                {totalToday > 0
                  ? `今日成功 ${(stats?.successRatePct ?? 100).toFixed(1)}% · 均耗时 ${stats?.avgDurationMs ?? 0}ms`
                  : "今日暂无调用"}
              </span>
            </div>

            <div className="grid grid-cols-2 gap-2" data-comm-summary-tiles>
              <div className="summary-tile summary-tile-static flex min-w-0 flex-col gap-0.5 rounded-lg px-3 py-2 text-left text-foreground">
                <span className="text-micro text-muted-foreground">{"同步写入"}</span>
                <span className="text-body font-semibold tabular-nums">{`${syncWritesToday} 次`}</span>
              </div>
              <button
                type="button"
                data-tone={liveViolations.length > 0 ? "warn" : undefined}
                onClick={() => setTab("rules")}
                className="summary-tile flex min-w-0 flex-col gap-0.5 rounded-lg px-3 py-2 text-left text-foreground outline-none focus-visible:ring-1 focus-visible:ring-ring"
              >
                <span className="text-micro text-muted-foreground">{"路径护栏"}</span>
                <span
                  className={
                    "text-body font-semibold tabular-nums " +
                    (liveViolations.length > 0 ? "text-warn-text" : "text-foreground")
                  }
                >
                  {liveViolations.length > 0 ? `${liveViolations.length} 拦截` : `${connectedHooksCount} 钩子`}
                </span>
              </button>
              <button
                type="button"
                onClick={() => ctx.onNavigateStorage?.()}
                className="summary-tile flex min-w-0 flex-col gap-0.5 rounded-lg px-3 py-2 text-left text-foreground outline-none focus-visible:ring-1 focus-visible:ring-ring"
              >
                <span className="text-micro text-muted-foreground">{"可清理缓存"}</span>
                <span
                  className={
                    "text-body font-semibold tabular-nums " +
                    (storageScanned ? "text-foreground" : "text-muted-foreground")
                  }
                >
                  {storageScanned ? formatBytes(reclaimableBytes) : "未扫描"}
                </span>
              </button>
              <button
                type="button"
                data-tone={pendingCount > 0 ? "warn" : undefined}
                onClick={() => ctx.onSelectPending?.()}
                className="summary-tile flex min-w-0 flex-col gap-0.5 rounded-lg px-3 py-2 text-left text-foreground outline-none focus-visible:ring-1 focus-visible:ring-ring"
              >
                <span className="text-micro text-muted-foreground">{"待确认"}</span>
                <span
                  className={
                    "text-body font-semibold tabular-nums " +
                    (pendingCount > 0 ? "text-warn-text" : "text-foreground")
                  }
                >
                  {`${pendingCount} 项`}
                </span>
              </button>
            </div>

            <div className="flex flex-col gap-2" data-summary-part="活动构成">
              <div className="flex items-center justify-between text-caption">
                <span className="font-semibold text-muted-foreground">{"活动构成"}</span>
                <span className="tabular-nums text-muted-foreground">{`${totalToday} 次`}</span>
              </div>
              <StackBar
                height={6}
                segments={mixSegments.map(s => ({
                  key: s.key,
                  value: s.value,
                  tone: s.tone,
                  label: `${s.label} ${s.count} 次`,
                }))}
                aria-label="今日活动构成"
              />
              <div className="flex flex-col gap-1">
                {mixSegments.map(item => (
                  <div key={item.key} className="flex items-center justify-between gap-2 text-caption">
                    <span className="flex min-w-0 items-center gap-2 text-foreground">
                      <span className="summary-comm-dot" data-mix-tone={item.key} aria-hidden="true" />
                      <span className="truncate">{item.label}</span>
                    </span>
                    <span className="flex shrink-0 items-center gap-2.5 tabular-nums">
                      <span className="text-micro text-muted-foreground">
                        {`${Math.round(item.value * 100)}%`}
                      </span>
                      <span className="w-6 text-right font-semibold text-foreground">
                        {item.count}
                      </span>
                    </span>
                  </div>
                ))}
              </div>
            </div>

            <div className="flex flex-col gap-1.5" data-summary-part="今日频次">
              <div className="flex items-center justify-between text-caption">
                <span className="font-semibold text-muted-foreground">{"今日频次"}</span>
                <span className="tabular-nums text-muted-foreground">
                  {`峰值 ${stats?.peakPerHour ?? 0}/时`}
                </span>
              </div>
              <LineChart
                variant="spark"
                size="summary"
                dataKey={`comm-hourly-${comm?.revision ?? 0}`}
                x={lineX}
                active={activeHourIndex}
                onActiveChange={setActiveHourIndex}
                series={[
                  {
                    key: "calls",
                    label: "互联频次",
                    tone: "ink:1",
                    style: "area",
                    values: lineValues,
                  },
                ]}
                tooltip={index => {
                  const pt = lineX[index];
                  const val = lineValues[index] ?? 0;
                  return pt ? `${pt.label} · ${val} 次` : null;
                }}
                aria-label="今日互联频次曲线"
              />
              <div className="flex items-center justify-between text-micro text-muted-foreground tabular-nums">
                <span>{"00:00"}</span>
                <span>{"12:00"}</span>
                <span>{"24:00"}</span>
              </div>
            </div>

            <div className="flex flex-col gap-1" data-summary-part="通道状态">
              <div className="flex items-center justify-between text-caption">
                <span className="font-semibold text-muted-foreground">{"通道状态"}</span>
                <span className="tabular-nums text-muted-foreground">
                  {`${connectedAgents.length}/${eligibleAgents.length}`}
                </span>
              </div>
              {displayChannels.length ? (
                <div className="flex flex-col gap-0.5">
                  {displayChannels.map(ag => {
                    const broken = ag.health === "stale_path" || ag.health === "shadow_config";
                    const count = stats?.perAgentToday?.[ag.agent] ?? 0;
                    const age = formatShortAge(stats?.lastActiveAt?.[ag.agent]);
                    const sub = broken
                      ? ag.healthDetail || "配置文件路径失效"
                      : [age, count > 0 ? `今日 ${count} 次` : "已就绪"].filter(Boolean).join(" · ");
                    return (
                      <div key={ag.agent} className="summary-comm-row summary-comm-row-interactive">
                        <button
                          type="button"
                          className="summary-comm-row-btn"
                          onClick={() => ctx.onSelectAgent?.(ag.agent)}
                        >
                          <span className="truncate text-caption font-medium text-foreground">
                            {ag.label}
                          </span>
                          <span className="truncate text-micro text-muted-foreground">{sub}</span>
                        </button>
                        {broken ? (
                          <Button
                            variant="ghost"
                            size="compact"
                            onClick={() => ctx.onRepairAgent?.(ag)}
                          >
                            {"去修复 ›"}
                          </Button>
                        ) : (
                          <span className="shrink-0 text-caption font-medium text-ok-text">
                            {"正常"}
                          </span>
                        )}
                      </div>
                    );
                  })}
                </div>
              ) : (
                <p className="text-caption text-muted-foreground">{"尚未连接通道，点下方连接管理接入。"}</p>
              )}
            </div>

            <div className="mt-auto flex items-center gap-2 pt-2" data-summary-dock-actions>
              <Button
                variant="secondary"
                size="compact"
                className="flex-1 justify-center"
                onClick={() => ctx.onOpenConnect?.()}
              >
                {"连接管理"}
              </Button>
              <Button
                variant="secondary"
                size="compact"
                className="flex-1 justify-center"
                onClick={() => ctx.onOpenHandoff?.()}
              >
                {"生成交接包"}
              </Button>
            </div>
          </>
        ) : null}

        {tab === "links" ? (
          <>
            <div className="flex min-w-0 flex-col gap-0.5" data-summary-lead="">
              <div className="summary-lead-val">
                {linkedAttentionCount > 0 ? (
                  <Figure text={String(linkedAttentionCount)} unit="项待关注" size="md" />
                ) : (
                  <Figure text="状态正常" size="md" />
                )}
              </div>
              <span className="text-caption text-muted-foreground">
                {"全机空间、路径护栏与工作区变动汇总"}
              </span>
            </div>

            <div className="flex flex-col gap-2" data-summary-part="路径护栏与钩子">
              <div className="flex items-center justify-between text-caption">
                <span className="font-semibold text-muted-foreground">{"路径护栏与钩子"}</span>
                <span className="tabular-nums text-muted-foreground">
                  {`${connectedHooksCount}/${hookAgents.length} 已启`}
                </span>
              </div>
              {liveViolations.slice(0, 2).map(v => (
                <div key={v.path} className="summary-comm-row">
                  <div className="summary-comm-row-static">
                    <span className="truncate font-mono text-caption font-medium text-warn-text">{v.path}</span>
                    <span className="truncate text-micro text-muted-foreground">{"命中受保护路径规则"}</span>
                  </div>
                  <Button variant="ghost" size="compact" onClick={() => setTab("rules")}>
                    {"规则 ›"}
                  </Button>
                </div>
              ))}
              {liveViolations.length === 0 ? (
                <div className="summary-comm-row">
                  <div className="summary-comm-row-static">
                    <span className="text-caption font-medium text-foreground">{"防误改红线"}</span>
                    <span className="text-micro text-muted-foreground">
                      {protectedPaths.length > 0 ? `守护 ${protectedPaths.length} 条敏感路径` : "默认守护工作流与规则文件"}
                    </span>
                  </div>
                  <span className="shrink-0 text-caption font-medium text-ok-text">{"正常"}</span>
                </div>
              ) : null}
            </div>

            <div className="flex flex-col gap-2" data-summary-part="空间与产物">
              <div className="flex items-center justify-between text-caption">
                <span className="font-semibold text-muted-foreground">{"空间与产物"}</span>
                <span className="tabular-nums text-muted-foreground">
                  {storageScanned ? formatBytes(ctx.storage!.totalBytes) : "未扫描"}
                </span>
              </div>
              {staleArtifactHint ? (
                <div className="summary-comm-row">
                  <div className="summary-comm-row-static">
                    <span className="truncate font-mono text-caption font-medium text-foreground">
                      {staleArtifactHint.relPath}
                    </span>
                    <span className="truncate text-micro text-muted-foreground">
                      {`${staleArtifactHint.sourceAgent || "本机"} 扫描 · 未占用缓存`}
                    </span>
                  </div>
                  <Button variant="ghost" size="compact" onClick={() => ctx.onNavigateStorage?.()}>
                    {`${formatBytes(staleArtifactHint.sizeBytes)} ›`}
                  </Button>
                </div>
              ) : (
                <div className="summary-comm-row">
                  <div className="summary-comm-row-static">
                    <span className="text-caption font-medium text-foreground">{"过期构建目录"}</span>
                    <span className="text-micro text-muted-foreground">
                      {storageScanned ? "当前无待释放缓存" : "前往工作台扫描占用"}
                    </span>
                  </div>
                  {storageScanned ? (
                    <span className="shrink-0 text-caption text-muted-foreground tabular-nums">{"0 B"}</span>
                  ) : (
                    <Button variant="ghost" size="compact" onClick={() => ctx.onNavigateStorage?.()}>
                      {"去扫描 ›"}
                    </Button>
                  )}
                </div>
              )}
            </div>

            <div className="flex flex-col gap-2" data-summary-part="额度与改动">
              <div className="flex items-center justify-between text-caption">
                <span className="font-semibold text-muted-foreground">{"额度与改动"}</span>
                <span className="text-micro text-muted-foreground">{"实时监测"}</span>
              </div>
              {lowestQuotaAlert ? (
                <div className="summary-comm-row">
                  <div className="summary-comm-row-static">
                    <span className="truncate text-caption font-medium text-foreground">
                      {lowestQuotaAlert.label}
                    </span>
                    <span className="truncate text-micro text-muted-foreground">
                      {"本周额度偏低 · 已同步提醒"}
                    </span>
                  </div>
                  <span className="shrink-0 text-caption font-semibold text-warn-text tabular-nums">
                    {`${lowestQuotaAlert.pct}%`}
                  </span>
                </div>
              ) : null}
              <div className="summary-comm-row">
                <div className="summary-comm-row-static">
                  <span className="text-caption font-medium text-foreground">{"工作区改动"}</span>
                  <span className="truncate text-micro text-muted-foreground">
                    {scopedProject
                      ? `${scopedProject.branch || "main"} 分支`
                      : `汇总 ${ctx.projects.length} 个项目`}
                  </span>
                </div>
                <Button variant="ghost" size="compact" onClick={() => ctx.onNavigateWorkbench?.()}>
                  {totalDirtyCount > 0 ? `${totalDirtyCount} 文件 ›` : "工作区干净"}
                </Button>
              </div>
            </div>

            <div className="mt-auto flex items-center gap-2 pt-2" data-summary-dock-actions>
              <Button
                variant="secondary"
                size="compact"
                className="flex-1 justify-center"
                onClick={() => ctx.onNavigateWorkbench?.()}
              >
                {"打开工作台"}
              </Button>
              <Button
                variant="secondary"
                size="compact"
                className="flex-1 justify-center"
                onClick={() => ctx.onOpenHandoff?.()}
              >
                {"生成交接包"}
              </Button>
            </div>
          </>
        ) : null}

        {tab === "rules" ? (
          <>
            <div className="flex flex-col gap-2" data-summary-part="自动同步策略">
              <div className="flex items-center justify-between text-caption">
                <span className="font-semibold text-muted-foreground">{"自动同步策略"}</span>
                <span className="text-micro text-muted-foreground">
                  {policy.autoSyncEnabled ? "已开启" : "已暂停"}
                </span>
              </div>

              {(
                [
                  {
                    key: "autoSyncEnabled",
                    title: "后台自动同步",
                    desc: "自动汇总通道动态与异常提醒",
                  },
                  {
                    key: "autoAlertGovernance",
                    title: "护栏拦截自动提醒",
                    desc: "命中受保护路径或越界改动时发出提醒",
                  },
                  {
                    key: "autoAlertStorage",
                    title: "过期产物自动提示",
                    desc: "发现未动缓存时提示确认清理",
                  },
                  {
                    key: "autoAlertQuota",
                    title: "额度偏低自动提醒",
                    desc: "任一账号额度偏低时发出预警",
                  },
                  {
                    key: "autoDraftDirtyReview",
                    title: "改动后生成待确认通知",
                    desc: "工作区有改动时生成复核草稿",
                  },
                ] as const
              ).map(rule => (
                <div key={rule.key} className="summary-comm-row">
                  <div className="summary-comm-row-static">
                    <span className="text-caption font-medium text-foreground">{rule.title}</span>
                    <span className="text-micro text-muted-foreground">{rule.desc}</span>
                  </div>
                  <Switch
                    checked={policy[rule.key]}
                    onChange={checked => void ctx.onUpdatePolicy?.({ [rule.key]: checked })}
                    label={rule.title}
                    labelHidden
                  />
                </div>
              ))}
            </div>

            <div className="flex flex-col gap-2" data-summary-part="路径防误改护栏">
              <div className="flex items-center justify-between text-caption">
                <span className="font-semibold text-muted-foreground">{"路径护栏与本地钩子"}</span>
                <Button variant="ghost" size="compact" onClick={() => ctx.onOpenConnect?.()}>
                  {"配置 ›"}
                </Button>
              </div>
              <div className="summary-comm-row">
                <div className="summary-comm-row-static">
                  <span className="text-caption font-medium text-foreground">{"运行时硬拦截钩子"}</span>
                  <span className="text-micro text-muted-foreground">
                    {hookAgents.length > 0
                      ? `${connectedHooksCount}/${hookAgents.length} 个通道已启用，放行 0 字节静默`
                      : "接入支持钩子的命令行后启用"}
                  </span>
                </div>
                <span className={"shrink-0 text-caption font-medium " + (connectedHooksCount > 0 ? "text-ok-text" : "text-muted-foreground")}>
                  {connectedHooksCount > 0 ? "守护中" : "未启用"}
                </span>
              </div>
              {protectedPaths.length > 0 ? (
                <div className="flex flex-wrap gap-1 pt-0.5">
                  {protectedPaths.slice(0, 6).map(pat => (
                    <span key={pat} className="rounded-lg bg-surface-2 px-2 py-0.5 font-mono text-micro text-muted-foreground">
                      {pat}
                    </span>
                  ))}
                  {protectedPaths.length > 6 ? (
                    <span className="px-1 py-0.5 text-micro text-muted-foreground">
                      {`+${protectedPaths.length - 6}`}
                    </span>
                  ) : null}
                </div>
              ) : null}
            </div>

            <div className="rounded-xl bg-surface-2 px-3 py-2.5 text-caption leading-relaxed text-muted-foreground">
              {"安全边界：所有同步与提醒严格只读；清理缓存或命令行触发均需你确认后执行。"}
            </div>

            <div className="mt-auto flex items-center gap-2 pt-2" data-summary-dock-actions>
              <Button
                variant="secondary"
                size="compact"
                className="flex-1 justify-center"
                onClick={() => ctx.onOpenConnect?.()}
              >
                {"连接管理"}
              </Button>
              <Button
                variant="secondary"
                size="compact"
                className="flex-1 justify-center"
                onClick={() => ctx.onOpenHandoff?.()}
              >
                {"生成交接包"}
              </Button>
            </div>
          </>
        ) : null}
      </TabPanel>
    </section>
  );
}
