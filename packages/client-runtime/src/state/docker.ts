import {
  DOCKER_LOG_BYTES_MAX,
  WS_METHODS,
  type DockerCleanupResult,
  type DockerLogsChunk,
  type DockerEngineStatus,
  type DockerLane,
  type DockerResource,
  type DockerResourceScope,
  type DockerResourcesEvent,
  type DockerResourcesSubscribeInput,
  type EnvironmentId,
  type ExecutionEnvironmentCapabilities,
} from "@noli/contracts";
import type * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";
import { Atom, type AtomRegistry } from "effect/reactivity";

import type { EnvironmentRegistry } from "../connection/registry.ts";
import { dockerStatsView } from "../docker/stats.ts";
import {
  createEnvironmentRpcCommand,
  createEnvironmentRpcQueryAtomFamily,
  createEnvironmentRpcSubscriptionAtomFamily,
} from "./runtime.ts";

/** Changed rows kept for pages a client loaded; past this the pages are read again instead. */
const PATCHED_ROWS_MAX = 2_000;
/** Finished cleanups kept for whoever waits on one; the oldest go first. */
const FINISHED_CLEANUPS_MAX = 16;

export const dockerResourceKey = (resource: Pick<DockerResource, "kind" | "id">) =>
  `${resource.kind}:${resource.id}`;

/** One machine's Docker lanes as the subscription has built them. */
export interface DockerResourcesState {
  readonly engine: DockerEngineStatus;
  /** In the order first seen: a lane keeps its place while the page is open. */
  readonly lanes: ReadonlyArray<DockerLane>;
  readonly moreLanes: number;
  readonly diskCountedAt: DateTime.Utc | null;
  /**
   * Rows that changed since `pagesEpoch` began, for pages loaded with `docker.list`; null marks a
   * removal. A new epoch means those pages must be read again.
   */
  readonly patchedRows: ReadonlyMap<string, DockerResource | null>;
  readonly pagesEpoch: number;
  /** Cleanups that finished on this machine while subscribed, newest last. */
  readonly finishedCleanups: ReadonlyArray<DockerCleanupResult>;
  /** A thread scope's digest of its access to yours; null from a server that sends none. */
  readonly access: number | null;
}

/**
 * A subscription's input. A thread's also follows its access to yours, on a server that
 * advertises `dockerAccessDigest`, the same for every view of it, so they share one subscription.
 */
export const dockerResourcesInput = (
  scope: DockerResourceScope,
  capabilities: ExecutionEnvironmentCapabilities | null | undefined,
  laneLimit?: number,
): DockerResourcesSubscribeInput => ({
  scope,
  ...(laneLimit === undefined ? {} : { laneLimit }),
  ...(scope.kind === "thread" && capabilities?.dockerAccessDigest === true ? { access: true } : {}),
});

const LANE_GROUP_ORDER = ["thread", "inferred", "deleted", "project", "user"] as const;
const laneGroup = (lane: DockerLane) => LANE_GROUP_ORDER.indexOf(lane.group);

/** What a log viewer holds: the newest `DOCKER_LOG_BYTES_MAX` of the log. */
export interface DockerLogsState {
  readonly text: string;
  /** Earlier output was dropped, by the server's tail or by this cap. */
  readonly truncated: boolean;
}

export function appendDockerLogs(state: DockerLogsState, chunk: DockerLogsChunk): DockerLogsState {
  const text = state.text + chunk.text;
  // Characters, not bytes: a cheap bound that keeps at least the cap's worth of bytes.
  if (text.length <= DOCKER_LOG_BYTES_MAX) {
    return { text, truncated: state.truncated || chunk.truncated };
  }
  const cut = text.length - DOCKER_LOG_BYTES_MAX;
  const line = text.indexOf("\n", cut);
  return { text: text.slice(line === -1 ? cut : line + 1), truncated: true };
}

/** Unchanged lanes keep their identity, so a change re-renders only the lane it touched. */
export function applyDockerResourcesEvent(
  state: DockerResourcesState | null,
  event: DockerResourcesEvent,
): DockerResourcesState {
  if (event.type === "snapshot" || state === null) {
    return {
      engine: event.type === "snapshot" ? event.engine : { status: "none" },
      lanes: event.lanes,
      moreLanes: event.moreLanes,
      diskCountedAt: event.diskCountedAt,
      patchedRows: new Map(),
      pagesEpoch: (state?.pagesEpoch ?? 0) + 1,
      finishedCleanups: state?.finishedCleanups ?? [],
      access: event.access ?? null,
    };
  }
  const removed = new Set(event.removedLanes);
  const changed = new Map(event.lanes.map((lane) => [lane.id, lane]));
  const lanes: Array<DockerLane> = [];
  for (const lane of state.lanes) {
    if (removed.has(lane.id)) continue;
    lanes.push(changed.get(lane.id) ?? lane);
    changed.delete(lane.id);
  }
  // A new lane joins the end of its group; one that changes group keeps its place until reopened.
  for (const lane of changed.values()) {
    const after = lanes.findLastIndex((existing) => laneGroup(existing) <= laneGroup(lane));
    lanes.splice(after + 1, 0, lane);
  }
  let patchedRows = state.patchedRows;
  let pagesEpoch = state.pagesEpoch;
  if (event.resync) {
    patchedRows = new Map();
    pagesEpoch += 1;
  } else if (event.rows.length > 0 || event.removedRows.length > 0) {
    const next = new Map(patchedRows);
    for (const row of event.rows) next.set(dockerResourceKey(row), row);
    for (const key of event.removedRows) next.set(dockerResourceKey(key), null);
    if (next.size > PATCHED_ROWS_MAX) {
      patchedRows = new Map();
      pagesEpoch += 1;
    } else {
      patchedRows = next;
    }
  }
  return {
    engine: state.engine,
    lanes,
    moreLanes: event.moreLanes,
    diskCountedAt: event.diskCountedAt,
    patchedRows,
    pagesEpoch,
    finishedCleanups:
      event.cleanups === undefined || event.cleanups.length === 0
        ? state.finishedCleanups
        : [...state.finishedCleanups, ...event.cleanups].slice(-FINISHED_CLEANUPS_MAX),
    access: event.access ?? state.access,
  };
}

/**
 * One machine's Docker: the summary read on open, the live lanes, pages, the disk count, adopt,
 * Keep, access to yours and Revoke, and answers to the Docker approvals its threads hold.
 */
export function createDockerEnvironmentAtoms<R, E>(
  runtime: Atom.AtomRuntime<EnvironmentRegistry | R, E>,
) {
  // Access lists are queries: whatever changes access here reads every open one again.
  const accessChanged = Atom.family((_environmentId: EnvironmentId) => Atom.make(0));
  const refreshAccess = (
    { environmentId }: { readonly environmentId: EnvironmentId },
    registry: AtomRegistry.AtomRegistry,
  ) => Effect.sync(() => registry.update(accessChanged(environmentId), (count) => count + 1));
  return {
    summary: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:docker:summary",
      tag: WS_METHODS.dockerSummary,
      idleTtlMs: 0,
      staleTimeMs: 0,
    }),
    /** Subscribed only while the page shows it; hidden surfaces drop it. */
    resources: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:docker:resources",
      tag: WS_METHODS.subscribeDockerResources,
      idleTtlMs: 0,
      transform: (events) =>
        events.pipe(
          Stream.mapAccum(
            (): DockerResourcesState | null => null,
            (state, event) => {
              const next = applyDockerResourcesEvent(state, event);
              return [next, [next]] as const;
            },
          ),
        ),
    }),
    /** A container's log; subscribed only while its viewer is open. */
    logs: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:docker:logs",
      tag: WS_METHODS.subscribeDockerLogs,
      idleTtlMs: 0,
      transform: (chunks) =>
        chunks.pipe(
          Stream.mapAccum(
            (): DockerLogsState => ({ text: "", truncated: false }),
            (state, chunk) => {
              const next = appendDockerLogs(state, chunk);
              return [next, [next]] as const;
            },
          ),
        ),
    }),
    /**
     * Live stats of the lanes on screen, summed per lane; subscribed only while they show. Name
     * `lanes` in a stable order: each list is its own subscription.
     */
    stats: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:docker:stats",
      tag: WS_METHODS.subscribeDockerStats,
      idleTtlMs: 0,
      transform: (events, input) =>
        events.pipe(Stream.map((event) => dockerStatsView(event, input.lanes))),
    }),
    list: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:list",
      tag: WS_METHODS.dockerList,
    }),
    refreshDiskUse: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:refresh-disk-use",
      tag: WS_METHODS.dockerRefreshDiskUse,
      concurrency: { mode: "singleFlight", key: ({ environmentId }) => environmentId },
    }),
    /** What Adopt would move and what its config breaks under policy, for its confirmation. */
    previewAdopt: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:preview-adopt",
      tag: WS_METHODS.dockerPreviewAdopt,
    }),
    adopt: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:adopt",
      tag: WS_METHODS.dockerAdopt,
      onSuccess: refreshAccess,
    }),
    release: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:release",
      tag: WS_METHODS.dockerRelease,
    }),
    setKeep: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:set-keep",
      tag: WS_METHODS.dockerSetKeep,
    }),
    /** Access to yours, by thread (`threadId`) or for every thread; read again when it changes. */
    access: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:docker:access",
      tag: WS_METHODS.dockerListAccess,
      idleTtlMs: 0,
      staleTimeMs: 0,
      refreshTrigger: ({ environmentId }) => accessChanged(environmentId),
    }),
    /** The thread's own containers Revoke would stop, for its confirmation. */
    previewRevoke: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:preview-revoke",
      tag: WS_METHODS.dockerPreviewRevoke,
    }),
    revokeAccess: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:revoke-access",
      tag: WS_METHODS.dockerRevokeAccess,
      onSuccess: refreshAccess,
    }),
    stop: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:stop",
      tag: WS_METHODS.dockerStop,
    }),
    start: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:start",
      tag: WS_METHODS.dockerStart,
    }),
    restart: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:restart",
      tag: WS_METHODS.dockerRestart,
    }),
    remove: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:remove",
      tag: WS_METHODS.dockerRemove,
    }),
    /** A lane's Stop and Start: accepted at once; the lane shows each container as it changes. */
    stopLane: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:stop-lane",
      tag: WS_METHODS.dockerStopLane,
    }),
    startLane: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:start-lane",
      tag: WS_METHODS.dockerStartLane,
    }),
    /** The delete prompt's Remove: Noli's maintenance removes them now, in order. */
    scheduleRemoval: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:schedule-removal",
      tag: WS_METHODS.dockerScheduleRemoval,
    }),
    /** What deleting a thread leaves to its project, for the delete prompt. */
    previewThreadDeletion: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:preview-thread-deletion",
      tag: WS_METHODS.dockerPreviewThreadDeletion,
    }),
    /** What removing a project removes, and its volumes, removed only when asked. */
    previewProjectRemoval: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:preview-project-removal",
      tag: WS_METHODS.dockerPreviewProjectRemoval,
    }),
    /** Prune or Clean up: a plan and its single-use token; changing the ticks asks for a new one. */
    previewCleanup: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:preview-cleanup",
      tag: WS_METHODS.dockerPreviewCleanup,
    }),
    /** Accepted at once; `finishedCleanups` on the lanes says when it is done. */
    applyCleanup: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:apply-cleanup",
      tag: WS_METHODS.dockerApplyCleanup,
    }),
    /**
     * A volume's folder and a file's preview, read through a helper on the machine; abort the
     * call when the view moves on, so the machine stops reading.
     */
    listVolumeFiles: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:list-volume-files",
      tag: WS_METHODS.dockerListVolumeFiles,
    }),
    readVolumeFile: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:read-volume-file",
      tag: WS_METHODS.dockerReadVolumeFile,
    }),
    /** The dialog closed: the helper goes now rather than after two idle minutes. */
    closeVolumeFiles: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:close-volume-files",
      tag: WS_METHODS.dockerCloseVolumeFiles,
    }),
    answerApproval: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:docker:answer-approval",
      tag: WS_METHODS.dockerAnswerApproval,
      onSuccess: (target, registry) =>
        target.input.answer === "allowThread" ? refreshAccess(target, registry) : Effect.void,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) => JSON.stringify([environmentId, input.requestId]),
      },
    }),
  };
}
