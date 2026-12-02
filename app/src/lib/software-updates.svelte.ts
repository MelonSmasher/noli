import { isTauri } from "@tauri-apps/api/core";
import type { MachineView, OmpSetup, OmpUpdate, ServerInfo, UiCommand } from "@melonsmasher/noli-contracts";
import {
  clientCall, desktopUpdateCheck, desktopUpdateInstall, desktopUpdateResolve, desktopUpdateState, onDesktopUpdate, UiError,
} from "./api";
import type { DesktopUpdateView } from "./desktop-update";
import { store } from "./store.svelte";

export const updateKinds = ["omp", "bridge", "codex", "claude_code"] as const;
export type UpdateKind = (typeof updateKinds)[number];
export type AgentUpdateKind = "omp" | "bridge";
export type ProviderUpdateKind = "codex" | "claude_code";
export const providerKinds = ["codex", "claude_code"] as const;
export const updateComponents = {
  omp: { field: "update", title: "Agent", label: "OMP", check: "omp.update_check", install: "omp.update" },
  bridge: { field: "bridge_update", title: "Noli plugin", label: "omp-noli", check: "bridge.update_check", install: "bridge.update" },
  codex: { field: "codex_update", title: "Codex", label: "Codex", check: "codex.update_check", install: "codex.update" },
  claude_code: { field: "claude_code_update", title: "Claude Code", label: "Claude Code", check: "claude_code.update_check", install: "claude_code.update" },
} as const;

export const isProvider = (kind: UpdateKind): kind is ProviderUpdateKind => kind === "codex" || kind === "claude_code";
export const updateKey = (machineId: string, kind: UpdateKind, offerId?: string) => JSON.stringify([machineId, kind, offerId]);
export const componentUpdate = (setup: OmpSetup | null | undefined, kind: UpdateKind) => setup?.[updateComponents[kind].field];
const supports = (view: MachineView | undefined, feature: string) => view?.state.state === "connected" && view.state.features?.includes(feature) === true;
export const supportsUpdateFeature = (machineId: string, feature: string) => supports(store.machine(machineId), feature);

type Target = { id: string; version: string; sdkVersion?: string | null };
type ProviderSource = Pick<typeof store, "machines" | "machine"> & {
  servers: Record<string, { generation: number; infoReady: boolean; info: Pick<ServerInfo, "omp_setup" | "source_revision" | "started_ms"> | null }>;
};
type ProviderCommand = Extract<UiCommand, { command: (typeof updateComponents)[ProviderUpdateKind]["check" | "install"] }>;
type Pending = {
  operationId: string; offer: Target; offers: boolean; previousOperationId?: string;
  generation: number; serverStartedMs?: number; sourceRevision?: string;
  accepted: boolean; observedOperationId?: string;
};
type ProviderFailure = { text: string; check: boolean };

const targetOf = (update: OmpUpdate | undefined, offers: boolean): Target | null => {
  if (offers) return update?.offer ? { id: update.offer.id, version: update.offer.version, sdkVersion: update.offer.sdk_version } : null;
  return update?.available_version ? { id: update.available_version, version: update.available_version } : null;
};

export function providerProgress(phase: OmpUpdate["phase"], installed: boolean): string {
  if (phase === "downloading") return "Downloading…";
  if (phase === "verifying") return "Verifying…";
  if (phase === "pending_activation") return "Waiting to activate…";
  if (phase === "installing") return "Installing…";
  return installed ? "Updating…" : "Installing…";
}

export class ProviderUpdates {
  // A connection loses its feature list while reconnecting. Retain negotiated
  // support (not advertised features) so an existing row can explain why it is disabled.
  #capabilities = new Map<string, { updates: boolean; offers: boolean }>();
  #pending = $state<Record<string, Pending>>({});
  #checking = $state<Record<string, boolean>>({});
  #failures = $state<Record<string, { offerId: string; text: string }>>({});
  #checkFailures = $state<Record<string, string>>({});
  #lastIntent = new Map<string, { target: Target; setupOperationId?: string }>();
  #dismissed = $state<Record<string, boolean>>({});
  constructor(private readonly source: ProviderSource, private readonly send: (machineId: string, command: ProviderCommand) => Promise<unknown> = clientCall) {}

  #read(machineId: string, kind: ProviderUpdateKind, machine: MachineView | undefined) {
    const connected = machine?.state.state === "connected";
    const updates = connected ? supports(machine, "provider_cli_updates@1") : this.#capabilities.get(machineId)?.updates;
    const offers = (connected ? supports(machine, "provider_cli_update_offers@1") : this.#capabilities.get(machineId)?.offers) === true;
    const update = updates ? componentUpdate(this.source.servers[machineId]?.info?.omp_setup, kind) : undefined;
    return { connected, offers, update, target: targetOf(update, offers), operation: offers ? update?.operation ?? null : null };
  }

  status(machineId: string, kind: ProviderUpdateKind) {
    return this.#status(machineId, kind, this.source.machine(machineId));
  }

  #status(machineId: string, kind: ProviderUpdateKind, machine: MachineView | undefined) {
    const { connected, offers, update, target, operation } = this.#read(machineId, kind, machine);
    const key = updateKey(machineId, kind);
    const pending = this.#pending[key];
    const busy = !!(pending || update?.updating || operation?.state === "running");
    const checking = !!(update?.checking || this.#checking[key]);
    const ready = !!(connected && target && update?.can_update && !busy && !checking);
    const rawFailure = this.#failures[key];
    const checkFailure = this.#checkFailures[key] || (update?.error_kind === "check" ? update.error : null);
    const opFailure = operation?.state === "failed" || operation?.state === "stale"
      ? operation.error || "The update did not finish. Check for updates and retry." : null;
    const failure: ProviderFailure | null = busy || checking ? null
      : rawFailure && rawFailure.offerId === target?.id ? { text: rawFailure.text, check: false }
      : opFailure && operation?.offer === target?.id ? { text: opFailure, check: false }
      : checkFailure ? { text: checkFailure, check: true }
      : !operation && update?.error ? { text: update.error, check: false } : null;
    const succeeded = operation?.state === "succeeded" && operation.version
      ? { id: operation.offer, version: operation.version, sdkVersion: operation.sdk_version } : null;
    const intent = this.#lastIntent.get(key);
    const latest = intent?.target;
    const initialInstall = !!intent?.setupOperationId && operation?.id === intent.setupOperationId;
    const detachedFailure = rawFailure && rawFailure.offerId !== target?.id ? { id: rawFailure.offerId, text: rawFailure.text }
      : opFailure && operation && operation.offer !== target?.id ? { id: operation.offer, text: opFailure } : null;
    const failedOffer = !busy && !checking && detachedFailure
      ? { ...detachedFailure, target: latest?.id === detachedFailure.id ? latest : null } : null;
    return { connected, offers, operation, update, target, pending, busy, checking, ready, failure, succeeded, initialInstall, failedOffer };
  }

  reconcile() {
    const present = new Set<string>();
    for (const machine of this.source.machines) {
      const { id } = machine.machine;
      present.add(id);
      if (machine.state.state === "connected") this.#capabilities.set(id, {
        updates: supports(machine, "provider_cli_updates@1"), offers: supports(machine, "provider_cli_update_offers@1"),
      });
      for (const kind of providerKinds) {
        const key = updateKey(id, kind);
        const pending = this.#pending[key];
        const server = this.source.servers[id];
        if (!pending?.offers || machine.state.state !== "connected" || !server?.infoReady || !server.info) continue;
        const { update, operation } = this.#read(id, kind, machine);
        const sameServer = server.info.started_ms === pending.serverStartedMs;
        const reconnected = !sameServer || server.generation !== pending.generation;
        // Acceptance can join an install for the same offer admitted by another client.
        // Once observed, follow that exact operation rather than another attempt on the same offer.
        if (operation && (operation.id === (pending.observedOperationId ?? pending.operationId)
          || !pending.observedOperationId && sameServer && operation.offer === pending.offer.id && operation.id !== pending.previousOperationId)) {
          if (operation.state === "running") pending.observedOperationId = operation.id;
          else delete this.#pending[key];
        } else if (pending.accepted && (reconnected
          || update?.updating === false && server.info.source_revision !== pending.sourceRevision)) {
          this.#failures[key] = { offerId: pending.offer.id, text: "The update was interrupted or replaced. Check for updates and try again." };
          delete this.#pending[key];
        }
      }
    }
    for (const id of this.#capabilities.keys()) {
      if (present.has(id)) continue;
      this.#capabilities.delete(id);
      for (const kind of providerKinds) {
        const key = updateKey(id, kind);
        delete this.#pending[key];
        delete this.#failures[key];
        delete this.#checkFailures[key];
        this.#lastIntent.delete(key);
      }
    }
  }

  async check(machineId: string, kind: ProviderUpdateKind) {
    const { connected, update, busy, checking } = this.status(machineId, kind);
    if (!connected || !update || busy || checking) return;
    const key = updateKey(machineId, kind);
    this.#checking[key] = true;
    delete this.#checkFailures[key];
    try {
      await this.send(machineId, { command: updateComponents[kind].check });
    } catch (cause) {
      this.#checkFailures[key] = cause instanceof Error ? cause.message : "Could not check for updates. Reconnect and retry.";
    } finally {
      delete this.#checking[key];
    }
  }

  async install(machineId: string, kind: ProviderUpdateKind, offerId: string, allowSetup = false) {
    const status = this.status(machineId, kind);
    if (!status.ready || (!allowSetup && !status.update?.current_version) || !status.target || status.target.id !== offerId) return;
    const { offers, operation } = status;
    const key = updateKey(machineId, kind);
    const operationId = crypto.randomUUID();
    const server = this.source.servers[machineId]!;
    this.#pending[key] = {
      operationId, offer: status.target, offers, previousOperationId: operation?.id, accepted: false,
      generation: server.generation, serverStartedMs: server.info?.started_ms, sourceRevision: server.info?.source_revision,
    };
    this.#lastIntent.set(key, { target: status.target, setupOperationId: !status.update?.current_version ? operationId : undefined });
    delete this.#failures[key];
    delete this.#checkFailures[key];
    const command = updateComponents[kind].install;
    try {
      if (offers) {
        await this.send(machineId, { command, offer: offerId, operation_id: operationId });
        const pending = this.#pending[key];
        if (pending?.operationId === operationId) pending.accepted = true;
      } else await this.send(machineId, { command });
    } catch (cause) {
      if (this.#pending[key]?.operationId === operationId) {
        this.#failures[key] = { offerId, text: cause instanceof Error ? cause.message : "Could not start the update. Reconnect and retry." };
        delete this.#pending[key];
      }
    } finally {
      // Older servers acknowledge but don't publish an operation ID; render
      // their status stream without claiming verified completion.
      if (!offers && this.#pending[key]?.operationId === operationId) delete this.#pending[key];
    }
  }

  dismiss(machineId: string, kind: ProviderUpdateKind, offerId: string) {
    this.#dismissed[updateKey(machineId, kind, offerId)] = true;
  }

  // CLI+SDK version controls grouping, while each platform's offer ID controls dismissal/admission.
  groups() {
    type Row = { machineId: string; offerId: string; current?: string | null; state: "offer" | "busy" | "succeeded" | "failed";
      reason?: string; ready?: boolean; failure?: string; progress?: string };
    const groups = new Map<string, { key: string; kind: ProviderUpdateKind; version: string | null; sdkVersion: string | null; rows: Row[] }>();
    const add = (kind: ProviderUpdateKind, target: Target | null, row: Row) => {
      if (this.#dismissed[updateKey(row.machineId, kind, row.offerId)]) return;
      const version = target?.version ?? null;
      const sdkVersion = target?.sdkVersion ?? null;
      const key = JSON.stringify([kind, version, sdkVersion]);
      let group = groups.get(key);
      if (!group) groups.set(key, group = { key, kind, version, sdkVersion, rows: [] });
      group.rows.push(row);
    };
    for (const kind of providerKinds) {
      for (const machine of this.source.machines) {
        const { id: machineId } = machine.machine;
        const { connected, update, target, pending, busy, checking, ready, failure, succeeded, initialInstall, failedOffer } = this.#status(machineId, kind, machine);
        if (!update?.current_version) continue; // First-time setup is not an upgrade.
        const offered = pending?.offer ?? target;
        if (offered) add(kind, offered, {
          machineId, offerId: offered.id, current: update.current_version, state: busy ? "busy" : "offer", ready,
          progress: busy ? providerProgress(update.phase, true) : checking ? "Checking for updates…" : undefined,
          failure: failure?.text,
          reason: !connected ? "Offline. Reconnect to update." : !update.can_update ? "Update this installation outside Noli." : undefined,
        });
        if (succeeded && !initialInstall && succeeded.id !== offered?.id && succeeded.id !== failedOffer?.id) {
          add(kind, succeeded, { machineId, offerId: succeeded.id, state: "succeeded" });
        }
        if (failedOffer) add(kind, failedOffer.target, { machineId, offerId: failedOffer.id, state: "failed", failure: failedOffer.text });
      }
    }
    return Array.from(groups.values());
  }
}

export const providerUpdates = new ProviderUpdates(store);

const phaseCopy = {
  downloading: "Downloading…", verifying: "Verifying…", saving_drafts: "Saving drafts…",
  installing: "Installing…", restarting: "Restarting…", confirming: "Confirming the update…",
} satisfies Record<NonNullable<DesktopUpdateView["operation"]>["phase"], string>;
export const desktopProgress = (operation: DesktopUpdateView["operation"]) => operation ? phaseCopy[operation.phase] : "Starting update…";

class DesktopUpdates {
  view = $state.raw<DesktopUpdateView | null>(null);
  pending = $state<string | null>(null);
  checking = $state(false);
  resolving = $state(false);
  error = $state<string | null>(null);
  #dismissed = $state<Record<string, boolean>>({});
  #dismissedCompletion = $state<string | null>(null);
  #eventVersion = 0;

  connect() {
    if (!isTauri()) return;
    let alive = true;
    let unlisten: (() => void) | undefined;
    // Listen first, then take a snapshot to avoid missing a publication at startup.
    void onDesktopUpdate((view) => {
      if (!alive) return;
      this.#eventVersion++;
      this.view = view;
    }).then(async (stop) => {
      if (!alive) { stop(); return; }
      unlisten = stop;
      await this.#read(() => alive);
    }).catch(() => {});
    return () => { alive = false; unlisten?.(); };
  }

  async #read(alive = () => true) {
    const seq = this.#eventVersion;
    const view = await desktopUpdateState();
    if (alive() && this.#eventVersion === seq) this.view = view;
  }

  get offerDismissed() {
    const offer = this.view?.offer;
    return !!(offer && this.#dismissed[offer.id]);
  }

  get completion() {
    const completion = this.view?.completed;
    return completion?.version !== this.#dismissedCompletion ? completion : null;
  }

  get visible() {
    const view = this.view;
    return !!(view && (view.recovery || view.operation || this.pending || this.completion
      || (view.offer ? !this.offerDismissed : view.failure || view.check_error || this.checking || this.error)));
  }

  dismissOffer(id: string) { this.#dismissed[id] = true; this.error = null; }
  dismissCompletion(version: string) { this.#dismissedCompletion = version; }

  async check() {
    if (this.checking || this.view?.checking) return;
    this.checking = true;
    this.error = null;
    const seq = this.#eventVersion;
    try {
      const view = await desktopUpdateCheck();
      if (this.#eventVersion === seq) this.view = view;
    } catch (cause) {
      this.error = cause instanceof Error ? cause.message : "Could not check for updates. Try again.";
    } finally {
      this.checking = false;
    }
  }

  async install(offerId: string) {
    if (this.pending || this.view?.operation || this.view?.recovery || this.view?.offer?.id !== offerId
      || !this.view.offer.self_install) return;
    this.pending = offerId;
    this.error = null;
    const seq = this.#eventVersion;
    try {
      const view = await desktopUpdateInstall(offerId);
      if (this.#eventVersion === seq) this.view = view;
    } catch (cause) {
      if (cause instanceof UiError && cause.code === "desktop_update.offer_changed") {
        // The old click cannot authorize a new release. Native state (event or
        // snapshot) supplies the replacement offer, which needs a fresh click.
        if (this.view?.offer?.id === offerId) {
          try { await this.#read(); } catch { this.error = "The release changed. Wait for the next update check and try again."; }
        }
      } else {
        this.error = cause instanceof Error ? cause.message : "Could not start the update. Try again.";
      }
    } finally {
      this.pending = null;
    }
  }

  async resolve(attemptId: string) {
    if (this.resolving || this.view?.recovery?.attempt_id !== attemptId) return;
    this.resolving = true;
    this.error = null;
    const seq = this.#eventVersion;
    try {
      const view = await desktopUpdateResolve(attemptId);
      if (this.#eventVersion === seq) this.view = view;
    } catch (cause) {
      this.error = cause instanceof Error ? cause.message : "Could not dismiss the interrupted update. Try again.";
    } finally {
      this.resolving = false;
    }
  }
}

export const desktopUpdates = new DesktopUpdates();
