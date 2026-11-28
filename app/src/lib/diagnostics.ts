import type { DiagnosticsFilter, DiagnosticsOperation, DiagnosticsSubsystem } from "@melonsmasher/noli-contracts";

export const DIAGNOSTICS_SUBSYSTEMS: Record<DiagnosticsSubsystem, string> = {
  rpc: "App commands", runtime: "Agent runtime", gateway: "Provider gateway", storage: "Storage",
  client: "App client", mesh: "Mesh", native: "Native session", forge: "Source hosting", editor: "Editor",
};
export const DIAGNOSTICS_OPERATIONS: Record<DiagnosticsOperation, string> = {
  rpc_read: "Read command", rpc_mutate: "Change command", rpc_refresh: "Refresh command", rpc_ephemeral: "Session command",
  agent_dispatch: "Dispatch turn", agent_start: "Start agent", agent_event_persist: "Save agent event", server_start: "Start server",
  gateway_request: "Provider request", gateway_attempt: "Provider attempt",
  agent_turn_end: "End agent turn", recovery: "Recovery action", server_probe: "Probe server",
  client_call: "Client command", connection_state: "Machine connection", mesh_request: "Mesh command",
  ui_error: "UI runtime error", ui_unhandled_rejection: "Unhandled UI rejection", ui_ipc_failure: "UI bridge failure",
};

export function diagnosticsFilter(since: string, until: string, threadId: string, subsystem: DiagnosticsSubsystem | "", limit: number): DiagnosticsFilter {
  const parse = (value: string, label: string): number | null => {
    if (!value) return null;
    const timestamp = new Date(value).getTime();
    if (!Number.isFinite(timestamp)) throw new Error(`Enter a valid ${label} time.`);
    return timestamp;
  };
  const sinceMs = parse(since, "start"), untilMs = parse(until, "end");
  if (sinceMs !== null && untilMs !== null && sinceMs > untilMs) throw new Error("Start time must not be after end time.");
  return { since_ms: sinceMs, until_ms: untilMs, thread_id: threadId || null, subsystem: subsystem || null, limit };
}
