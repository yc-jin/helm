import { useCallback, useEffect, useMemo, useState } from "react";
import { ProductTour, type ProductTourStep } from "@ui/kit";
import { projectNavigation, showView, useWorkbenchExtensions } from "@ui/data";
import { appShell } from "../../app-store";
import { openGuide } from "../quota/guide";
import { PRODUCT_TOUR_EVENT } from "./trigger";

const STEPS: readonly ProductTourStep[] = [
  {
    id: "overview-board",
    chapter: "概览",
    title: "额度与首页小组件",
    summary: "各账号的剩余额度、恢复倒计时和今日消耗都在这里，所有数据留在本地。",
    tips: [
      "卡片可以拖着调顺序，点右上角「编辑」能增减或换一套首页小组件",
      "最右侧工具栏随时展开「概要」，不用切页就能核对明细",
    ],
    selector: "[data-quota-toolbar], [data-widget-board]",
    placement: "bottom",
    prepare: () => {
      showView("quota");
      window.scrollTo({ top: 0 });
    },
  },
  {
    id: "stats-center",
    chapter: "统计",
    title: "用量、费用与请求记录",
    summary: "按天、模型和工具拆开看消耗变化，点任意一根柱条直接看当天明细。",
    tips: [
      "顶部切换「用量 / 费用 / 请求日志」，可按时间范围或单个工具筛选",
    ],
    selector: "[data-stats-page] header, [data-stats-page]",
    placement: "bottom",
    prepare: () => {
      appShell.setStatsTab("usage");
      showView("stats");
      window.scrollTo({ top: 0 });
    },
  },
  {
    id: "projects-workbench",
    chapter: "项目工作台",
    title: "工作树与全机空间清理",
    summary: "查看本地项目的文档、Git 分支与工作树；「空间与产物」默认扫全机项目，按 7 天或 14 天一键预览清理冷构建缓存，绝不碰源码。",
    tips: [
      "支持从「全部项目」一键切到单个项目，占用中的目录会自动锁定避让",
      "检测到大量冷缓存或遗留临时编译目录时，会自动推到看板提醒你确认",
    ],
    selector: "[data-projects-rail], [data-projects-page]",
    placement: "right",
    prepare: () => {
      showView("projects");
      projectNavigation.setTab("storage");
      window.scrollTo({ top: 0 });
    },
  },
  {
    id: "projects-board",
    chapter: "互联看板",
    title: "双通道 Agent 互联",
    summary: "命令行与编辑器通道、实时动态、待确认提醒和手动通知都在这里；Helm 只做轻量协同与路径防误改护栏，不做 Agent 本体。",
    tips: [
      "待确认提醒可直接行内改字再发，底部随时拉起手动通知（点外部即收起）",
      "右侧「概要」可切看今日调用频次、项目联动和路径护栏规则",
    ],
    selector: "[data-agent-comm-board], [data-board-stage]",
    placement: "bottom",
    prepare: () => {
      window.__helmPendingOpenBoard = true;
      showView("projects");
      requestAnimationFrame(() => {
        window.dispatchEvent(new Event("projects-open-board"));
      });
      window.scrollTo({ top: 0 });
    },
  },
  {
    id: "sessions-reader",
    chapter: "会话",
    title: "历史会话检索与对照",
    summary: "把本机各工具的对话汇总在一起，Ctrl + K 搜关键词直达，拖一下就能并排对照。",
    tips: [
      "进入阅读页后，把另一条会话拖进窗口即可左右分栏对照",
    ],
    selector: "[data-sessions-page] header, [data-sessions-page], [data-reader]",
    placement: "bottom",
    prepare: () => {
      window.sessionsHost?.read(null);
      showView("sessions");
      window.scrollTo({ top: 0 });
    },
  },
  {
    id: "sources-settings",
    chapter: "管理与设置",
    title: "工具配置与随时重看",
    summary: "集中管理各工具的 MCP、Hooks、Skills 和模型单价，这份导览随时可以在设置里再开。",
    tips: [
      "在「设置 → 常规 → 快速开始」随时重走一遍导览或重新检测本机工具",
    ],
    selector: "[data-settings-page] header, [data-settings-page]",
    placement: "bottom",
    prepare: () => {
      showView("settings");
      requestAnimationFrame(() => {
        window.settingsUi?.openSection("general");
      });
    },
  },
];

export function HelmProductTour() {
  const extensionsEnabled = useWorkbenchExtensions();
  const visibleSteps = useMemo(() => {
    if (extensionsEnabled) return STEPS;
    return STEPS.filter(step => step.id !== "projects-board").map(step =>
      step.id === "projects-workbench"
        ? {
            ...step,
            tips: step.tips?.filter(tip => !tip.includes("看板")),
          }
        : step,
    );
  }, [extensionsEnabled]);
  const [open, setOpen] = useState(true);
  const [index, setIndex] = useState(0);
  const safeIndex = Math.min(index, Math.max(0, visibleSteps.length - 1));

  useEffect(() => {
    const start = () => {
      setIndex(0);
      setOpen(true);
    };
    window.addEventListener(PRODUCT_TOUR_EVENT, start);
    return () => window.removeEventListener(PRODUCT_TOUR_EVENT, start);
  }, []);

  const handleClose = useCallback((reason: "finish" | "dismiss") => {
    setOpen(false);
    if (reason === "finish") {
      showView("quota");
      window.scrollTo({ top: 0 });
    }
  }, []);

  const finalAction = useMemo(() => ({
    label: "连接本机工具",
    onClick: () => {
      setOpen(false);
      showView("quota");
      requestAnimationFrame(() => {
        openGuide();
      });
    },
  }), []);

  return (
    <ProductTour
      open={open}
      steps={visibleSteps}
      index={safeIndex}
      onIndexChange={setIndex}
      onClose={handleClose}
      finalAction={finalAction}
    />
  );
}
