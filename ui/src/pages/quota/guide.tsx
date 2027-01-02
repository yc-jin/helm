import { useCallback, useEffect, useMemo, useState } from "react";
import { IconArrowLeft, IconCheck, IconFolderPlus, IconPlugConnected, IconSparkles } from "@tabler/icons-react";
import { AccentProgressBar, AgentMark, Badge, Button, Disclosure, ScanPulseRow, SettingRow, Sheet, StepPills, StepStage, Switch, compactTokens, toast, type StepPillItem } from "@ui/kit";
import { getProjectBridge, showView, useSourcesHost, useWorkbenchExtensions, type AgentMcpStatus } from "@ui/data";
import { useDesktopShell } from "@ui/data/shell-host";
import { useUsage } from "@ui/data/widget-data";
import { useQuotaHost, type QuotaCapability, type QuotaHost } from "@ui/data/quota-host";
import { isInteractiveDemoMode } from "@ui/data/demo-mode";
import { openProductTour } from "../tour/trigger";
import { CodexConnectionBody, ProviderConnectionBody, type ConnectionSuccessInfo } from "./connections";

const CURRENT_ONBOARDING_VERSION = 2;

type Found = { agent: string; installed: boolean; files: number | null };
type Step = "discover" | "connect" | "done";

const OPEN_EVENT = "first-run-guide";
const SCAN_MARKS = ["codex", "claude", "antigravity", "cursor", "deepseek"] as const;
const STEP_LABELS: StepPillItem<Step>[] = [
  { id: "discover", label: "1. 发现本机" },
  { id: "connect", label: "2. 连接额度" },
  { id: "done", label: "3. 实时预览" },
];

export const openGuide = () => window.dispatchEvent(new Event(OPEN_EVENT));

/**
 * Single-container 3-step onboarding flow:
 * Step 1 (Discover): animated scan -> real local usage summary + discovered Agents.
 * Step 2 (Connect): in-place horizontal spring slide into the simplified connection form (no dialog swap!).
 * Step 3 (Done): live newly-connected account preview card + celebratory CheckMark + smooth entry.
 */
export function FirstRunGuide({ host: providedHost, away = false }: { host?: QuotaHost; connect?: (agent: string) => void; away?: boolean }) {
  const shell = useDesktopShell();
  const extensionsEnabled = useWorkbenchExtensions();
  const [asked, setAsked] = useState(false);
  const needsAutoGuide = Boolean(
    shell.state && (shell.state.needsOnboarding ?? shell.state.guided === false),
  );
  const wanted = asked || needsAutoGuide;

  const ownHost = useQuotaHost(Boolean(wanted && !providedHost));
  const host = providedHost ?? ownHost;
  const sources = useSourcesHost(wanted);
  const usage = useUsage(wanted);

  const [found, setFound] = useState<Found[] | null>(null);
  const [mcpAgents, setMcpAgents] = useState<AgentMcpStatus[]>([]);
  const [mcpBusyAgent, setMcpBusyAgent] = useState<string | null>(null);
  const [step, setStep] = useState<Step>("discover");
  const [direction, setDirection] = useState<1 | -1>(1);
  const [selectedAgent, setSelectedAgent] = useState<string | null>(null);
  const [justConnected, setJustConnected] = useState<ConnectionSuccessInfo | null>(null);

  useEffect(() => {
    if (!wanted || !extensionsEnabled) {
      setMcpAgents([]);
      return;
    }
    const bridge = getProjectBridge();
    if (!bridge?.meshSnapshot) return;
    let cancelled = false;
    void bridge.meshSnapshot().then(res => {
      if (!cancelled && res.ok) setMcpAgents(res.agents ?? []);
    }).catch(() => {});
    return () => { cancelled = true; };
  }, [wanted, extensionsEnabled]);

  const handleToggleMcp = useCallback(async (agent: AgentMcpStatus) => {
    const bridge = getProjectBridge();
    if (!bridge?.meshConnectMcp) return;
    setMcpBusyAgent(agent.agent);
    try {
      const repair = agent.health === "shadow_config" || agent.health === "stale_path";
      const next = repair ? true : !agent.mcpConnected;
      const res = await bridge.meshConnectMcp(agent.agent, next);
      if (res.ok) {
        setMcpAgents(prev =>
          res.agents && res.agents.length > 0
            ? res.agents
            : prev.map(a =>
                a.agent === agent.agent
                  ? { ...a, mcpConnected: next, health: next ? "connected" : "disconnected", healthDetail: null }
                  : a,
              ),
        );
        toast.show(
          repair
            ? `已修复 ${agent.label} MCP 配置`
            : next
              ? `已为 ${agent.label} 接入 Helm MCP`
              : `已断开 ${agent.label} MCP`,
        );
      } else {
        toast.show("配置未能写入，可稍后在看板「连接管理」重试", { tone: "warn" });
      }
    } catch {
      toast.show("配置未能写入，可稍后在看板「连接管理」重试", { tone: "warn" });
    } finally {
      setMcpBusyAgent(null);
    }
  }, []);

  useEffect(() => {
    const open = () => {
      setStep("discover");
      setDirection(-1);
      setSelectedAgent(null);
      setJustConnected(null);
      setAsked(true);
    };
    window.addEventListener(OPEN_EVENT, open);
    return () => window.removeEventListener(OPEN_EVENT, open);
  }, []);

  useEffect(() => {
    if (!wanted || found) return;
    if (window.usageBridge?.sources) {
      void window.usageBridge.sources()
        .then(value => setFound(value.sources as Found[]))
        .catch(() => setFound([]));
      return;
    }
    if (!isInteractiveDemoMode()) {
      setFound([]);
      return;
    }
    // Demo / browser preview: synthesize realistic discovered Agents from demo sources after a brief visual beat.
    const timer = setTimeout(() => {
      const demoSources = sources.get().discovery?.sources ?? [];
      if (demoSources.length) {
        setFound(demoSources.map(item => ({ agent: item.agent, installed: item.installed, files: item.files })));
      } else {
        setFound([
          { agent: "antigravity", installed: true, files: 24 },
          { agent: "codex", installed: true, files: 18 },
          { agent: "claude", installed: true, files: 12 },
          { agent: "deepseek", installed: true, files: 6 },
        ]);
      }
    }, 260);
    return () => clearTimeout(timer);
  }, [wanted, found, sources]);

  const finish = useCallback(() => {
    host.cancelProvider();
    void host.closeLogin();
    setAsked(false);
    setStep("discover");
    setSelectedAgent(null);
    setJustConnected(null);
    if (needsAutoGuide || shell.state?.guided === false) {
      shell.set({ guided: true, onboardingVersion: CURRENT_ONBOARDING_VERSION });
    }
  }, [host, shell, needsAutoGuide]);

  const finishAndStartTour = useCallback(() => {
    finish();
    requestAnimationFrame(() => {
      openProductTour();
    });
  }, [finish]);

  const goDiscover = useCallback(() => {
    host.cancelProvider();
    void host.closeLogin();
    setDirection(-1);
    setStep("discover");
    setSelectedAgent(null);
  }, [host]);

  const goConnect = useCallback((agent: string) => {
    setDirection(1);
    setSelectedAgent(agent);
    setStep("connect");
  }, []);

  const handleConnectSuccess = useCallback((info: ConnectionSuccessInfo) => {
    setDirection(1);
    setJustConnected(info);
    setStep("done");
  }, []);

  // Clicking × / backdrop closes the guide cleanly; Escape on Step 2 steps smoothly back to Step 1.
  const handleOpenChange = useCallback((open: boolean) => {
    if (!open) finish();
  }, [finish]);

  const handleEscapeKeyDown = useCallback((event: KeyboardEvent) => {
    if (step === "connect") {
      event.preventDefault();
      goDiscover();
    }
  }, [step, goDiscover]);

  const m = host.model;
  const accounts = m.accounts();
  const connectedSet = useMemo(() => new Set(accounts.map(account => account.agent)), [accounts]);
  const capabilities = m.capabilities();
  const facts = useMemo(() => new Map((found ?? []).map(item => [item.agent, item])), [found]);
  const here = (agent: string) => {
    const fact = facts.get(agent);
    return Boolean(fact?.installed || fact?.files);
  };
  const known = capabilities.filter(item => here(item.provider));
  const others = capabilities.filter(item => !here(item.provider));
  const codingOthers = others.filter(item => !item.quotaOnly);
  const gatewayOthers = others.filter(item => Boolean(item.quotaOnly));

  const localSummary = useMemo(() => {
    const totalTokens = usage?.rows?.reduce((sum, row) => sum + (row.totalTokens || 0), 0) ?? 0;
    const totalFiles = (found ?? []).reduce((sum, item) => sum + (item.files ?? 0), 0);
    return { totalTokens, totalFiles };
  }, [usage, found]);

  const selectedCapability: QuotaCapability | null = selectedAgent
    ? capabilities.find(item => item.provider === selectedAgent) ?? null
    : null;

  const livePreviewAccount = useMemo(() => {
    if (!justConnected) return null;
    const matching = accounts.filter(acc => acc.agent === justConnected.agent);
    return matching.find(acc => acc.alias === justConnected.alias) ?? matching[matching.length - 1] ?? null;
  }, [accounts, justConnected]);

  if (!wanted) return null;

  const title = step === "discover"
    ? "欢迎使用 Helm"
    : step === "connect"
      ? `连接 ${selectedCapability?.name ?? selectedAgent ?? "账号"}`
      : "连接已就绪";

  const description = step === "discover"
    ? (extensionsEnabled
        ? "查看本地用量与剩余额度，配合全机冷缓存清理、路径防误改护栏和 Agent 轻互联，数据全留在本机。"
        : "查看本地用量与剩余额度，配合全机冷缓存清理与多工具会话阅读，数据全留在本机。")
    : step === "connect"
      ? "授权后即可在概览查看剩余额度，凭据只加密存在本机。"
      : "已加入概览，之后不用重复配置。";

  const row = (capability: (typeof capabilities)[number]) => {
    const fact = facts.get(capability.provider);
    const codex = capability.provider === "codex";
    const usable = codex || capability.adapters.length > 0;
    const isConnected = connectedSet.has(capability.provider);
    const codexDisabled = codex && host.available && !host.canAdd();

    return (
      <div
        key={capability.provider}
        className="flex min-h-12 items-center gap-3 border-b border-border py-2.5 last:border-b-0"
        data-guide-agent={capability.provider}
      >
        <AgentMark agent={capability.provider} variant="icon" />
        <div className="flex min-w-0 flex-1 flex-col">
          <span className="text-body font-medium text-foreground">{capability.name}</span>
          {fact?.files ? (
            <span className="text-caption text-muted-foreground tabular-nums">{"本机有 " + fact.files + " 份用量记录"}</span>
          ) : fact?.installed ? (
            <span className="text-caption text-muted-foreground">{"已安装，开始使用后会自动统计"}</span>
          ) : null}
        </div>
        {isConnected ? (
          <Badge tone="neutral">
            <span className="inline-flex items-center gap-1">
              <IconCheck size={12} aria-hidden="true" />
              {"已连接"}
            </span>
          </Badge>
        ) : usable ? (
          <span data-guide-connect>
            <Button variant="secondary" size="compact" disabled={codexDisabled} onClick={() => goConnect(capability.provider)}>
              {"连接额度"}
            </Button>
          </span>
        ) : (
          <span className="shrink-0 text-caption text-muted-foreground">
            {capability.mode === "planned" ? "读取待接入" : capability.quotaOnly ? "额度平台" : "仅统计本地用量"}
          </span>
        )}
      </div>
    );
  };

  const footer = step === "discover" ? (
    <div className="flex w-full flex-wrap items-center justify-between gap-3">
      <Button variant="ghost" size="compact" onClick={finishAndStartTour}>
        {"逛一遍功能"}
      </Button>
      <span data-guide-finish className="flex items-center gap-2">
        <Button variant="primary" onClick={finish}>
          {accounts.length > 0 ? "进入 Helm" : "直接开始"}
        </Button>
      </span>
    </div>
  ) : step === "done" ? (
    <div className="flex w-full flex-wrap items-center justify-between gap-3">
      <div className="flex items-center gap-2">
        <Button variant="secondary" size="compact" onClick={goDiscover}>{"继续连接"}</Button>
        <Button variant="ghost" size="compact" onClick={finishAndStartTour}>{"逛一遍功能"}</Button>
      </div>
      <span data-guide-finish>
        <Button variant="primary" onClick={finish}>{"进入 Helm"}</Button>
      </span>
    </div>
  ) : undefined;

  const previewParts = livePreviewAccount?.quota ? m.parts(livePreviewAccount.quota) : null;
  const primaryMeter = previewParts?.percent?.[0] ?? null;
  const primaryPercent = primaryMeter ? m.percentOf(primaryMeter.item) : null;
  const primaryMoney = previewParts?.money?.[0] ?? null;

  return (
    <Sheet
      open={!away}
      onOpenChange={handleOpenChange}
      onEscapeKeyDown={handleEscapeKeyDown}
      title={title}
      description={description}
      size="lg"
      scrollable
      footer={footer}
    >
      <div className="flex flex-col gap-5" data-guide data-guide-step={step}>
        {/* Compact 3-Step Spatial Progress Bar */}
        <StepPills
          steps={STEP_LABELS}
          current={step}
          canSelect={id => id === "discover" && step !== "discover"}
          onSelect={id => { if (id === "discover") goDiscover(); }}
          aria-label="引导步骤"
        />

        <StepStage
          stepKey={step === "connect" && selectedAgent ? "connect-" + selectedAgent : step}
          direction={direction}
          className={step === "connect" ? "flex flex-col gap-4" : "flex flex-col gap-5"}
          data-guide-done={step === "done"}
        >
          {step === "discover" ? (
            <>
              {!found ? (
                <div className="flex flex-col items-center gap-4 rounded-2xl bg-surface-2 px-6 py-8 text-center" role="status" aria-busy="true">
                  <ScanPulseRow agents={SCAN_MARKS} />
                  <div className="flex flex-col gap-1">
                    <span className="text-body font-medium text-foreground">{"正在扫描本机已安装的 Agent…"}</span>
                    <span className="text-caption text-muted-foreground">{"仅读取目录名和用量统计，不会上传或修改原文件"}</span>
                  </div>
                </div>
              ) : (
                <>
                  {/* Crisp 3-pillar overview of what Helm does today */}
                  <div className="grid gap-2 sm:grid-cols-3" data-guide-pillars>
                    <div className="rounded-xl border border-border bg-surface-2 px-3 py-2.5">
                      <span className="block text-caption font-semibold text-foreground">{"用量与额度"}</span>
                      <span className="mt-0.5 block text-micro text-muted-foreground">{"剩余额度与消耗走势"}</span>
                    </div>
                    {extensionsEnabled ? (
                      <>
                        <div className="rounded-xl border border-border bg-surface-2 px-3 py-2.5">
                          <span className="block text-caption font-semibold text-foreground">{"空间与护栏"}</span>
                          <span className="mt-0.5 block text-micro text-muted-foreground">{"全机冷缓存瘦身与防误改拦截"}</span>
                        </div>
                        <div className="rounded-xl border border-border bg-surface-2 px-3 py-2.5">
                          <span className="block text-caption font-semibold text-foreground">{"Agent 互联"}</span>
                          <span className="mt-0.5 block text-micro text-muted-foreground">{"极简 4 工具省额度与双向提醒"}</span>
                        </div>
                      </>
                    ) : (
                      <>
                        <div className="rounded-xl border border-border bg-surface-2 px-3 py-2.5">
                          <span className="block text-caption font-semibold text-foreground">{"空间清理"}</span>
                          <span className="mt-0.5 block text-micro text-muted-foreground">{"全机冷缓存瘦身与安全确认"}</span>
                        </div>
                        <div className="rounded-xl border border-border bg-surface-2 px-3 py-2.5">
                          <span className="block text-caption font-semibold text-foreground">{"会话阅读"}</span>
                          <span className="mt-0.5 block text-micro text-muted-foreground">{"跨工具历史检索与并排对照"}</span>
                        </div>
                      </>
                    )}
                  </div>

                  {/* Immediate Value Banner: show local usage already captured before connecting any account */}
                  {known.length > 0 ? (
                    <div className="flex flex-wrap items-center justify-between gap-3 rounded-2xl bg-surface-2 px-4 py-3.5" data-guide-local-summary>
                      <div className="flex flex-col gap-0.5">
                        <span className="text-body font-semibold text-foreground tabular-nums">
                          {`已发现 ${known.length} 个本机 Agent`}
                          {localSummary.totalTokens > 0 ? ` · 已统计 ${compactTokens(localSummary.totalTokens)} Token` : ""}
                        </span>
                        <span className="text-caption text-muted-foreground">
                          {localSummary.totalFiles > 0
                            ? `已定位 ${localSummary.totalFiles} 份本地记录，挑选常用账号连接剩余额度即可实时追踪。`
                            : "本地用量会自动记录；连接账号后，还可同步查看额度窗口与重置倒计时。"}
                        </span>
                      </div>
                    </div>
                  ) : null}

                  {known.length ? (
                    <div data-guide-found>{known.map(row)}</div>
                  ) : (
                    <div className="flex flex-col items-start gap-3 rounded-2xl bg-surface-2 p-5" data-guide-empty>
                      <div className="flex flex-col gap-1">
                        <span className="text-body font-semibold text-foreground">{"这台电脑还没有检测到已安装的 Agent"}</span>
                        <span className="text-caption text-muted-foreground">{"你可以先打开示例数据体验完整界面，或手动添加自定义日志目录。"}</span>
                      </div>
                      <div className="flex flex-wrap items-center gap-2 pt-1">
                        {isInteractiveDemoMode() && !host.get().example ? (
                          <Button
                            variant="primary"
                            size="compact"
                            leadingIcon={IconSparkles}
                            onClick={() => {
                              host.toggleExample();
                              finish();
                            }}
                          >
                            {"加载示例数据体验"}
                          </Button>
                        ) : null}
                        <Button
                          variant="secondary"
                          size="compact"
                          leadingIcon={IconFolderPlus}
                          onClick={() => {
                            finish();
                            showView("sources");
                          }}
                        >
                          {"前往 Agent 管理添加目录"}
                        </Button>
                      </div>
                    </div>
                  )}

                  {others.length ? (
                    <div data-guide-others>
                      <Disclosure summary={known.length ? "另外 " + others.length + " 个可连接的 Agent 与平台" : "全部 " + others.length + " 个 Agent 与平台"}>
                        <div className="flex flex-col gap-3">
                          {codingOthers.length ? (
                            <div>
                              {gatewayOthers.length ? <p className="pb-1 text-caption font-semibold text-muted-foreground">{"编码 Agent"}</p> : null}
                              {codingOthers.map(row)}
                            </div>
                          ) : null}
                          {gatewayOthers.length ? (
                            <div>
                              <p className="pb-1 text-caption font-semibold text-muted-foreground">{"API 平台与中转"}</p>
                              {gatewayOthers.map(row)}
                            </div>
                          ) : null}
                        </div>
                      </Disclosure>
                    </div>
                  ) : null}

                  {extensionsEnabled && mcpAgents.some(a => a.installed && a.canAutoConnect && a.scope === "user") ? (
                    <div className="rounded-2xl bg-surface-2 px-4 py-3" data-guide-mcp>
                      <div className="mb-2 flex items-center justify-between gap-2">
                        <span className="inline-flex items-center gap-1.5 text-caption font-semibold text-foreground">
                          <IconPlugConnected size={14} aria-hidden="true" />
                          {"顺手接入 MCP（可选）"}
                        </span>
                        <span className="text-micro text-muted-foreground">{"仅暴露 4 个高密工具，帮各 Agent 省上下文并实时同步提醒"}</span>
                      </div>
                      <div className="flex flex-col">
                        {mcpAgents
                          .filter(a => a.installed && a.canAutoConnect && a.scope === "user")
                          .slice(0, 8)
                          .map(agent => {
                            const needsRepair = agent.health === "shadow_config" || agent.health === "stale_path";
                            return (
                              <div
                                key={agent.agent}
                                className="flex items-center justify-between gap-3 border-t border-border/60 py-2 first:border-t-0"
                              >
                                <div className="flex min-w-0 items-center gap-2">
                                  <AgentMark agent={agent.agent} variant="icon" size={16} />
                                  <span className="truncate text-caption font-medium text-foreground">{agent.label}</span>
                                </div>
                                {needsRepair ? (
                                  <Button
                                    variant="secondary"
                                    size="compact"
                                    loading={mcpBusyAgent === agent.agent}
                                    onClick={() => void handleToggleMcp(agent)}
                                  >
                                    {"修复接入"}
                                  </Button>
                                ) : agent.mcpConnected ? (
                                  <Badge tone="neutral">
                                    <span className="inline-flex items-center gap-1">
                                      <IconCheck size={12} aria-hidden="true" />
                                      {"已接入"}
                                    </span>
                                  </Badge>
                                ) : (
                                  <Button
                                    variant="secondary"
                                    size="compact"
                                    loading={mcpBusyAgent === agent.agent}
                                    onClick={() => void handleToggleMcp(agent)}
                                  >
                                    {"接入 MCP"}
                                  </Button>
                                )}
                              </div>
                            );
                          })}
                      </div>
                    </div>
                  ) : null}
                </>
              )}
            </>
          ) : step === "connect" && selectedAgent ? (
            <>
              <div className="flex items-center justify-between gap-3 border-b border-border pb-3">
                <Button variant="ghost" size="compact" leadingIcon={IconArrowLeft} onClick={goDiscover}>
                  {"返回列表"}
                </Button>
                <div className="flex items-center gap-2">
                  <AgentMark agent={selectedAgent} variant="icon" size={20} />
                  <span className="text-body font-semibold text-foreground">{selectedCapability?.name ?? selectedAgent}</span>
                </div>
              </div>

              {selectedAgent === "codex" ? (
                <CodexConnectionBody
                  host={host}
                  active
                  embedded
                  cancelLabel="返回"
                  onCancel={goDiscover}
                  onSuccess={handleConnectSuccess}
                />
              ) : selectedCapability ? (
                <ProviderConnectionBody
                  host={host}
                  capability={selectedCapability}
                  id={null}
                  guided
                  onCancel={goDiscover}
                  onOpenSettings={() => { finish(); window.settingsUi?.openSection("quota"); }}
                  onSuccess={handleConnectSuccess}
                />
              ) : null}
            </>
          ) : (
            <>
              <div className="flex flex-col items-center gap-2 pt-2 text-center">
                <div className="flex h-12 w-12 items-center justify-center rounded-full bg-accent-text/15 text-accent-text">
                  <IconCheck size={24} aria-hidden="true" />
                </div>
                <h3 className="text-title font-semibold text-foreground">
                  {justConnected ? `已成功连接 ${justConnected.alias}` : "设置已完成"}
                </h3>
                <p className="text-caption text-muted-foreground">
                  {"概览看板已同步最新额度状态，随时可以继续连接其他账号。"}
                </p>
              </div>

              {/* Live Preview Card of the newly connected account */}
              {justConnected ? (
                <div className="flex flex-col gap-3 rounded-2xl bg-surface-2 p-4" data-guide-preview-card>
                  <div className="flex items-center justify-between gap-3">
                    <div className="flex items-center gap-2.5">
                      <AgentMark agent={justConnected.agent} variant="icon" size={24} />
                      <div className="flex flex-col">
                        <span className="text-body font-semibold text-foreground">{justConnected.alias}</span>
                        <span className="text-caption text-muted-foreground">
                          {livePreviewAccount?.status.text || "已连接 · 正在同步"}
                        </span>
                      </div>
                    </div>
                    {primaryPercent && !primaryPercent.unknown ? (
                      <span className="text-title font-semibold tabular-nums text-foreground">{primaryPercent.text}</span>
                    ) : primaryMoney ? (
                      <span className="text-title font-semibold tabular-nums text-foreground">{m.amount(primaryMoney.item)}</span>
                    ) : (
                      <Badge tone="neutral">{"同步中"}</Badge>
                    )}
                  </div>
                  {primaryPercent && !primaryPercent.unknown ? (
                    <div className="flex flex-col gap-1.5">
                      <AccentProgressBar percent={primaryPercent.value} />
                      <span className="text-caption text-muted-foreground">
                        {primaryMeter ? [primaryMeter.label, m.windowNote(primaryMeter.item)].filter(Boolean).join(" · ") : "额度窗口已就绪"}
                      </span>
                    </div>
                  ) : null}
                </div>
              ) : null}

              {shell.state ? (
                <div className="border-t border-border pt-3" data-guide-options>
                  <SettingRow
                    title="额度低于 20% 时提醒我"
                    description="可随时在设置 → 额度中调整阈值或关闭"
                    control={
                      <Switch
                        labelHidden
                        label="额度低于 20% 时提醒我"
                        checked={shell.state.watch.enabled}
                        onChange={value => shell.set({ watch: { enabled: value } })}
                      />
                    }
                  />
                </div>
              ) : null}
            </>
          )}
        </StepStage>
      </div>
    </Sheet>
  );
}
