import { useEffect, useMemo, useRef, useState } from "react";
import { IconArrowDown, IconArrowUp, IconArrowUpRight, IconChevronLeft, IconChevronRight, IconHelpCircle } from "@tabler/icons-react";
import { AgentFilter, AgentMark, Badge, Breakdown, Button, Card, CodeBlock, Collapse, CopyButton, EmptyState, IconButton, PillToggle, Reveal, SearchField, Segmented, Select, Sheet, StackBar, Value, type BreakdownPart } from "@ui/kit";
import { getGlobals, showView } from "@ui/data";
import type { RequestLogAnomaly, RequestLogRow, RequestLogSortBy, RequestLogSortDir, RequestLogsPage } from "@ui/data/types";
import { useUsageHost } from "@ui/data/usage-host";
import { useCostHost } from "@ui/data/cost-host";
import { formatTps, requestDecodeTileTooltip, requestE2eTileTooltip, requestSpeedTooltip } from "../perf-card";

const PAGE_SIZE = 50;

function formatTokenCount(n: number | null): string {
  if (n === null || !Number.isFinite(n)) return "—";
  if (n >= 1e9) return (n / 1e9).toFixed(2) + "B";
  if (n >= 1e6) return (n / 1e6).toFixed(2) + "M";
  if (n >= 1e4) return (n / 1e3).toFixed(1) + "K";
  return n.toLocaleString();
}

function formatSingleUsd(v: number): string {
  if (!Number.isFinite(v)) return "—";
  if (v === 0) return "$0.00";
  if (v < 0.0001) return "<$0.0001";
  return v >= 1 ? "$" + v.toFixed(2) : "$" + v.toFixed(4);
}

function formatPerMillionUsd(usd: number, tokens: number): string | null {
  if (!Number.isFinite(usd) || !Number.isFinite(tokens) || tokens <= 0 || usd < 0) return null;
  const rate = (usd / tokens) * 1e6;
  if (!Number.isFinite(rate)) return null;
  return rate >= 10 ? `$${rate.toFixed(2)}/1M` : rate >= 0.01 ? `$${rate.toFixed(3)}/1M` : `$${rate.toFixed(4)}/1M`;
}

function formatRateCompact(tps: number | null): string | null {
  if (tps === null || !Number.isFinite(tps) || tps <= 0) return null;
  if (tps >= 1000) return `≈ ${(tps / 1000).toFixed(1)}K tok/s`;
  if (tps >= 10) return `≈ ${Math.round(tps)} tok/s`;
  return `≈ ${tps.toFixed(1)} tok/s`;
}

function formatQualityLabel(row: RequestLogRow): string {
  const q = row.measurementQuality || row.quality || "";
  if (q === "measured") return "实测";
  if (q === "estimated") return "估算";
  if (q === "partial") return "部分观测";
  return q || "本地记录";
}

function formatEntryLabel(entry: string | null | undefined): string | null {
  if (!entry) return null;
  const k = entry.trim().toLowerCase();
  if (!k || k === "unknown") return null;
  if (k === "desktop") return "桌面客户端";
  if (k === "cli") return "命令行";
  if (k === "ide") return "编辑器";
  if (k === "sdk") return "SDK";
  if (k === "web") return "网页端";
  if (k === "cursor-dashboard") return "Cursor 同步";
  return entry;
}

function formatAccountingLabel(kind: string | null | undefined): string | null {
  if (!kind) return null;
  if (kind === "turn") return "单轮记录";
  if (kind === "session-aggregate") return "会话汇总";
  return kind;
}

function formatPricingReason(reason: string | null | undefined): string {
  if (!reason) return "内置价目表";
  switch (reason) {
    case "priced":
      return "内置价目表精确匹配";
    case "unpriced":
    case "model-unpriced":
      return "模型未收录于内置价目表";
    case "unknown-tokens":
      return "部分 Token 分项未报告，按已知项估算";
    case "usage-conflict":
      return "同请求快照存在计量冲突";
    default:
      return reason;
  }
}

function promptInputTotal(row: RequestLogRow): number | null {
  if (row.inputUncached === null && row.cacheRead === null && row.cacheWrite === null) {
    return row.requestInputTokens ?? null;
  }
  return (row.inputUncached ?? 0) + (row.cacheRead ?? 0) + (row.cacheWrite ?? 0);
}

async function copyRequestText(text: string): Promise<boolean> {
  if (window.usageBridge?.copyText) {
    await window.usageBridge.copyText(text);
    return true;
  }
  if (navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text);
    return true;
  }
  return false;
}

function formatCost(lower: number | null, upper: number | null): string {
  if (lower === null || !Number.isFinite(lower)) return "未定价";
  const isRange = upper !== null && Number.isFinite(upper) && upper > lower + 1e-9;
  const fmt = (v: number, compactRange: boolean) =>
    v === 0
      ? "$0.00"
      : v < 0.0001
        ? "<$0.0001"
        : v >= 0.01 && (compactRange || v >= 1)
          ? "$" + v.toFixed(2)
          : "$" + v.toFixed(4);
  if (isRange) {
    const lo = fmt(lower, true);
    const hi = fmt(upper, true);
    return lo === hi ? fmt(lower, false) : lo + "–" + hi;
  }
  return fmt(lower, false);
}

function formatLocalDateTime(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso.replace("T", " ").slice(0, 19);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

function formatSeconds(ms: number | null): string | null {
  if (ms === null || !Number.isFinite(ms) || ms <= 0) return null;
  const s = ms / 1000;
  return s < 60 ? s.toFixed(1) + "s" : Math.floor(s / 60) + "m" + Math.round(s % 60) + "s";
}

function formatTimestamp(iso: string, today: string): { primary: string; secondary: string | null } {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return { primary: iso.slice(11, 19) || iso.slice(0, 16), secondary: null };
  const pad = (n: number) => String(n).padStart(2, "0");
  const dayStr = `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
  const timeStr = `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
  if (dayStr === today) return { primary: timeStr, secondary: null };
  return {
    primary: `${pad(date.getHours())}:${pad(date.getMinutes())}`,
    secondary: `${pad(date.getMonth() + 1)}/${pad(date.getDate())}`,
  };
}

function formatProvider(provider: string, entry: string | null): string {
  if (!provider || provider === "unknown") {
    return entry === "cursor-dashboard" ? "Cursor" : "本地记录";
  }
  return provider;
}

async function openRowInSessions(row: RequestLogRow) {
  const host = window.sessionsHost;
  showView("sessions");
  if (row.sessionKey && host) {
    try {
      await host.ensure("all");
      const list = host.get().all ?? host.get().list;
      const found = list?.sessions.find(s => s.key === row.sessionKey);
      if (found && host.readable(found.agent)) {
        host.read({ ...found, focusTime: row.timestamp });
        return;
      }
      if (found) {
        host.drillDown(found.agent, "all", found.title || found.project || "");
        return;
      }
    } catch {
      // Fall through to filtered session list below.
    }
  }
  if (host) {
    host.read(null);
    host.drillDown(row.agent, "all", row.sessionTitle || row.project || "");
  } else {
    window.sessionsUi?.drillDown(row.agent, "all", row.sessionTitle || row.project || "");
  }
}

function rowBreakdownParts(row: RequestLogRow): BreakdownPart[] {
  const totalKnown = (row.inputUncached ?? 0) + (row.output ?? 0) + (row.cacheRead ?? 0) + (row.cacheWrite ?? 0);
  const shareOf = (v: number | null) => v !== null && totalKnown > 0 ? v / totalKnown : null;
  return [
    {
      key: "input",
      label: "输入",
      tone: "vivid:input",
      share: shareOf(row.inputUncached),
      value: <Value className="inline-block min-w-16 text-right" value={row.inputUncached !== null ? row.inputUncached.toLocaleString() : null} unknown="未报告" />,
    },
    {
      key: "output",
      label: "输出",
      note: row.reasoning && row.reasoning > 0 ? `含推理 ${row.reasoning.toLocaleString()}` : undefined,
      tone: "vivid:output",
      share: shareOf(row.output),
      value: <Value className="inline-block min-w-16 text-right" value={row.output !== null ? row.output.toLocaleString() : null} unknown="未报告" />,
    },
    {
      key: "cacheRead",
      label: "缓存读取",
      note: row.cacheHitPct !== null ? `命中 ${row.cacheHitPct}%` : undefined,
      tone: "vivid:read",
      share: shareOf(row.cacheRead),
      value: <Value className="inline-block min-w-16 text-right" value={row.cacheRead !== null ? row.cacheRead.toLocaleString() : null} unknown="未报告" />,
    },
    {
      key: "cacheWrite",
      label: "缓存写入",
      tone: "vivid:write",
      share: shareOf(row.cacheWrite),
      value: <Value className="inline-block min-w-16 text-right" value={row.cacheWrite !== null ? row.cacheWrite.toLocaleString() : null} unknown="未报告" />,
    },
  ];
}

export function RequestLogsPane({ active }: { active: boolean }) {
  const usageHost = useUsageHost(active);
  const costHost = useCostHost(active);
  const uState = usageHost.get().state;
  const today = costHost.today();
  const catalog = getGlobals().agentCatalog.agents;

  const [search, setSearch] = useState("");
  const [debouncedSearch, setDebouncedSearch] = useState("");
  const [sortBy, setSortBy] = useState<RequestLogSortBy>("time");
  const [sortDir, setSortDir] = useState<RequestLogSortDir>("desc");
  const [anomaly, setAnomaly] = useState<RequestLogAnomaly>("all");
  const [page, setPage] = useState(1);
  const [data, setData] = useState<RequestLogsPage | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [refreshTick, setRefreshTick] = useState(0);
  const [inspected, setInspected] = useState<RequestLogRow | null>(null);
  const [rawFieldsOpen, setRawFieldsOpen] = useState(false);
  const reqIdRef = useRef(0);

  useEffect(() => {
    setRawFieldsOpen(false);
  }, [inspected?.id]);

  useEffect(() => {
    const timer = setTimeout(() => {
      setDebouncedSearch(search.trim());
      setPage(1);
    }, 180);
    return () => clearTimeout(timer);
  }, [search]);

  useEffect(() => {
    setPage(1);
  }, [uState.agent, uState.model, uState.period, uState.selectedDay, sortBy, sortDir, anomaly]);

  useEffect(() => {
    if (!active) return;
    const onUpdate = () => setRefreshTick(t => t + 1);
    window.addEventListener("usage-data-change", onUpdate);
    return () => window.removeEventListener("usage-data-change", onUpdate);
  }, [active]);

  useEffect(() => {
    if (!active) return;
    const fn = window.usageBridge?.requestLogs;
    if (!fn) {
      const sampleRows: RequestLogRow[] = [];
      const usageRows = window.usageData?.rows?.() ?? [];
      const seenAgents = new Map<string, number>();
      const needle = debouncedSearch.trim().toLowerCase();
      for (const row of usageRows.slice(0, 60)) {
        if (uState.agent !== "all" && row.agent !== uState.agent) continue;
        if (uState.model !== "all" && row.model !== uState.model) continue;
        if (uState.selectedDay && row.date !== uState.selectedDay) continue;
        if (needle && !`${row.agent} ${row.model} ${row.provider}`.toLowerCase().includes(needle)) continue;
        seenAgents.set(row.agent, (seenAgents.get(row.agent) ?? 0) + 1);
        if (sampleRows.length >= 12) continue;
        const idx = sampleRows.length;
        const denom = (row.inputUncached ?? 0) + (row.cacheRead ?? 0);
        const hit = row.inputUncached !== null && row.cacheRead !== null && denom > 0 ? Math.round((row.cacheRead / denom) * 100) : null;
        const out = Math.max(120, Math.round((row.output ?? 800) / Math.max(1, row.records)));
        const firstTokenMs = 680 + idx * 95;
        const durationMs = firstTokenMs + Math.round((out / (52 + (idx % 4) * 14)) * 1000);
        const e2eTps = Math.round((out / (durationMs / 1000)) * 10) / 10;
        const decodeTps = durationMs - firstTokenMs >= 1000 ? Math.round((out / ((durationMs - firstTokenMs) / 1000)) * 10) / 10 : null;
        const estCost = row.estimatedCostUsd !== null ? row.estimatedCostUsd / Math.max(1, row.records) : null;
        const estUpper = row.estimatedCostUpperUsd !== null ? row.estimatedCostUpperUsd / Math.max(1, row.records) : null;
        const sampleInput = row.inputUncached !== null ? Math.round(row.inputUncached / Math.max(1, row.records)) : null;
        const sampleCacheRead = row.cacheRead !== null ? Math.round(row.cacheRead / Math.max(1, row.records)) : null;
        const sampleCacheWrite = row.cacheWrite !== null ? Math.round(row.cacheWrite / Math.max(1, row.records)) : null;
        const wIn = Math.max(0, sampleInput ?? 0) * 1.0;
        const wOut = Math.max(0, out) * 5.0;
        const wRead = Math.max(0, sampleCacheRead ?? 0) * 0.1;
        const wWrite = Math.max(0, sampleCacheWrite ?? 0) * 1.25;
        const wSum = wIn + wOut + wRead + wWrite;
        const sampleCostParts = estCost !== null && wSum > 0 ? {
          inputUncached: estCost * (wIn / wSum),
          output: estCost * (wOut / wSum),
          cacheRead: estCost * (wRead / wSum),
          cacheWrite: estCost * (wWrite / wSum),
        } : null;
        sampleRows.push({
          id: `demo-req-${row.date}-${row.agent}-${idx}`,
          timestamp: `${row.date}T${String(10 + (idx % 12)).padStart(2, "0")}:${String((idx * 11) % 60).padStart(2, "0")}:18.000Z`,
          agent: row.agent,
          provider: row.provider || "示例服务",
          model: row.model,
          entry: row.entry && row.entry !== "unknown" ? row.entry : "desktop",
          sessionKey: null,
          quality: "measured",
          usageConflict: false,
          inputUncached: sampleInput,
          output: out,
          reasoning: row.reasoning !== null ? Math.round(row.reasoning / Math.max(1, row.records)) : null,
          cacheRead: sampleCacheRead,
          cacheWrite: sampleCacheWrite,
          totalTokens: Math.max(1, Math.round(row.totalTokens / Math.max(1, row.records))),
          cacheHitPct: hit,
          costLower: estCost,
          costUpper: estUpper,
          costParts: sampleCostParts,
          costSavings: estCost !== null && sampleCacheRead && sampleCacheRead > 0 ? estCost * 1.4 : null,
          pricingReason: estCost !== null ? "priced" : "unpriced",
          firstTokenMs,
          durationMs,
          decodeTps,
          e2eTps,
        });
      }
      const filteredDemo = sampleRows.filter(r => {
        if (anomaly === "slow") return (r.durationMs ?? 0) > 15_000;
        if (anomaly === "lowCache") return r.cacheHitPct !== null && r.cacheHitPct < 50;
        if (anomaly === "highTokens") return r.totalTokens >= 100_000;
        if (anomaly === "unpriced") return r.costLower === null;
        if (anomaly === "conflict") return Boolean(r.usageConflict);
        return true;
      });
      const mul = sortDir === "asc" ? 1 : -1;
      filteredDemo.sort((a, b) => {
        const val = (r: RequestLogRow): number => {
          switch (sortBy) {
            case "cost": return r.costLower ?? -1;
            case "duration": return r.durationMs ?? -1;
            case "ttft": return r.firstTokenMs ?? -1;
            case "tokens": return r.totalTokens;
            case "cacheHit": return r.cacheHitPct ?? -1;
            default: return Date.parse(r.timestamp) || 0;
          }
        };
        return (val(a) - val(b)) * mul;
      });
      setData(filteredDemo.length ? {
        total: filteredDemo.length,
        page: 1,
        pageSize: PAGE_SIZE,
        totalPages: 1,
        providers: new Set(filteredDemo.map(r => r.provider)).size,
        models: new Set(filteredDemo.map(r => r.model)).size,
        agents: [...seenAgents.entries()].map(([id, count]) => ({ id, count })),
        rows: filteredDemo,
      } : {
        total: 0, page: 1, pageSize: PAGE_SIZE, totalPages: 1, providers: 0, models: 0,
        agents: [...seenAgents.entries()].map(([id, count]) => ({ id, count })),
        rows: [],
      });
      return;
    }
    const currentReq = ++reqIdRef.current;
    setLoading(true);
    setError(null);
    void fn({
      agent: uState.agent,
      model: uState.model !== "all" ? uState.model : undefined,
      search: debouncedSearch || undefined,
      period: uState.period,
      day: uState.selectedDay ?? undefined,
      sortBy,
      sortDir,
      anomaly: anomaly === "all" ? undefined : anomaly,
      page,
      pageSize: PAGE_SIZE,
    })
      .then(result => {
        if (currentReq !== reqIdRef.current) return;
        setData(result);
        setLoading(false);
      })
      .catch(() => {
        if (currentReq !== reqIdRef.current) return;
        setError("读取请求日志失败，请重试。");
        setLoading(false);
      });
  }, [active, uState.agent, uState.model, uState.period, uState.selectedDay, debouncedSearch, sortBy, sortDir, anomaly, page, refreshTick]);

  const agentOptions = useMemo(() => {
    const recorded = new Set((data?.agents ?? []).map(f => f.id));
    return Object.entries(catalog)
      .filter(([, meta]) => !meta.quotaOnly)
      .map(([id, meta]) => ({
        id,
        name: meta.name,
        recorded: recorded.has(id),
      }));
  }, [catalog, data?.agents]);

  const inspectedAnalysis = useMemo(() => {
    if (!inspected) return null;
    const promptTokens = promptInputTotal(inspected);
    const ttftMs = inspected.firstTokenMs !== null && inspected.firstTokenMs > 0 ? inspected.firstTokenMs : null;
    const durMs = inspected.durationMs !== null && inspected.durationMs > 0 ? inspected.durationMs : null;
    const decodeMs = ttftMs !== null && durMs !== null && durMs >= ttftMs ? durMs - ttftMs : null;
    const ttftShare = ttftMs !== null && durMs !== null && durMs > 0 ? Math.min(1, Math.max(0, ttftMs / durMs)) : null;
    const decodeShare = ttftShare !== null ? Math.max(0, 1 - ttftShare) : null;
    const prefillTps =
      promptTokens !== null && promptTokens > 0 && ttftMs !== null && ttftMs >= 100
        ? promptTokens / (ttftMs / 1000)
        : null;
    const ioRatio =
      promptTokens !== null && promptTokens > 0 && inspected.output !== null && inspected.output > 0
        ? promptTokens / inspected.output
        : null;
    const reasoningSharePct =
      inspected.reasoning !== null && inspected.reasoning > 0 && inspected.output !== null && inspected.output > 0
        ? Math.min(100, (inspected.reasoning / inspected.output) * 100)
        : null;
    const effectiveRate =
      inspected.costLower !== null && inspected.totalTokens > 0
        ? formatPerMillionUsd(inspected.costLower, inspected.totalTokens)
        : null;
    const savings =
      inspected.costSavings !== null && inspected.costSavings !== undefined && Number.isFinite(inspected.costSavings) && inspected.costSavings > 0.00005
        ? inspected.costSavings
        : null;
    const uncachedBaseline =
      savings !== null && inspected.costLower !== null && inspected.costLower >= 0
        ? inspected.costLower + savings
        : null;
    const savingsPct =
      savings !== null && uncachedBaseline !== null && uncachedBaseline > 0
        ? Math.round((savings / uncachedBaseline) * 100)
        : null;

    // Context growth compared to the immediately preceding request in the same session (within current loaded window).
    let sessionContextDelta: number | null = null;
    if (inspected.sessionKey && data?.rows?.length) {
      const idx = data.rows.findIndex(r => r.id === inspected.id);
      if (idx >= 0) {
        const prev = data.rows.slice(idx + 1).find(r => r.sessionKey === inspected.sessionKey);
        if (prev) {
          const curCtx = promptTokens ?? inspected.totalTokens;
          const prevCtx = promptInputTotal(prev) ?? prev.totalTokens;
          if (curCtx > 0 && prevCtx > 0) {
            sessionContextDelta = curCtx - prevCtx;
          }
        }
      }
    }

    const parts = inspected.costParts ?? null;
    const partsTotal = parts
      ? parts.inputUncached + parts.output + parts.cacheRead + parts.cacheWrite
      : 0;
    const costRows = parts && partsTotal > 0 ? [
      { key: "inputUncached", label: "未缓存输入", usd: parts.inputUncached, tokens: inspected.inputUncached },
      { key: "cacheRead", label: "缓存读取", usd: parts.cacheRead, tokens: inspected.cacheRead },
      { key: "cacheWrite", label: "缓存写入", usd: parts.cacheWrite, tokens: inspected.cacheWrite },
      { key: "output", label: inspected.reasoning && inspected.reasoning > 0 ? "输出（含推理）" : "输出", usd: parts.output, tokens: inspected.output },
    ].filter(item => item.usd > 1e-9 && (item.tokens === null || item.tokens > 0)) : [];

    const rawSnapshot = JSON.stringify({
      id: inspected.id,
      timestamp: inspected.timestamp,
      agent: inspected.agent,
      provider: inspected.provider,
      model: inspected.model,
      entry: inspected.entry,
      quality: inspected.measurementQuality ?? inspected.quality ?? null,
      accountingKind: inspected.accountingKind ?? null,
      serviceTier: inspected.serviceTier ?? null,
      usageConflict: Boolean(inspected.usageConflict),
      tokens: {
        total: inspected.totalTokens,
        promptInput: promptTokens,
        inputUncached: inspected.inputUncached,
        cacheRead: inspected.cacheRead,
        cacheWrite: inspected.cacheWrite,
        cacheWrite1h: inspected.cacheWrite1h ?? null,
        output: inspected.output,
        reasoning: inspected.reasoning,
        cacheHitPct: inspected.cacheHitPct,
      },
      timing: {
        firstTokenMs: inspected.firstTokenMs,
        durationMs: inspected.durationMs,
        decodeMs,
        e2eTps: inspected.e2eTps,
        decodeTps: inspected.decodeTps,
      },
      cost: {
        lowerUsd: inspected.costLower,
        upperUsd: inspected.costUpper,
        savingsUsd: inspected.costSavings ?? null,
        parts: inspected.costParts ?? null,
        pricingReason: inspected.pricingReason ?? null,
        lowerBound: Boolean(inspected.pricingLowerBound),
        fallback: Boolean(inspected.pricingFallback),
      },
    }, null, 2);

    return {
      promptTokens,
      ttftMs,
      durMs,
      decodeMs,
      ttftShare,
      decodeShare,
      prefillTps,
      ioRatio,
      reasoningSharePct,
      effectiveRate,
      savings,
      uncachedBaseline,
      savingsPct,
      sessionContextDelta,
      partsTotal,
      costRows,
      rawSnapshot,
    };
  }, [inspected, data?.rows]);

  return (
    <div className="flex min-w-0 flex-col gap-4" data-request-logs>
      <div className="flex flex-col gap-3" data-request-logs-filters>
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="max-w-full">
            <AgentFilter
              size="compact"
              display="icon"
              aria-label="按 Agent 筛选请求日志"
              value={uState.agent}
              onChange={id => usageHost.set({ agent: id })}
              agents={agentOptions}
            />
          </div>
          <div className="ml-auto flex shrink-0 items-center gap-1.5" data-request-logs-sort>
            <Select
              value={sortBy}
              onChange={v => setSortBy(v as RequestLogSortBy)}
              aria-label="请求日志排序方式"
              options={[
                { value: "time", label: "按时间" },
                { value: "cost", label: "按费用" },
                { value: "duration", label: "按总耗时" },
                { value: "ttft", label: "按首字耗时" },
                { value: "tokens", label: "按 Token" },
                { value: "cacheHit", label: "按缓存命中率" },
              ]}
            />
            <IconButton
              icon={sortDir === "desc" ? IconArrowDown : IconArrowUp}
              size="compact"
              label={sortDir === "desc" ? "当前降序，点击切换升序" : "当前升序，点击切换降序"}
              onClick={() => setSortDir(d => (d === "desc" ? "asc" : "desc"))}
            />
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-3">
          <div className="min-w-52 flex-1">
            <SearchField
              variant="filled"
              value={search}
              onChange={setSearch}
              placeholder="筛选模型、供应商或应用…"
              aria-label="筛选请求日志"
            />
          </div>
          <div className="shrink-0" data-request-logs-anomalies>
            <Segmented
              size="compact"
              value={anomaly}
              onChange={v => setAnomaly(v as RequestLogAnomaly)}
              aria-label="按异常特征快速筛选"
              items={[
                { value: "all", label: "全部" },
                { value: "slow", label: "慢请求 >15s" },
                { value: "lowCache", label: "低缓存 <50%" },
                { value: "highTokens", label: "高耗 ≥100K" },
                { value: "unpriced", label: "未定价" },
                { value: "conflict", label: "计量冲突" },
              ]}
            />
          </div>
        </div>
      </div>

      <Card>
        <div className="flex min-w-0 flex-col gap-3">
          <div className="flex flex-wrap items-baseline justify-between gap-3">
            <div className="flex flex-wrap items-baseline gap-3 text-caption text-muted-foreground tabular-nums">
              <span className="text-body font-semibold text-foreground">请求记录</span>
              <span>{data ? `${data.total.toLocaleString()} 条` : "—"}</span>
              {data ? <span>{`${data.providers} 个供应商 · ${data.models} 个模型`}</span> : null}
            </div>
            <Reveal
              aria-label="速度说明"
              trigger={
                <span className="inline-flex items-center gap-1 text-micro text-muted-foreground">
                  <IconHelpCircle size={13} aria-hidden="true" />
                  <span>速度说明</span>
                </span>
              }
              content={
                <span className="flex max-w-64 flex-col gap-1 text-left">
                  <strong className="font-semibold text-foreground">生成速度</strong>
                  <span>按整次请求总耗时估算每秒输出量（含推理 Token）；点开请求可查看除去首字等待后的持续速度。</span>
                </span>
              }
            />
          </div>

          {error ? (
            <EmptyState message={error} />
          ) : !data && loading ? (
            <EmptyState message="正在加载请求日志…" />
          ) : !data || data.rows.length === 0 ? (
            <EmptyState message="当前筛选条件下没有可展示的请求记录。" />
          ) : (
            <div className="min-w-0" data-request-logs-table>
              <div className="request-logs-grid px-2 pb-2 text-caption font-medium text-muted-foreground">
                <span>时间</span>
                <span>应用与模型</span>
                <span className="text-right">输入 / 缓存</span>
                <span className="text-right">输出</span>
                <span className="request-logs-speed justify-end text-right">速度 / 耗时</span>
                <span className="text-right">估算</span>
              </div>
              <div className="flex flex-col gap-0.5">
                {data.rows.map(row => {
                  const ts = formatTimestamp(row.timestamp, today);
                  const ttft = formatSeconds(row.firstTokenMs);
                  const dur = formatSeconds(row.durationMs);
                  const primaryTps = formatTps(row.e2eTps);
                  const speedTip = requestSpeedTooltip(row);
                  const subtitle = [
                    costHost.model.agentName(row.agent),
                    formatProvider(row.provider, row.entry),
                    row.project || row.sessionTitle || null,
                  ].filter(Boolean).join(" · ");
                  const cacheText = row.cacheRead !== null && row.cacheRead > 0
                    ? `缓存 ${formatTokenCount(row.cacheRead)}${row.cacheHitPct !== null ? ` · ${Math.round(row.cacheHitPct)}%` : ""}`
                    : null;
                  return (
                    <div
                      key={row.id}
                      role="row"
                      tabIndex={0}
                      data-request-log-row={row.id}
                      onClick={event => {
                        if ((event.target as Element).closest("button, a")) return;
                        setInspected(row);
                      }}
                      onKeyDown={e => {
                        if (e.target !== e.currentTarget) return;
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          setInspected(row);
                        }
                      }}
                      className="request-logs-grid request-logs-row min-h-11 cursor-pointer rounded-xl px-2 py-1.5 text-caption tabular-nums outline-none focus-visible:ring-1 focus-visible:ring-ring"
                    >
                      <span className="flex min-w-0 flex-col leading-tight" title={row.timestamp}>
                        <span className="text-caption text-foreground tabular-nums">{ts.primary}</span>
                        {ts.secondary ? <span className="text-micro text-muted-foreground tabular-nums">{ts.secondary}</span> : null}
                      </span>
                      <span className="flex min-w-0 items-center gap-2.5">
                        <AgentMark agent={row.agent} variant="icon" size={20} />
                        <span className="flex min-w-0 flex-1 flex-col leading-tight">
                          <span className="truncate font-medium text-foreground" title={row.model}>{row.model}</span>
                          <span className="truncate text-micro text-muted-foreground" title={subtitle}>{subtitle}</span>
                        </span>
                      </span>
                      <span className="flex min-w-0 flex-col items-end text-right leading-tight">
                        <span className="text-foreground">{formatTokenCount(row.inputUncached)}</span>
                        {cacheText ? <span className="truncate text-micro text-muted-foreground">{cacheText}</span> : null}
                      </span>
                      <span className="flex min-w-0 flex-col items-end text-right leading-tight">
                        <span className="font-medium text-foreground">{formatTokenCount(row.output)}</span>
                        {row.reasoning !== null && row.reasoning > 0 ? (
                          <span className="text-micro text-muted-foreground">{"推理 " + formatTokenCount(row.reasoning)}</span>
                        ) : null}
                      </span>
                      <span className="request-logs-speed flex min-w-0 flex-col items-end text-right leading-tight" title={speedTip}>
                        {primaryTps !== null ? (
                          <span className="whitespace-nowrap text-foreground">
                            {primaryTps}
                          </span>
                        ) : (
                          <span className="text-muted-foreground">{"—"}</span>
                        )}
                        {ttft || dur ? (
                          <span className="whitespace-nowrap text-micro text-muted-foreground">
                            {[ttft ? `首字 ${ttft}` : null, dur ? `总 ${dur}` : null].filter(Boolean).join(" · ")}
                          </span>
                        ) : null}
                      </span>
                      <span className="flex min-w-0 items-center justify-end gap-1 overflow-hidden whitespace-nowrap">
                        <span
                          className={"min-w-0 truncate font-semibold " + (row.costLower === null ? "text-muted-foreground" : "text-foreground")}
                          title={formatCost(row.costLower, row.costUpper)}
                        >
                          {formatCost(row.costLower, row.costUpper)}
                        </span>
                        {row.sessionKey ? (
                          <IconButton
                            icon={IconArrowUpRight}
                            size="compact"
                            label="打开对应会话"
                            onClick={event => {
                              event.stopPropagation();
                              void openRowInSessions(row);
                            }}
                          />
                        ) : null}
                      </span>
                    </div>
                  );
                })}
              </div>
              {data.totalPages > 1 ? (
                <div className="mt-3 flex flex-wrap items-center justify-between gap-3 pt-2 text-caption text-muted-foreground">
                  <span className="tabular-nums">
                    {`第 ${data.page} / ${data.totalPages} 页 · 共 ${data.total.toLocaleString()} 条`}
                  </span>
                  <div className="flex items-center gap-2">
                    <Button
                      variant="secondary"
                      size="compact"
                      disabled={loading || data.page <= 1}
                      onClick={() => setPage(p => Math.max(1, p - 1))}
                    >
                      <span className="inline-flex items-center gap-1">
                        <IconChevronLeft size={14} aria-hidden="true" />
                        <span>上一页</span>
                      </span>
                    </Button>
                    <Button
                      variant="secondary"
                      size="compact"
                      disabled={loading || data.page >= data.totalPages}
                      onClick={() => setPage(p => Math.min(data.totalPages, p + 1))}
                    >
                      <span className="inline-flex items-center gap-1">
                        <span>下一页</span>
                        <IconChevronRight size={14} aria-hidden="true" />
                      </span>
                    </Button>
                  </div>
                </div>
              ) : null}
            </div>
          )}
        </div>
      </Card>

      <Sheet
        open={Boolean(inspected)}
        onOpenChange={open => { if (!open) setInspected(null); }}
        placement="right"
        floating
        dismissDrag
        scrollable
        size="sm"
        title={inspected?.model ?? "请求详情"}
        icon={inspected ? <AgentMark agent={inspected.agent} variant="icon" size={24} /> : undefined}
        subtitle={inspected ? `${costHost.model.agentName(inspected.agent)} · ${formatProvider(inspected.provider, inspected.entry)}` : undefined}
        footer={inspected ? (
          <div className="flex w-full items-center justify-between gap-2">
            <Button variant="ghost" size="compact" onClick={() => setInspected(null)}>{"关闭"}</Button>
            <Button
              variant="primary"
              size="compact"
              onClick={() => {
                const target = inspected;
                setInspected(null);
                void openRowInSessions(target);
              }}
            >
              {inspected.sessionKey ? "打开对应对话 ›" : "查看该 Agent 会话 ›"}
            </Button>
          </div>
        ) : undefined}
      >
        {inspected && inspectedAnalysis ? (
          <div className="flex flex-col gap-4" data-request-log-detail>
            {/* 1. Hero cost + savings + key tags */}
            <div className="flex flex-col gap-2">
              <div className="flex flex-wrap items-baseline justify-between gap-2">
                <div className="text-figure-md font-semibold text-foreground tabular-nums">
                  {formatCost(inspected.costLower, inspected.costUpper)}
                </div>
                {inspectedAnalysis.savings !== null ? (
                  <span className="rounded-lg bg-hover px-2 py-0.5 text-micro font-medium text-foreground tabular-nums" data-request-savings-pill>
                    {`缓存省 ${formatSingleUsd(inspectedAnalysis.savings)}${inspectedAnalysis.savingsPct !== null ? ` · -${inspectedAnalysis.savingsPct}%` : ""}`}
                  </span>
                ) : null}
              </div>
              <div className="flex flex-wrap gap-1.5">
                <Badge tone="neutral">{formatTokenCount(inspected.totalTokens) + " Token"}</Badge>
                {inspected.project ? <Badge tone="neutral">{inspected.project}</Badge> : null}
                {inspected.serviceTier && inspected.serviceTier !== "standard" ? (
                  <Badge tone="neutral">{`档位 ${inspected.serviceTier}`}</Badge>
                ) : null}
                {inspected.pricingLowerBound ? <Badge tone="warn">{"下界估算"}</Badge> : null}
                {inspected.pricingFallback ? <Badge tone="warn">{"回退单价"}</Badge> : null}
                {inspected.usageConflict ? <Badge tone="warn">{"计量冲突"}</Badge> : null}
              </div>
            </div>

            {/* 2. Latency & Throughput Anatomy */}
            <section className="flex flex-col gap-2.5" data-request-perf-section>
              <dl className="grid grid-cols-3 gap-2">
                <div className="flex flex-col gap-0.5 rounded-xl bg-hover px-2.5 py-2" title={requestE2eTileTooltip(inspected)}>
                  <dt className="text-micro text-muted-foreground">生成速度</dt>
                  <dd className="text-caption font-semibold text-foreground tabular-nums">
                    {formatTps(inspected.e2eTps) ?? "—"}
                  </dd>
                </div>
                <div className="flex flex-col gap-0.5 rounded-xl bg-hover px-2.5 py-2" title={requestDecodeTileTooltip(inspected)}>
                  <dt className="text-micro text-muted-foreground">持续速度</dt>
                  <dd className="text-caption font-semibold text-foreground tabular-nums">
                    {formatTps(inspected.decodeTps) ?? "—"}
                  </dd>
                </div>
                <div className="flex flex-col gap-0.5 rounded-xl bg-hover px-2.5 py-2">
                  <dt className="text-micro text-muted-foreground">首字 / 总耗时</dt>
                  <dd className="text-caption font-semibold text-foreground tabular-nums">
                    {[formatSeconds(inspected.firstTokenMs) ?? "—", formatSeconds(inspected.durationMs) ?? "—"].join(" / ")}
                  </dd>
                </div>
              </dl>

              {inspectedAnalysis.ttftShare !== null && inspectedAnalysis.decodeShare !== null ? (
                <div className="flex flex-col gap-1.5 rounded-xl bg-hover px-3 py-2.5" data-request-latency-bar>
                  <div className="flex items-baseline justify-between gap-2 text-micro">
                    <span className="font-medium text-foreground">{"耗时构成"}</span>
                    <span className="text-muted-foreground tabular-nums">
                      {`首字等待 ${Math.round(inspectedAnalysis.ttftShare * 100)}% · 流式生成 ${Math.round(inspectedAnalysis.decodeShare * 100)}%`}
                    </span>
                  </div>
                  <StackBar
                    variant="continuous"
                    height={6}
                    aria-label="首字等待与流式生成耗时占比"
                    segments={[
                      {
                        key: "ttft",
                        value: inspectedAnalysis.ttftShare,
                        tone: "vivid:read",
                        label: `首字等待 ${formatSeconds(inspectedAnalysis.ttftMs) ?? "—"}`,
                      },
                      {
                        key: "decode",
                        value: inspectedAnalysis.decodeShare,
                        tone: "vivid:output",
                        label: `流式生成 ${formatSeconds(inspectedAnalysis.decodeMs) ?? "—"}`,
                      },
                    ]}
                  />
                  <div className="flex flex-wrap items-center justify-between gap-2 text-micro text-muted-foreground tabular-nums">
                    <span>{`首字等待 ${formatSeconds(inspectedAnalysis.ttftMs) ?? "—"}`}</span>
                    <span>{`流式生成 ${formatSeconds(inspectedAnalysis.decodeMs) ?? "—"}`}</span>
                  </div>
                </div>
              ) : null}

              {(inspectedAnalysis.prefillTps !== null ||
                inspectedAnalysis.ioRatio !== null ||
                inspectedAnalysis.effectiveRate !== null ||
                inspectedAnalysis.sessionContextDelta !== null) ? (
                <dl className="flex flex-col gap-1.5 border-t border-border/30 pt-2.5 text-micro">
                  {inspectedAnalysis.prefillTps !== null ? (
                    <div className="flex items-baseline justify-between gap-3">
                      <dt className="shrink-0 text-muted-foreground">{"等效预填充速率"}</dt>
                      <dd className="font-medium text-foreground tabular-nums">{formatRateCompact(inspectedAnalysis.prefillTps)}</dd>
                    </div>
                  ) : null}
                  {inspectedAnalysis.ioRatio !== null ? (
                    <div className="flex items-baseline justify-between gap-3">
                      <dt className="shrink-0 text-muted-foreground">{"输入 / 输出比"}</dt>
                      <dd className="font-medium text-foreground tabular-nums">
                        {`${inspectedAnalysis.ioRatio >= 100 ? Math.round(inspectedAnalysis.ioRatio) : inspectedAnalysis.ioRatio.toFixed(1)} : 1`}
                      </dd>
                    </div>
                  ) : null}
                  {inspectedAnalysis.effectiveRate !== null ? (
                    <div className="flex items-baseline justify-between gap-3">
                      <dt className="shrink-0 text-muted-foreground">{"有效综合单价"}</dt>
                      <dd className="font-medium text-foreground tabular-nums">{inspectedAnalysis.effectiveRate}</dd>
                    </div>
                  ) : null}
                  {inspectedAnalysis.sessionContextDelta !== null ? (
                    <div className="flex items-baseline justify-between gap-3">
                      <dt className="shrink-0 text-muted-foreground">{"较上轮上下文"}</dt>
                      <dd className="font-medium text-foreground tabular-nums">
                        {(inspectedAnalysis.sessionContextDelta >= 0 ? "+" : "-") + formatTokenCount(Math.abs(inspectedAnalysis.sessionContextDelta))}
                      </dd>
                    </div>
                  ) : null}
                </dl>
              ) : null}
            </section>

            {/* 3. Token Breakdown + Reasoning & Context Sub-Metrics */}
            <section className="flex flex-col gap-2 border-t border-border/30 pt-3.5" data-request-token-section>
              <div className="flex items-baseline justify-between gap-2">
                <h3 className="text-caption font-semibold text-foreground">{"Token 构成"}</h3>
                <span className="text-micro text-muted-foreground tabular-nums">{inspected.totalTokens.toLocaleString() + " Token"}</span>
              </div>
              <Breakdown parts={rowBreakdownParts(inspected)} compact aria-label="本次请求的 Token 构成" />

              {(inspectedAnalysis.promptTokens !== null ||
                (inspected.reasoning !== null && inspected.reasoning > 0) ||
                (inspected.cacheWrite1h !== null && inspected.cacheWrite1h !== undefined && inspected.cacheWrite1h > 0)) ? (
                <dl className="flex flex-col gap-1.5 rounded-xl bg-hover px-3 py-2 text-micro">
                  {inspectedAnalysis.promptTokens !== null ? (
                    <div className="flex items-baseline justify-between gap-2">
                      <dt className="text-muted-foreground">{"输入上下文总计"}</dt>
                      <dd className="font-medium text-foreground tabular-nums">
                        {`${inspectedAnalysis.promptTokens.toLocaleString()} Token${inspected.cacheHitPct !== null ? ` · 缓存命中 ${inspected.cacheHitPct}%` : ""}`}
                      </dd>
                    </div>
                  ) : null}
                  {inspected.reasoning !== null && inspected.reasoning > 0 ? (
                    <div className="flex items-baseline justify-between gap-2" data-request-reasoning-row>
                      <dt className="text-muted-foreground">{"推理 / Thinking"}</dt>
                      <dd className="font-medium text-foreground tabular-nums">
                        {`${inspected.reasoning.toLocaleString()} Token${inspectedAnalysis.reasoningSharePct !== null ? ` · 占输出 ${inspectedAnalysis.reasoningSharePct.toFixed(1)}%` : ""}`}
                      </dd>
                    </div>
                  ) : null}
                  {inspected.cacheWrite1h !== null && inspected.cacheWrite1h !== undefined && inspected.cacheWrite1h > 0 ? (
                    <div className="flex items-baseline justify-between gap-2">
                      <dt className="text-muted-foreground">{"1h 扩展缓存写入"}</dt>
                      <dd className="font-medium text-foreground tabular-nums">{`${inspected.cacheWrite1h.toLocaleString()} Token`}</dd>
                    </div>
                  ) : null}
                </dl>
              ) : null}
            </section>

            {/* 4. Cost Attribution & Cache Savings */}
            <section className="flex flex-col gap-2 border-t border-border/30 pt-3.5" data-request-cost-section>
              <div className="flex items-baseline justify-between gap-2">
                <h3 className="text-caption font-semibold text-foreground">{"费用拆解"}</h3>
                <span className="text-micro text-muted-foreground">
                  {formatPricingReason(inspected.pricingReason)}
                </span>
              </div>
              {inspectedAnalysis.costRows.length > 0 ? (
                <div className="flex flex-col gap-1.5 text-caption">
                  {inspectedAnalysis.costRows.map(item => {
                    const pct = inspectedAnalysis.partsTotal > 0 ? Math.round((item.usd / inspectedAnalysis.partsTotal) * 100) : 0;
                    const unit = item.tokens !== null && item.tokens > 0 ? formatPerMillionUsd(item.usd, item.tokens) : null;
                    return (
                      <div key={item.key} className="flex items-baseline justify-between gap-3">
                        <span className="min-w-0 truncate text-muted-foreground">{item.label}</span>
                        <span className="flex shrink-0 items-baseline gap-2 tabular-nums">
                          {unit ? <span className="text-micro text-muted-foreground">{unit}</span> : null}
                          <span className="w-8 text-right text-micro text-muted-foreground">{`${pct}%`}</span>
                          <span className="min-w-16 text-right font-medium text-foreground">{formatSingleUsd(item.usd)}</span>
                        </span>
                      </div>
                    );
                  })}
                  {inspectedAnalysis.savings !== null && inspectedAnalysis.uncachedBaseline !== null ? (
                    <div className="mt-1 flex items-baseline justify-between gap-3 border-t border-border/25 pt-1.5 text-micro tabular-nums">
                      <span className="text-muted-foreground">
                        {`无缓存等效 ${formatSingleUsd(inspectedAnalysis.uncachedBaseline)}`}
                      </span>
                      <span className="font-medium text-foreground">
                        {`净省 ${formatSingleUsd(inspectedAnalysis.savings)}${inspectedAnalysis.savingsPct !== null ? ` (${inspectedAnalysis.savingsPct}%)` : ""}`}
                      </span>
                    </div>
                  ) : null}
                </div>
              ) : (
                <p className="text-micro text-muted-foreground">
                  {inspected.costLower === null
                    ? "当前模型未匹配到内置单价，保持「未定价」且不按零费用估算。"
                    : "该记录缺少按项计价明细，仅展示总估算费用。"}
                </p>
              )}
            </section>

            {/* 5. Provenance & Diagnostics */}
            <section className="flex flex-col gap-1.5 border-t border-border/30 pt-3.5 text-caption" data-request-provenance-section>
              <h3 className="pb-0.5 text-caption font-semibold text-foreground">{"请求溯源"}</h3>
              <div className="flex items-baseline justify-between gap-3">
                <span className="shrink-0 text-muted-foreground">{"请求时间"}</span>
                <span className="text-foreground tabular-nums">{formatLocalDateTime(inspected.timestamp)}</span>
              </div>
              {inspected.sessionTitle ? (
                <div className="flex items-baseline justify-between gap-3">
                  <span className="shrink-0 text-muted-foreground">{"所属会话"}</span>
                  <span className="min-w-0 truncate text-right text-foreground" title={inspected.sessionTitle}>
                    {inspected.sessionTitle}
                  </span>
                </div>
              ) : null}
              {inspected.cwd ? (
                <div className="flex items-baseline justify-between gap-3">
                  <span className="shrink-0 text-muted-foreground">{"工作目录"}</span>
                  <span className="min-w-0 truncate text-right font-mono text-micro text-foreground" title={inspected.cwd}>
                    {inspected.cwd}
                  </span>
                </div>
              ) : null}
              <div className="flex items-baseline justify-between gap-3">
                <span className="shrink-0 text-muted-foreground">{"采集口径"}</span>
                <span className="min-w-0 truncate text-right text-foreground">
                  {[formatQualityLabel(inspected), formatAccountingLabel(inspected.accountingKind), formatEntryLabel(inspected.entry)]
                    .filter(Boolean)
                    .join(" · ")}
                </span>
              </div>
              <div className="flex items-center justify-between gap-3">
                <span className="shrink-0 text-muted-foreground">{"记录 ID"}</span>
                <span className="flex min-w-0 items-center gap-1">
                  <code className="max-w-44 truncate font-mono text-micro text-foreground" title={inspected.id}>
                    {inspected.id}
                  </code>
                  <CopyButton
                    label="复制记录 ID"
                    size="compact"
                    onCopy={() => copyRequestText(inspected.id)}
                  />
                </span>
              </div>

              <div className="pt-1">
                <div className="flex items-center justify-between gap-2">
                  <PillToggle
                    open={rawFieldsOpen}
                    onToggle={() => setRawFieldsOpen(v => !v)}
                    controls="request-log-raw-fields"
                  >
                    {"原始计量与计价字段"}
                  </PillToggle>
                  {rawFieldsOpen ? (
                    <CopyButton
                      label="复制诊断 JSON"
                      size="compact"
                      onCopy={() => copyRequestText(inspectedAnalysis.rawSnapshot)}
                    />
                  ) : null}
                </div>
                <Collapse open={rawFieldsOpen} id="request-log-raw-fields" aria-label="原始计量与计价字段">
                  <div className="pt-1.5">
                    <CodeBlock text={inspectedAnalysis.rawSnapshot} wrap={false} aria-label="原始计量字段 JSON" />
                  </div>
                </Collapse>
              </div>
            </section>
          </div>
        ) : null}
      </Sheet>
    </div>
  );
}
