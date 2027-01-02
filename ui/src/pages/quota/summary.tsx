import { useState } from "react";
import { IconAlertTriangle } from "@tabler/icons-react";
import { AgentMark, Badge, Button, Disclosure, Segmented } from "@ui/kit";
import { showView } from "@ui/data";
import { isInteractiveDemoMode } from "@ui/data/demo-mode";
import type { QuotaGrid, QuotaHost } from "@ui/data/quota-host";
import { QuotaFix, nameOf, quotaUi } from "./shared";

/** Connections that need the person: the repair each offers, and a walk through their cards. */
export function AttentionList({ host, grid, inline = false }: { host: QuotaHost; grid: QuotaGrid; inline?: boolean }) {
  const m = host.model;
  if (!grid.warned.length) return null;
  return <section className={"flex flex-col gap-1 " + (inline ? "" : "border-b border-border py-5")} aria-label="需要处理的连接" data-quota-attention>
    <div className="flex items-center justify-between gap-2 pb-2">
      <h2 className="inline-flex items-center gap-2 text-subtitle font-semibold text-foreground">需要处理<Badge tone="warn">{grid.warned.length}</Badge></h2>
      <span data-attention-next><Button variant="ghost" size="compact" onClick={() => quotaUi.locate("attention")}>定位下一张</Button></span>
    </div>
    {grid.warned.map(account => {
      const capability = grid.caps.find(item => item.provider === account.agent), reason = account.status.title || account.status.text;
      return <div key={account.id} className="flex min-h-12 items-center gap-3 border-b border-border py-2 last:border-b-0" data-attention-row={account.id}>
        <span className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-warn-soft text-warn-text"><IconAlertTriangle size={15} aria-hidden="true" /></span>
        <div className="flex min-w-0 flex-1 flex-col">
          <span className="truncate text-body font-medium text-foreground">
            {(() => {
              const title = nameOf(host, account.id, account.alias || capability?.name || account.agent);
              const obs = account.accountName || account.row?.accountName;
              return obs && obs.toLowerCase() !== title.toLowerCase() ? `${title} · ${obs}` : title;
            })()}
          </span>
          <span className="break-words text-caption text-muted-foreground" title={reason}>{m.brief(reason)}</span>
        </div>
        <QuotaFix host={host} account={account} capability={capability} />
      </div>;
    })}
  </section>;
}

// The website-session routes' notes say their interface may change; that label must stay visible.
const UNSTABLE = /可能变更/;
const FOLD_CONNECTABLE = 8;
/** The Agents without a quota connection, laid out as a crisp multi-column tile grid with grouped tabs and a quiet planned strip. */
export function IdleList({ host, grid, inline = false }: { host: QuotaHost; grid: QuotaGrid; inline?: boolean }) {
  const snapshot = host.get();
  const [expanded, setExpanded] = useState(false);
  const [group, setGroup] = useState<"all" | "coding" | "gateway">("all");
  if (!grid.visibleIdle.length) return null;

  const isConnectable = ({ capability }: QuotaGrid["visibleIdle"][number]) =>
    capability.provider === "codex" || (capability.mode !== "planned" && capability.adapters.length > 0);
  const codingConnectable = grid.visibleIdle.filter(entry => !entry.capability.quotaOnly && isConnectable(entry));
  const gatewayConnectable = grid.visibleIdle.filter(entry => Boolean(entry.capability.quotaOnly) && isConnectable(entry));
  const codingPlanned = grid.visibleIdle.filter(entry => !entry.capability.quotaOnly && !isConnectable(entry));
  const gatewayPlanned = grid.visibleIdle.filter(entry => Boolean(entry.capability.quotaOnly) && !isConnectable(entry));
  const allConnectable = [...codingConnectable, ...gatewayConnectable];
  const allPlanned = [...codingPlanned, ...gatewayPlanned];

  const hasBothGroups = (codingConnectable.length + codingPlanned.length) > 0 && (gatewayConnectable.length + gatewayPlanned.length) > 0;
  const activeGroup = hasBothGroups ? group : "all";
  const activeConnectable = activeGroup === "coding" ? codingConnectable : activeGroup === "gateway" ? gatewayConnectable : allConnectable;
  const activePlanned = activeGroup === "coding" ? codingPlanned : activeGroup === "gateway" ? gatewayPlanned : allPlanned;

  const shouldFold = inline && grid.live.length > 0 && activeConnectable.length > FOLD_CONNECTABLE && !expanded;
  const shownConnectable = shouldFold ? activeConnectable.slice(0, FOLD_CONNECTABLE) : activeConnectable;
  const hiddenCount = activeConnectable.length - shownConnectable.length;

  const renderTile = ({ key, capability }: QuotaGrid["visibleIdle"][number]) => {
    const codex = capability.provider === "codex", missing = codex && host.available && !snapshot.state.executableAvailable;
    // No explanatory small print (owner 2026-10-27): a tile keeps only a state (Codex CLI missing)
    // and the required non-public/unstable label of website-session routes (2026-10-20).
    const note = codex ? missing ? "未在默认位置找到 Codex CLI" : null : UNSTABLE.test(capability.login?.note ?? "") ? capability.login!.note! : null;
    return <article key={key} data-provider-row={capability.provider} data-quota-idle-agent={capability.provider}
      className="flex min-w-0 flex-col justify-between gap-3 rounded-2xl bg-card p-3.5 shadow-card">
      <div className="flex min-w-0 items-center gap-2.5">
        <span className="grid size-9 shrink-0 place-items-center rounded-xl bg-muted">
          <AgentMark agent={capability.provider} variant="icon" size={20} />
        </span>
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="truncate text-body font-semibold text-foreground">{nameOf(host, key, capability.name)}</span>
          {note ? <span className="line-clamp-1 text-caption text-muted-foreground" title={note}>{note}</span> : null}
        </div>
      </div>
      <div className="flex items-center justify-between gap-2 pt-0.5">
        <Button variant="ghost" size="compact" onClick={() => quotaUi.details(capability.provider)}>说明</Button>
        {missing ? <Button variant="secondary" size="compact" onClick={host.choose}>选择 codex.exe…</Button>
          : <span data-provider-connect><Button variant="secondary" size="compact" disabled={codex && !host.canAdd() && !isInteractiveDemoMode()} onClick={() => quotaUi.connect(capability.provider)}>{codex ? "连接 Codex" : "连接"}</Button></span>}
      </div>
    </article>;
  };

  const hasPlanned = allPlanned.some(({ capability }) => capability.mode === "planned");
  const activeHasPlanned = activePlanned.some(({ capability }) => capability.mode === "planned");
  const showSplitSections = activeGroup === "all" && !shouldFold && codingConnectable.length > 0 && gatewayConnectable.length > 0;
  const gridClass = inline
    ? "grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4"
    : "grid grid-cols-1 gap-2.5";

  return <section className={"flex flex-col gap-4 " + (inline ? "" : "py-5")} aria-labelledby="quotaIdleTitle" data-quota-idle>
    <div className="flex flex-wrap items-center justify-between gap-3">
      <h2 id="quotaIdleTitle" className="flex flex-wrap items-baseline gap-2 text-subtitle font-semibold text-foreground">
        <span>{grid.live.length ? "未连接" : "还没有连接额度"}</span>
        <span className="text-caption font-normal tabular-nums text-muted-foreground">
          {allConnectable.length + " 项可连接" + (allPlanned.length ? " · " + allPlanned.length + (hasPlanned ? " 项待接入" : " 项仅本地统计") : "")}
        </span>
      </h2>
      {hasBothGroups ? (
        <Segmented size="compact" value={activeGroup} onChange={next => { setGroup(next); setExpanded(true); }} aria-label="未连接分组" items={[
          { value: "all" as const, label: "全部", count: allConnectable.length },
          { value: "coding" as const, label: "编码 Agent", count: codingConnectable.length },
          { value: "gateway" as const, label: "API 与中转", count: gatewayConnectable.length },
        ]} />
      ) : null}
    </div>

    {showSplitSections ? (
      <div className="flex flex-col gap-5">
        <div className="flex flex-col gap-2.5" data-quota-idle-group="coding">
          <h3 className="flex items-baseline gap-2 text-caption font-semibold text-muted-foreground">
            <span>编码 Agent</span>
            <span className="font-normal tabular-nums">{codingConnectable.length}</span>
          </h3>
          <div className={gridClass}>{codingConnectable.map(renderTile)}</div>
        </div>
        <div className="flex flex-col gap-2.5" data-quota-idle-group="gateway">
          <h3 className="flex items-baseline gap-2 text-caption font-semibold text-muted-foreground">
            <span>API 平台与中转</span>
            <span className="font-normal tabular-nums">{gatewayConnectable.length}</span>
          </h3>
          <div className={gridClass}>{gatewayConnectable.map(renderTile)}</div>
        </div>
      </div>
    ) : shownConnectable.length ? (
      <div className={gridClass} data-quota-idle-group={activeGroup === "all" ? undefined : activeGroup}>
        {shownConnectable.map(renderTile)}
      </div>
    ) : null}

    {hiddenCount > 0 ? (
      <div>
        <Button variant="secondary" size="compact" onClick={() => setExpanded(true)}>
          {"展开其余 " + hiddenCount + " 项"}
        </Button>
      </div>
    ) : inline && grid.live.length > 0 && activeConnectable.length > FOLD_CONNECTABLE && expanded ? (
      <div>
        <Button variant="ghost" size="compact" onClick={() => setExpanded(false)}>收起部分卡片</Button>
      </div>
    ) : null}

    {activePlanned.length ? (
      <div data-quota-idle-planned>
        <Disclosure defaultOpen={activeConnectable.length === 0} summary={<span className="flex flex-wrap items-center gap-2 text-caption font-medium text-muted-foreground">
          <span>{activeHasPlanned ? "暂未开放额度接口" : "仅统计本地用量"}</span>
          <span className="tabular-nums">{activePlanned.length} 项</span>
          <span className="inline-flex items-center gap-1 opacity-85" aria-hidden="true">
            {activePlanned.slice(0, 6).map(({ key, capability }) => (
              <span key={key} className="inline-grid size-5 place-items-center rounded-lg bg-muted">
                <AgentMark agent={capability.provider} variant="icon" size={14} />
              </span>
            ))}
            {activePlanned.length > 6 ? <span className="text-micro tabular-nums">+{activePlanned.length - 6}</span> : null}
          </span>
        </span>}>
          <div className={"pt-2 " + (inline ? "grid grid-cols-1 gap-2.5 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4" : "flex flex-col gap-2")}>
            {activePlanned.map(({ key, capability }) => {
              const note = capability.mode === "planned" ? "读取待接入" : "仅统计本地用量";
              return <div key={key} data-provider-row={capability.provider} data-quota-idle-agent={capability.provider}
                className="flex min-w-0 items-center justify-between gap-2.5 rounded-xl bg-surface-2 px-3 py-2.5">
                <div className="flex min-w-0 items-center gap-2.5">
                  <span className="grid size-7 shrink-0 place-items-center rounded-lg bg-muted">
                    <AgentMark agent={capability.provider} variant="icon" size={16} />
                  </span>
                  <div className="flex min-w-0 flex-col">
                    <span className="truncate text-body font-medium text-foreground">{nameOf(host, key, capability.name)}</span>
                    <span className="truncate text-caption text-muted-foreground">{note}</span>
                  </div>
                </div>
                <Button variant="ghost" size="compact" onClick={() => quotaUi.details(capability.provider)}>说明</Button>
              </div>;
            })}
          </div>
        </Disclosure>
      </div>
    ) : null}
  </section>;
}

export function QuotaFootnote() {
  return <p className="flex flex-col items-start gap-2">
    <Button variant="ghost" size="compact" onClick={() => showView("sources")}>在 Agent 管理中查看全部</Button>
  </p>;
}

// The quota page's summary column (window-shell.js docks it in a wide window, floats it otherwise).
// It reads the same quota host as the page and reaches the page's sheets through quotaUi.
