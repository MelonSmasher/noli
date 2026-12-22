import {
  type EnvironmentId,
  type ManagedToolKey,
  type ManagedToolsState,
  type MeshUpdateStatus,
  meshUpdateRunning,
} from "@noli/contracts";
import { mSource, msg } from "gt-react";

import type { MessageResolver } from "../i18n/messages";
import { managedToolProgressLabel } from "./managedTools.logic";

/** What a click on Update installs, and where. */
export type UpdateTarget =
  | {
      readonly kind: "tool";
      readonly environmentId: EnvironmentId;
      readonly tool: ManagedToolKey;
      readonly offerId: string;
    }
  | (AppMachine & { readonly kind: "app"; readonly release: string });

/** Noli itself, asked of `environmentId`: on the paired server named, or there when null. */
interface AppMachine {
  readonly environmentId: EnvironmentId;
  readonly instanceId: string | null;
}

export interface UpdateNoticeItem {
  readonly key: string;
  readonly name: string;
  /** The version it installs or installed; null in the moment neither is known. */
  readonly version: string | null;
  /** The machine it is on, or null when there is only one. */
  readonly machine: string | null;
  readonly state: "offer" | "running" | "failed" | "done";
  /** The step while it runs, or why it did not finish. */
  readonly detail: string | null;
  /** Null when nothing here can start it, such as while it runs. */
  readonly target: UpdateTarget | null;
}

/** The version each update clicked in this window started from, by item key. */
export type StartedUpdates = ReadonlyMap<string, string>;

interface NoticeContext {
  readonly machine: string | null;
  readonly started: StartedUpdates;
  /** Items whose request the machine has not answered yet: they show as running at once. */
  readonly pending: ReadonlySet<string>;
}

const toolKey = (environmentId: EnvironmentId, tool: ManagedToolKey) => `${environmentId}:${tool}`;
export const appKey = (environmentId: EnvironmentId, instanceId: string | null) =>
  `${environmentId}:noli:${instanceId ?? ""}`;

/** A dismissal hides one version: the next release shows again. */
export const dismissalId = (item: UpdateNoticeItem) =>
  item.version === null ? null : `${item.key}@${item.version}`;

/** One machine's tools that have an update. A tool that is not installed there is not one. */
export function toolUpdateItems(
  environmentId: EnvironmentId,
  state: ManagedToolsState,
  context: NoticeContext,
  resolve: MessageResolver = mSource,
): ReadonlyArray<UpdateNoticeItem> {
  return state.tools.flatMap((status): ReadonlyArray<UpdateNoticeItem> => {
    if (!status.supported || status.active === null) return [];
    const key = toolKey(environmentId, status.tool);
    const { offer, operation, active } = status;
    const item = { key, name: status.label, machine: context.machine };
    const running = operation?.state === "running" && operation.kind === "install";
    if (running || (context.pending.has(key) && offer !== null)) {
      return [
        {
          ...item,
          // The offer goes just before the new version is active; the old one is never the answer.
          version: offer?.version ?? operation?.version ?? null,
          state: "running",
          detail: running
            ? managedToolProgressLabel(operation, resolve)
            : resolve(msg("Starting…")),
          target: null,
        },
      ];
    }
    if (offer !== null && status.installation === "ready") {
      const failed =
        operation?.kind === "install" &&
        operation.state === "failed" &&
        operation.offerId === offer.id;
      return [
        {
          ...item,
          version: offer.version,
          state: failed ? "failed" : "offer",
          detail: failed
            ? (operation.message ?? resolve(msg("The install did not finish. Try again.")))
            : null,
          target: { kind: "tool", environmentId, tool: status.tool, offerId: offer.id },
        },
      ];
    }
    const from = context.started.get(key);
    return offer === null && from !== undefined && from !== active.version
      ? [{ ...item, version: active.version, state: "done", detail: null, target: null }]
      : [];
  });
}

function appPhaseLabel(phase: string, resolve: MessageResolver): string {
  switch (phase) {
    case "downloading":
      return resolve(msg("Downloading…"));
    case "swapping":
      return resolve(msg("Installing…"));
    case "restarting":
    case "health_check":
      return resolve(msg("Restarting…"));
    default:
      return resolve(msg("Starting…"));
  }
}

/** Noli itself on one machine. Nothing where a click could not update it. */
export function appUpdateItem(
  app: AppMachine,
  status: MeshUpdateStatus,
  context: NoticeContext,
  resolve: MessageResolver = mSource,
): UpdateNoticeItem | null {
  const key = appKey(app.environmentId, app.instanceId);
  const item = { key, name: "Noli", machine: context.machine };
  const { attempt, offer } = status;
  if (attempt !== undefined && meshUpdateRunning(status)) {
    return {
      ...item,
      version: attempt.to,
      state: "running",
      detail: appPhaseLabel(attempt.phase, resolve),
      target: null,
    };
  }
  const from = context.started.get(key);
  const updated = from !== undefined && from !== status.version;
  if (updated && attempt === undefined && offer === undefined) {
    return { ...item, version: status.version, state: "done", detail: null, target: null };
  }
  if (context.pending.has(key) && offer !== undefined) {
    return {
      ...item,
      version: offer.version,
      state: "running",
      detail: resolve(msg("Starting…")),
      target: null,
    };
  }
  if (attempt !== undefined && (!status.canUpdate || offer === undefined)) {
    // It switched versions and then failed, which only that machine can resolve.
    return from === undefined
      ? null
      : {
          ...item,
          version: attempt.to,
          state: "failed",
          detail: resolve(msg("The update did not finish. Check Noli on that machine.")),
          target: null,
        };
  }
  if (!status.canUpdate || offer === undefined) return null;
  // An earlier release that failed says nothing about this one.
  const failed = attempt?.to === offer.version;
  return {
    ...item,
    version: offer.version,
    state: failed ? "failed" : "offer",
    detail: failed ? resolve(msg("The update did not finish. Try again.")) : null,
    target: { kind: "app", ...app, release: offer.version },
  };
}

/** An update clicked here whose machine then stopped answering. */
export function lostAppUpdateItem(
  app: AppMachine,
  context: NoticeContext,
  resolve: MessageResolver = mSource,
): UpdateNoticeItem | null {
  const key = appKey(app.environmentId, app.instanceId);
  if (!context.started.has(key)) return null;
  return {
    key,
    name: "Noli",
    machine: context.machine,
    version: null,
    state: "failed",
    detail: resolve(msg("The update did not finish. Check Noli on that machine.")),
    target: null,
  };
}

/** What deciding whether to ask a paired machine about its Noli needs to know of it. */
export interface PairedMachine {
  readonly instanceId: string;
  readonly label: string;
  readonly connected: boolean;
  /** Connected, and this session may maintain it. */
  readonly maintained: boolean;
  /** Its Noli is too old to connect to. */
  readonly behind: boolean;
}

/**
 * The paired machines whose Noli is asked about. One too old to connect is what an update is for,
 * and its update route still answers. One whose update was started here is followed while it
 * restarts. A connected one that gives this session chat only is left alone, even mid-update.
 */
export const machinesToAsk = (
  machines: ReadonlyArray<PairedMachine>,
  wasStarted: (instanceId: string) => boolean,
) =>
  machines.filter(
    ({ connected, maintained, behind, instanceId }) =>
      (connected ? maintained : wasStarted(instanceId)) || behind,
  );
