// Display helpers for machines, source control providers, change requests
// and settlement. Pure functions over the generated contract types.
import type {
  ChangeRequest,
  ChangeRequestState,
  ChecksState,
  ConnectStage,
  ForgeKind,
  Machine,
  MachineView,
  ServerInfo,
  SettleReason,
} from "@melonsmasher/noli-contracts";
import { deviceIcons, type DeviceIcon } from "./deviceIcons.svelte";

export const FORGE_KINDS: ForgeKind[] = ["github", "gitlab"];

export const FORGE_LABEL: Record<ForgeKind, string> = {
  github: "GitHub",
  gitlab: "GitLab",
};

/** What the provider calls a repository path, as an input placeholder. */
export const FORGE_PLACEHOLDER: Record<ForgeKind, string> = {
  github: "owner/repo",
  gitlab: "group/project",
};

/** Change requests are "merge requests" on GitLab, "pull requests" elsewhere. */
export function changeNoun(forge: ForgeKind): "PR" | "MR" {
  return forge === "gitlab" ? "MR" : "PR";
}


export const SETTLE_REASON_LABEL: Record<SettleReason, string> = {
  manual: "Manual",
  change_merged: "Merged",
  change_closed: "Closed",
  inactive: "Inactive",
};

export const CHANGE_STATE_LABEL: Record<ChangeRequestState, string> = {
  open: "Open",
  merged: "Merged",
  closed: "Closed",
};

export const CHECKS_GLYPH: Record<ChecksState, string> = {
  pending: "◷",
  passing: "✓",
  failing: "✕",
};

export const CHECKS_LABEL: Record<ChecksState, string> = {
  pending: "Checks running",
  passing: "Checks passing",
  failing: "Checks failing",
};

const STATE_RANK: Record<ChangeRequestState, number> = { open: 0, merged: 1, closed: 2 };

/** The change most worth showing: open, then merged, then closed; newest first within a state. */
export function primaryChange(changes: ChangeRequest[]): ChangeRequest | null {
  let best: ChangeRequest | null = null;
  for (const c of changes) {
    // `changes` is newest first, so a strict comparison keeps the newest.
    if (!best || STATE_RANK[c.state] < STATE_RANK[best.state]) best = c;
  }
  return best;
}

const STAGE_LABEL: Record<ConnectStage, string> = {
  starting_server: "starting server",
  upgrading_database: "upgrading database",
  waiting_for_previous_server: "finishing the previous session",
  mesh: "connecting through Tailscale",
  handshake: "handshake",
};

/** The startup screen's line while this device's server is `stage`. */
export function startupText(stage: ConnectStage | null): string {
  switch (stage) {
    case "upgrading_database":
      return "Upgrading database… this can take a few minutes";
    case "waiting_for_previous_server":
      return "Finishing the previous session…";
    default:
      return "Getting our bearings…";
  }
}

/** One-line connection state for lists. */
export function connectionText(view: MachineView): string {
  const s = view.state;
  switch (s.state) {
    case "connecting":
      return `Connecting… (${STAGE_LABEL[s.stage]})`;
    case "connected":
      return "Connected";
    case "reconnecting":
      return `Reconnecting (attempt ${s.attempt}): ${s.reason}`;
    case "failed":
      return `Failed: ${s.reason}`;
  }
}

export function connectionTone(view: MachineView): "ok" | "warn" | "bad" | "muted" {
  switch (view.state.state) {
    case "connected":
      return "ok";
    case "reconnecting":
      return "warn";
    case "failed":
      return "bad";
    default:
      return "muted";
  }
}

/** Device name locally, paired app-only transport remotely. */
export function transportText(machine: Machine): string {
  const t = machine.transport;
  if (t.kind === "local") return machine.label;
  return `Tailscale · ${t.instance_id.slice(0, 12)}`;
}

/** Fleet choice for this server's stable identity, otherwise its operating system. */
export function machineIcon(machine: Machine, info: ServerInfo | null | undefined): DeviceIcon {
  return deviceIcons.icon(machine, info);
}


/** Repository folder name from a clone URL or provider path. */
export function repoNameFrom(source: string): string {
  const trimmed = source.trim().replace(/[\\/]+$/, "").replace(/\.git$/i, "");
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf(":"));
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
}

/** `parent/child` without doubling the separator. */
export function joinPath(parent: string, child: string): string {
  if (!parent) return child;
  return parent.endsWith("/") ? `${parent}${child}` : `${parent}/${child}`;
}
