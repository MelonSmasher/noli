import type { ForgeCiSelection as NativeSelection, ForgeReadOwner, ForgeResourceHandle } from "@melonsmasher/noli-contracts";

export type ForgeCiSelection = Partial<NativeSelection>;
export type ForgeCiInspectionContext = {
  machineId: string;
  owner: ForgeReadOwner;
  selection?: ForgeCiSelection;
};
export type ForgeCiExplorerProps = {
  context: ForgeCiInspectionContext;
  onselect?: (selection: ForgeCiSelection) => void;
  onresource?: (handle: ForgeResourceHandle) => void;
  onprepared?: (operationId: string) => void;
};
export function ciSelection(selection: ForgeCiSelection = {}): NativeSelection {
  return { sha: selection.sha ?? null, git_ref: selection.git_ref ?? null, review: selection.review ?? null, run: selection.run ?? null, attempt: selection.attempt ?? null };
}
export function ciIdentity(handle: ForgeResourceHandle): string {
  return JSON.stringify([handle.origin, handle.account, handle.repository, handle.kind, handle.resource]);
}
export function ciState(status: string, conclusion?: string | null): string {
  const value = conclusion || status;
  switch (value) {
    case "success": case "passed": return "Passed";
    case "failure": case "failed": case "error": return "Failed";
    case "manual": return "Waiting for manual action";
    case "canceled": case "cancelled": return "Cancelled";
    case "startup_failure": return "Could not start";
    case "in_progress": return "Running";
    case "waiting_for_resource": return "Waiting for resources";
  }
  const text = value.replaceAll("_", " ");
  return text ? text.charAt(0).toUpperCase() + text.slice(1) : "Unknown";
}
export function ciTone(status: string, conclusion?: string | null): "success" | "failure" | "pending" {
  const value = conclusion || status;
  if (["success", "passed"].includes(value)) return "success";
  if (["failure", "failed", "error", "timed_out", "startup_failure"].includes(value)) return "failure";
  return "pending";
}
