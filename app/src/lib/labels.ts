import type {
  ProcessState,
  ProviderState,
  SessionActivity,
} from "@melonsmasher/noli-contracts";
import type { ConcreteApprovalMode } from "./native-settings";

/**
 * The modes a person can pick. `agent_default` (inherit the machine's OMP setting) is the stored
 * absence of a choice, never an option: pickers show the machine's resolved mode instead.
 */
export const APPROVAL_MODES: ConcreteApprovalMode[] = ["always_ask", "writes_only", "never"];

export const APPROVAL_LABEL: Record<ConcreteApprovalMode, string> = {
  always_ask: "Always ask",
  writes_only: "Write",
  never: "Yolo",
};

/** One-line explanations shown under each approval option, in plain words. */
export const APPROVAL_DESCRIPTION: Record<ConcreteApprovalMode, string> = {
  always_ask: "Ask before file changes and commands.",
  writes_only: "Auto-approve file changes, ask before commands.",
  never: "Allow commands, file changes and forge writes without asking.",
};

export const PROCESS_LABEL: Record<ProcessState, string> = {
  starting: "Starting",
  live: "Live",
  exited: "Exited",
  failed: "Failed",
  not_running: "Not running",
};

export const SESSION_LABEL: Record<SessionActivity, string> = {
  starting: "Starting",
  idle: "Idle",
  running: "Running",
  compacting: "Compacting",
  retrying: "Retrying",
  stopped: "Stopped",
  failed: "Failed",
};

export const PROVIDER_LABEL: Record<ProviderState, string> = {
  available: "Available",
  not_installed: "Not installed",
  error: "Error",
};
