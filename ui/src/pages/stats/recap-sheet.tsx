import { useEffect, useMemo, useState } from "react";
import { IconCopy, IconDownload, IconGitCommit } from "@tabler/icons-react";
import { Badge, Button, EmptyState, Segmented, Sheet } from "@ui/kit";
import { getGlobals } from "@ui/data";
import { useSessionsHost } from "@ui/data/sessions-host";
import { useUsageHost } from "@ui/data/usage-host";

type RecapRange = "today" | "7";

interface RecapProjectRow {
  id: string;
  name: string;
  branch: string | null;
  commits: number;
  recent: { hash: string; at: string; subject: string }[];
}

interface RecapGitSummary {
  days: number;
  totalCommits: number;
  activeProjects: RecapProjectRow[];
}

function formatTokens(n: number): string {
  if (!Number.isFinite(n)) return "—";
  if (n >= 1e9) return (n / 1e9).toFixed(2) + "B";
  if (n >= 1e6) return (n / 1e6).toFixed(2) + "M";
  if (n >= 1e3) return (n / 1e3).toFixed(1) + "K";
  return Math.round(n).toLocaleString();
}

function formatUsd(v: number): string {
  if (!Number.isFinite(v)) return "—";
  if (v === 0) return "$0.00";
  if (v < 0.01) return "$" + v.toFixed(4);
  return "$" + v.toFixed(2);
}

function localDateKey(daysAgo = 0): string {
  const d = new Date(Date.now() - daysAgo * 86_400_000);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

function shiftDateKey(isoDay: string, deltaDays: number): string {
  const parts = isoDay.split("-").map(Number);
  if (parts.length !== 3 || parts.some(n => !Number.isFinite(n))) return localDateKey(-deltaDays);
  const d = new Date(Date.UTC(parts[0], parts[1] - 1, parts[2] + deltaDays));
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}`;
}

export function openRecapSheet(range: RecapRange = "today") {
  if (typeof window !== "undefined") window.__helmPendingRecapRange = range;
  window.dispatchEvent(new CustomEvent("open-recap-sheet", { detail: { range } }));
}

export function RecapSheet({ open, onOpenChange, initialRange = "today" }: { open: boolean; onOpenChange: (open: boolean) => void; initialRange?: RecapRange }) {
  const usageHost = useUsageHost(open);
  const sessionsHost = useSessionsHost(open);
  const [range, setRange] = useState<RecapRange>(initialRange);
  const [gitSummary, setGitSummary] = useState<RecapGitSummary | null>(null);
  const [gitLoading, setGitLoading] = useState(false);
  const [exporting, setExporting] = useState(false);
  const catalog = getGlobals().agentCatalog.agents;

  useEffect(() => {
    setRange(initialRange);
  }, [initialRange]);

  useEffect(() => {
    if (open) sessionsHost.ensure("7");
  }, [open, sessionsHost]);

  const days = range === "today" ? 1 : 7;

  useEffect(() => {
    if (!open) return;
    let live = true;
    const fn = window.projectBridge?.recapSummary;
    if (!fn) {
      setGitSummary({
        days,
        totalCommits: days === 1 ? 4 : 19,
        activeProjects: [
          {
            id: "demo-helm",
            name: "helm",
            branch: "main",
            commits: days === 1 ? 4 : 19,
            recent: [
              { hash: "a1b2c3d", at: new Date().toISOString(), subject: "优化会话阅读器媒体资产与多词检索引擎" },
              { hash: "d4e5f6a", at: new Date().toISOString(), subject: "收敛 SQLite 页缓存并加速看板热路径" },
            ],
          },
        ],
      });
      return;
    }
    setGitLoading(true);
    void fn(days)
      .then(reply => {
        if (!live) return;
        setGitLoading(false);
        if (reply.ok) {
          setGitSummary({
            days: reply.days,
            totalCommits: reply.totalCommits,
            activeProjects: reply.activeProjects,
          });
        }
      })
      .catch(() => {
        if (live) setGitLoading(false);
      });
    return () => { live = false; };
  }, [open, days]);

  const usageSnap = usageHost.get();
  const sessionsSnap = sessionsHost.get();
  const stats = useMemo(() => {
    const today = usageSnap.today || localDateKey(0);
    const minDay = range === "today" ? today : shiftDateKey(today, -6);
    const rows = (window.usageData?.rows?.() ?? []).filter(row => row.date >= minDay && row.date <= today);
    let totalTokens = 0;
    let totalRequests = 0;
    let pricedTokens = 0;
    let unpricedTokens = 0;
    let costLower = 0;
    let costUpper = 0;
    let hasCost = false;
    let cacheRead = 0;
    let cacheable = 0;
    let cacheSavings = 0;
    const byModel = new Map<string, { model: string; provider: string; tokens: number; requests: number; costLower: number | null; cacheRead: number; cacheable: number }>();
    const byAgent = new Map<string, { agent: string; tokens: number; requests: number }>();

    for (const r of rows) {
      const tok = Number(r.totalTokens) || 0;
      const reqs = Number(r.records) || 0;
      const inUnc = Number(r.inputUncached) || 0;
      const cr = Number(r.cacheRead) || 0;
      const cw = Number(r.cacheWrite) || 0;
      totalTokens += tok;
      totalRequests += reqs;
      cacheRead += cr;
      cacheable += inUnc + cr + cw;
      if (r.cacheSavingsUsd !== null && r.cacheSavingsUsd !== undefined && Number.isFinite(r.cacheSavingsUsd)) {
        cacheSavings += r.cacheSavingsUsd;
      }
      if (r.estimatedCostUsd !== null && Number.isFinite(r.estimatedCostUsd)) {
        hasCost = true;
        costLower += r.estimatedCostUsd;
        costUpper += r.estimatedCostUpperUsd !== null && Number.isFinite(r.estimatedCostUpperUsd) ? r.estimatedCostUpperUsd : r.estimatedCostUsd;
        pricedTokens += Number(r.pricedTokens) || tok;
        unpricedTokens += Math.max(0, tok - (Number(r.pricedTokens) || tok));
      } else {
        unpricedTokens += tok;
      }

      const mKey = `${r.provider || "unknown"}:${r.model || "unknown"}`;
      const m = byModel.get(mKey) ?? { model: r.model || "未知模型", provider: r.provider || "", tokens: 0, requests: 0, costLower: null, cacheRead: 0, cacheable: 0 };
      m.tokens += tok;
      m.requests += reqs;
      m.cacheRead += cr;
      m.cacheable += inUnc + cr + cw;
      if (r.estimatedCostUsd !== null && Number.isFinite(r.estimatedCostUsd)) {
        m.costLower = (m.costLower ?? 0) + r.estimatedCostUsd;
      }
      byModel.set(mKey, m);

      const ag = byAgent.get(r.agent) ?? { agent: r.agent, tokens: 0, requests: 0 };
      ag.tokens += tok;
      ag.requests += reqs;
      byAgent.set(r.agent, ag);
    }

    const cacheHitPct = cacheable > 0 ? Math.round((cacheRead / cacheable) * 1000) / 10 : null;
    const topModels = [...byModel.values()].sort((a, b) => b.tokens - a.tokens).slice(0, 6);
    const topAgents = [...byAgent.values()].sort((a, b) => b.tokens - a.tokens).slice(0, 6);
    const sessionsList = (sessionsSnap.all ?? sessionsSnap.list)?.sessions ?? [];
    const sessionCount = sessionsList.filter(s => s.days.some(d => d.date >= minDay && d.date <= today)).length;

    return {
      today,
      minDay,
      totalTokens,
      totalRequests,
      pricedTokens,
      unpricedTokens,
      hasCost,
      costLower,
      costUpper,
      cacheHitPct,
      cacheSavings,
      topModels,
      topAgents,
      sessionCount,
    };
  }, [range, open, usageSnap.revision, usageSnap.today, sessionsSnap.all, sessionsSnap.list]);

  const costText = useMemo(() => {
    if (!stats.hasCost) return stats.totalTokens > 0 ? "未定价" : "$0.00";
    if (stats.costUpper > stats.costLower + 0.005) {
      return `${formatUsd(stats.costLower)} – ${formatUsd(stats.costUpper)}`;
    }
    return formatUsd(stats.costLower);
  }, [stats]);

  const markdown = useMemo(() => {
    const title = range === "today" ? `Helm 今日工作复盘（${stats.today}）` : `Helm 近 7 天工作复盘（${stats.minDay} ~ ${stats.today}）`;
    const lines: string[] = [
      `# ${title}`,
      "",
      "## 核心指标",
      `- **总消耗 Token**：${formatTokens(stats.totalTokens)}（${stats.totalRequests.toLocaleString()} 次请求${stats.sessionCount ? `，${stats.sessionCount} 个会话` : ""}）`,
      `- **API 等价费用**：${costText}${stats.unpricedTokens > 0 ? `（另有 ${formatTokens(stats.unpricedTokens)} 未定价 Token，未按零计入）` : ""}`,
      `- **缓存命中率 / 净省**：${stats.cacheHitPct !== null ? `${stats.cacheHitPct}%` : "未报告"}${stats.cacheSavings > 0.0001 ? ` · 约省 ${formatUsd(stats.cacheSavings)}` : ""}`,
      `- **本地 Git 提交**：${gitSummary ? `${gitSummary.totalCommits} 次提交，覆盖 ${gitSummary.activeProjects.length} 个活跃项目` : "未读取"}`,
      "",
    ];
    if (gitSummary?.activeProjects.length) {
      lines.push("## 活跃项目与提交");
      for (const proj of gitSummary.activeProjects.slice(0, 8)) {
        lines.push(`- **${proj.name}**${proj.branch ? ` (\`${proj.branch}\`)` : ""}：${proj.commits} 次提交`);
        for (const c of proj.recent.slice(0, 3)) {
          lines.push(`  - \`${c.hash}\` ${c.subject}`);
        }
      }
      lines.push("");
    }
    if (stats.topModels.length) {
      lines.push("## 模型效率榜");
      for (const m of stats.topModels) {
        const hit = m.cacheable > 0 ? `${Math.round((m.cacheRead / m.cacheable) * 100)}% 缓存` : "无缓存数据";
        const cost = m.costLower !== null ? formatUsd(m.costLower) : "未定价";
        lines.push(`- \`${m.model}\`：${formatTokens(m.tokens)} Token · ${cost} · ${hit}`);
      }
      lines.push("");
    }
    return lines.join("\n").trim() + "\n";
  }, [range, stats, costText, gitSummary]);

  const handleCopy = async () => {
    try {
      if (window.usageBridge?.copyText) await window.usageBridge.copyText(markdown);
      else if (navigator.clipboard?.writeText) await navigator.clipboard.writeText(markdown);
      window.usageData?.toast("已复制复盘 Markdown");
    } catch {
      window.usageData?.toast("复制失败，请重试");
    }
  };

  const handleExport = async () => {
    const stem = range === "today" ? `helm-recap-${stats.today}` : `helm-recap-7d-${stats.today}`;
    setExporting(true);
    try {
      if (window.usageBridge?.exportMarkdown) {
        const res = await window.usageBridge.exportMarkdown("导出工作复盘", stem, markdown);
        if (res && "saved" in res && res.saved) window.usageData?.toast("已导出复盘 Markdown");
      } else {
        const blob = new Blob([markdown], { type: "text/markdown;charset=utf-8" });
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = url;
        a.download = `${stem}.md`;
        a.click();
        URL.revokeObjectURL(url);
        window.usageData?.toast("已下载复盘 Markdown");
      }
    } catch {
      window.usageData?.toast("导出失败，请重试");
    } finally {
      setExporting(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      size="lg"
      scrollable
      title="本地工作复盘卡"
      description={range === "today" ? `${stats.today} · 全部本地计算，不上传任何数据` : `${stats.minDay} 至 ${stats.today} · 全部本地计算`}
      subHeader={
        <div className="pt-1">
          <Segmented
            size="compact"
            value={range}
            onChange={setRange}
            aria-label="复盘周期"
            items={[
              { value: "today", label: "今日" },
              { value: "7", label: "近 7 天" },
            ]}
          />
        </div>
      }
      footer={
        <div className="flex w-full flex-wrap items-center justify-between gap-2" data-recap-actions>
          <span className="text-caption text-muted-foreground">{"未知单价模型不计入费用总和"}</span>
          <div className="flex items-center gap-2">
            <Button variant="secondary" size="compact" leadingIcon={IconCopy} onClick={() => void handleCopy()}>{"复制 Markdown"}</Button>
            <Button variant="primary" size="compact" leadingIcon={IconDownload} loading={exporting} disabled={exporting} onClick={() => void handleExport()}>{"导出 .md"}</Button>
          </div>
        </div>
      }
    >
      <div className="flex flex-col gap-5" data-recap-sheet>
        <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
          <div className="flex flex-col gap-1 rounded-xl bg-surface-2 p-3">
            <span className="text-micro text-muted-foreground">{"总消耗 Token"}</span>
            <span className="text-subtitle font-semibold tabular-nums text-foreground">{formatTokens(stats.totalTokens)}</span>
            <span className="text-micro tabular-nums text-muted-foreground">{`${stats.totalRequests.toLocaleString()} 次请求`}</span>
          </div>
          <div className="flex flex-col gap-1 rounded-xl bg-surface-2 p-3">
            <span className="text-micro text-muted-foreground">{"API 等价费用"}</span>
            <span className="text-subtitle font-semibold tabular-nums text-foreground">{costText}</span>
            <span className="text-micro tabular-nums text-muted-foreground">
              {stats.totalTokens === 0 ? "暂无用量记录" : stats.unpricedTokens > 0 ? `含 ${formatTokens(stats.unpricedTokens)} 未定价` : "已覆盖全部计费项"}
            </span>
          </div>
          <div className="flex flex-col gap-1 rounded-xl bg-surface-2 p-3">
            <span className="text-micro text-muted-foreground">{"缓存命中 / 净省"}</span>
            <span className="text-subtitle font-semibold tabular-nums text-foreground">{stats.cacheHitPct !== null ? `${stats.cacheHitPct}%` : "—"}</span>
            <span className="text-micro tabular-nums text-muted-foreground">
              {stats.cacheSavings > 0.0001 ? `约省 ${formatUsd(stats.cacheSavings)}` : "暂无可算净省"}
            </span>
          </div>
          <div className="flex flex-col gap-1 rounded-xl bg-surface-2 p-3">
            <span className="text-micro text-muted-foreground">{"活跃项目 / 提交"}</span>
            <span className="text-subtitle font-semibold tabular-nums text-foreground">
              {gitLoading ? "…" : gitSummary ? `${gitSummary.totalCommits} 提交` : "—"}
            </span>
            <span className="text-micro tabular-nums text-muted-foreground">
              {gitSummary ? `${gitSummary.activeProjects.length} 个项目${stats.sessionCount ? ` · ${stats.sessionCount} 会话` : ""}` : "本地 Git 汇总"}
            </span>
          </div>
        </div>

        <section className="flex flex-col gap-2">
          <div className="flex items-center justify-between">
            <h3 className="text-caption font-semibold text-foreground">{"活跃项目与本地提交"}</h3>
            {gitSummary?.activeProjects.length ? <span className="text-micro text-muted-foreground tabular-nums">{`${gitSummary.activeProjects.length} 个仓库`}</span> : null}
          </div>
          {gitLoading ? (
            <EmptyState message="正在统计本地项目提交…" />
          ) : gitSummary?.activeProjects.length ? (
            <div className="flex flex-col gap-2">
              {gitSummary.activeProjects.slice(0, 6).map(proj => (
                <div key={proj.id} className="flex flex-col gap-1.5 rounded-xl bg-surface-2 p-3">
                  <div className="flex items-center justify-between gap-2">
                    <span className="flex min-w-0 items-center gap-2">
                      <IconGitCommit size={14} className="shrink-0 text-muted-foreground" aria-hidden />
                      <span className="truncate text-body font-medium text-foreground">{proj.name}</span>
                      {proj.branch ? <Badge tone="neutral">{proj.branch}</Badge> : null}
                    </span>
                    <span className="shrink-0 text-caption font-medium tabular-nums text-foreground">{`${proj.commits} 次提交`}</span>
                  </div>
                  {proj.recent.length ? (
                    <ul className="flex flex-col gap-0.5 pl-5 text-caption text-muted-foreground">
                      {proj.recent.slice(0, 3).map(item => (
                        <li key={item.hash} className="flex min-w-0 items-baseline gap-2">
                          <code className="shrink-0 font-mono text-micro">{item.hash}</code>
                          <span className="min-w-0 truncate">{item.subject}</span>
                        </li>
                      ))}
                    </ul>
                  ) : null}
                </div>
              ))}
            </div>
          ) : (
            <EmptyState message="该时段内暂未发现新的本地 Git 提交。" />
          )}
        </section>

        <section className="flex flex-col gap-2">
          <h3 className="text-caption font-semibold text-foreground">{"模型与工具分布"}</h3>
          {stats.topModels.length ? (
            <div className="flex flex-col gap-1 rounded-xl bg-surface-2 p-2">
              {stats.topModels.map(m => {
                const hit = m.cacheable > 0 ? Math.round((m.cacheRead / m.cacheable) * 100) : null;
                return (
                  <div key={`${m.provider}:${m.model}`} className="flex items-center justify-between gap-3 rounded-lg px-2.5 py-1.5 text-caption">
                    <span className="min-w-0 flex-1 truncate font-medium text-foreground">{m.model}</span>
                    <span className="shrink-0 tabular-nums text-muted-foreground">{formatTokens(m.tokens)}</span>
                    <span className="w-16 shrink-0 text-right tabular-nums text-muted-foreground">{hit !== null ? `${hit}% 缓存` : "—"}</span>
                    <span className="w-20 shrink-0 text-right font-medium tabular-nums text-foreground">{m.costLower !== null ? formatUsd(m.costLower) : "未定价"}</span>
                  </div>
                );
              })}
            </div>
          ) : (
            <EmptyState message="该时段内暂无模型用量记录。" />
          )}
          {stats.topAgents.length ? (
            <div className="flex flex-wrap items-center gap-2 pt-1 text-caption text-muted-foreground">
              {stats.topAgents.map(a => (
                <Badge key={a.agent} tone="neutral">
                  {`${catalog[a.agent]?.name ?? a.agent} · ${formatTokens(a.tokens)}`}
                </Badge>
              ))}
            </div>
          ) : null}
        </section>
      </div>
    </Sheet>
  );
}
