import { useSyncExternalStore } from "react";
import type { AgentMcpStatus, CommPolicyPatch, CommSnapshot, MeshSnapshot } from "./mesh-host";
import type { ProjectEntry, StorageScanResult } from "./project-host";
import type { ProjectGovernanceState } from "./governance-host";

export interface AgentCommSummaryBridge {
  project: ProjectEntry | null;
  projects: ProjectEntry[];
  selectedAgent: string | null;
  meshSnapshot: MeshSnapshot | null;
  commSnapshot: CommSnapshot | null;
  governance: ProjectGovernanceState | null;
  storage: StorageScanResult | null;
  loading: boolean;
  onSelectAgent?: (agent: string | null) => void;
  onSelectPending?: () => void;
  onRefresh?: () => void;
  onOpenConnect?: () => void;
  onOpenHandoff?: () => void;
  onNavigateGovernance?: () => void;
  onNavigateStorage?: () => void;
  onNavigateWorkbench?: () => void;
  onUpdatePolicy?: (patch: CommPolicyPatch) => Promise<void> | void;
  onRepairAgent?: (agent: AgentMcpStatus) => void;
}

let currentState: AgentCommSummaryBridge = {
  project: null,
  projects: [],
  selectedAgent: null,
  meshSnapshot: null,
  commSnapshot: null,
  governance: null,
  storage: null,
  loading: false,
};

const listeners = new Set<() => void>();
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};
const read = () => currentState;

export const agentCommStore = {
  get: read,
  publish(next: AgentCommSummaryBridge) {
    currentState = next;
    for (const listener of listeners) listener();
  },
  patch(partial: Partial<AgentCommSummaryBridge>) {
    currentState = { ...currentState, ...partial };
    for (const listener of listeners) listener();
  },
  clear() {
    currentState = {
      project: null,
      projects: [],
      selectedAgent: null,
      meshSnapshot: null,
      commSnapshot: null,
      governance: null,
      storage: null,
      loading: false,
    };
    for (const listener of listeners) listener();
  },
};

export function useAgentCommSummary(): AgentCommSummaryBridge {
  return useSyncExternalStore(subscribe, read);
}
