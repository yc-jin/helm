import type { UsageBridge } from "@ui/data";
import { isInteractiveDemoMode } from "@ui/data/demo-mode";

export { isInteractiveDemoMode };

/** Production Tauri stub: strips interactive demo agent data from packaged desktop builds. */
export function getDemoAgentBridge(): UsageBridge | null {
  return null;
}
