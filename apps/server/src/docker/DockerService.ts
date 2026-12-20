// oxlint-disable effecttsgo/node-builtin-import -- plan tokens and cleanup IDs are random.
import {
  DOCKER_CLEANUP_DEFAULT_KINDS,
  DOCKER_CLEANUP_ITEMS_MAX,
  DOCKER_CLEANUP_PLAN_TTL_MS,
  DOCKER_CLEANUP_YOURS_MAX,
  DOCKER_LIST_PAGE_MAX,
  DOCKER_STATS_ID_LENGTH,
  DOCKER_TOOL_LIST_MAX,
  DOCKER_UPDATE_COALESCE_MS,
  DockerActionRefused,
  DockerEngineUnavailable,
  type DockerCleanupAccepted,
  type DockerCleanupInput,
  type DockerCleanupItem,
  type DockerCleanupPlan,
  type DockerCleanupResult,
  type DockerToolCleanupInput,
  type DockerToolCleanupResult,
  type DockerStatsEvent,
  type DockerStatsSubscribeInput,
  type DockerToolStatsResult,
  type DockerAccessList,
  type DockerAdoptInput,
  type DockerAdoptPreview,
  type DockerAnswerApprovalInput,
  type DockerApprovalUnavailable,
  type DockerListInput,
  type DockerListAccessInput,
  type DockerAdoptOwner,
  type DockerLaneActionAccepted,
  type DockerListResult,
  type DockerLogsChunk,
  type DockerLogsInput,
  type DockerOwnershipError,
  type DockerReleaseInput,
  type DockerRequestError,
  type DockerResourcesEvent,
  type DockerResourcesSubscribeInput,
  type DockerRevokeAccessInput,
  type DockerRevokePreview,
  type DockerSetKeepInput,
  type DockerSummary,
  type DockerToolInspectResult,
  type DockerToolListResult,
  type DockerToolLogsInput,
  type DockerToolLogsResult,
  type DockerToolTarget,
  type DockerVolumeFile,
  type DockerVolumeFilesInput,
  type DockerVolumeListing,
  type DockerVolumeRef,
  type DockerCleanupRules,
  type DockerProjectRemovalPreview,
  type DockerProjectVolumesRemoval,
  type DockerScheduleRemovalInput,
  type DockerThreadDeletionPreview,
  type ProjectId,
  type ThreadId,
} from "@noli/contracts";
import { formatBytes } from "@noli/shared/formatBytes";
import { resolveDockerCleanup } from "@noli/shared/projectSettings";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FiberSet from "effect/FiberSet";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Stream from "effect/Stream";
import * as NodeCrypto from "node:crypto";

import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as DockerApprovals from "./DockerApprovals.ts";
import * as DockerCleanup from "./DockerCleanup.ts";
import * as DockerEngine from "./DockerEngine.ts";
import * as DockerInventory from "./DockerInventory.ts";
import * as DockerMaintenance from "./DockerMaintenance.ts";
import * as DockerProxy from "./DockerProxy.ts";
import * as DockerResources from "./DockerResources.ts";
import * as DockerStats from "./DockerStats.ts";
import * as DockerVolumeFiles from "./DockerVolumeFiles.ts";
import {
  compareDockerEntries,
  countDockerEntries,
  inDockerScope,
  listDockerLane,
  nextDockerResourcesEvent,
  toDockerResource,
  type DockerResourcesSent,
} from "./DockerLanes.ts";

/** `docker_stats` answers within this, with what it has. */
const DOCKER_TOOL_STATS_WITHIN_MS = 2_800;
/** A summary waits at most this long for the engine to be listed, then answers what it has. */
const SUMMARY_WAIT = Duration.seconds(10);

/** Finished cleanups kept for subscribers that join after them. */
const RECENT_CLEANUPS_MAX = 8;

export class DockerService extends Context.Service<
  DockerService,
  {
    readonly summary: Effect.Effect<DockerSummary>;
    readonly list: (
      input: DockerListInput,
    ) => Effect.Effect<DockerListResult, DockerEngineUnavailable>;
    readonly refreshDiskUse: Effect.Effect<
      DockerSummary,
      DockerEngineUnavailable | DockerRequestError
    >;
    /** Answers a Docker approval in a thread; the caller's scopes were checked for the answer. */
    readonly answerApproval: (
      input: DockerAnswerApprovalInput,
    ) => Effect.Effect<void, DockerApprovalUnavailable>;
    /** What Adopt would move, and what each item's config breaks under policy. */
    readonly previewAdopt: (
      input: DockerAdoptInput,
    ) => Effect.Effect<DockerAdoptPreview, DockerOwnershipError>;
    /** Moves resources of yours to a thread or project; they never passed the proxy's checks. */
    readonly adopt: (input: DockerAdoptInput) => Effect.Effect<void, DockerOwnershipError>;
    /** Returns adopted resources to Yours. */
    readonly release: (input: DockerReleaseInput) => Effect.Effect<void, DockerOwnershipError>;
    /** Keep / unkeep; an agent (MCP) releases only a pin it set. */
    readonly setKeep: (
      input: DockerSetKeepInput,
      actor?: DockerProxy.DockerActor,
    ) => Effect.Effect<void, DockerOwnershipError>;
    readonly listAccess: (
      input: DockerListAccessInput,
    ) => Effect.Effect<DockerAccessList, DockerEngineUnavailable | DockerActionRefused>;
    /** The thread's own containers Revoke would stop, for its confirmation. */
    readonly previewRevoke: (
      input: DockerRevokeAccessInput,
    ) => Effect.Effect<DockerRevokePreview, DockerOwnershipError>;
    readonly revokeAccess: (
      input: DockerRevokeAccessInput,
    ) => Effect.Effect<DockerRevokePreview, DockerOwnershipError>;
    /** The agent an MCP session issued for this thread acts as. */
    readonly agentActor: (
      threadId: ThreadId,
    ) => Effect.Effect<DockerProxy.AgentActor, DockerActionRefused>;
    /** An agent's own resources and yours it has access to (`docker_list`). */
    readonly agentList: (
      actor: DockerProxy.AgentActor,
      scope: "thread" | "project",
    ) => Effect.Effect<DockerToolListResult, DockerOwnershipError>;
    /**
     * Inspect, logs, stop, start, restart and remove check an agent's ownership the way its
     * socket does, asking in the thread for a resource of yours; you may act on anything.
     */
    readonly inspect: (
      target: DockerToolTarget,
      actor?: DockerProxy.DockerActor,
    ) => Effect.Effect<DockerToolInspectResult, DockerOwnershipError>;
    readonly logs: (
      input: DockerToolLogsInput,
      actor?: DockerProxy.DockerActor,
    ) => Effect.Effect<DockerToolLogsResult, DockerOwnershipError>;
    readonly stop: (
      container: string,
      actor?: DockerProxy.DockerActor,
    ) => Effect.Effect<string, DockerOwnershipError>;
    readonly start: (
      container: string,
      actor?: DockerProxy.DockerActor,
    ) => Effect.Effect<string, DockerOwnershipError>;
    readonly restart: (
      container: string,
      actor?: DockerProxy.DockerActor,
    ) => Effect.Effect<string, DockerOwnershipError>;
    readonly remove: (
      target: DockerToolTarget,
      actor?: DockerProxy.DockerActor,
    ) => Effect.Effect<string, DockerOwnershipError>;
    /** What deleting the thread would leave to its project under the rules that are off. */
    readonly previewThreadDeletion: (
      threadId: ThreadId,
    ) => Effect.Effect<DockerThreadDeletionPreview, DockerOwnershipError>;
    /** Thread or project resources Noli's maintenance removes now (the delete prompt's Remove). */
    readonly scheduleRemoval: (
      input: DockerScheduleRemovalInput,
    ) => Effect.Effect<void, DockerOwnershipError>;
    readonly previewProjectRemoval: (
      projectId: ProjectId,
    ) => Effect.Effect<DockerProjectRemovalPreview, DockerOwnershipError>;
    /**
     * The deletion effect: applies the rules resolved at deletion to the thread's rows, without
     * the engine. Removals wait for the maintenance timer; the rest moves to the project.
     */
    readonly cleanupForThread: (
      threadId: ThreadId,
      rules: DockerCleanupRules,
    ) => Effect.Effect<void>;
    /** The archive effect: stops the thread's running containers, if it is still archived. */
    readonly suspendForArchive: (threadId: ThreadId) => Effect.Effect<void>;
    /** The unarchive effect: starts what archive stopped, if it is still unarchived. */
    readonly resumeForUnarchive: (threadId: ThreadId) => Effect.Effect<void>;
    /** Project removal: everything of it and its threads goes, volumes only those agreed to. */
    readonly removeForProject: (
      projectId: ProjectId,
      volumes: DockerProjectVolumesRemoval | null,
    ) => Effect.Effect<void>;
    /**
     * Prune or Clean up: the plan and a token for its ticked items. An agent's scope is its own
     * thread, or its project's resources too when granted, never everything.
     */
    readonly previewCleanup: (
      input: DockerCleanupInput,
      actor?: DockerProxy.DockerActor,
    ) => Effect.Effect<DockerCleanupPlan, DockerOwnershipError>;
    /**
     * Takes the plan's token and answers once accepted; the removals run after, each item
     * rechecked, and end with a notice (on the lanes; in the thread for an agent).
     */
    readonly applyCleanup: (
      planToken: string,
      actor?: DockerProxy.DockerActor,
    ) => Effect.Effect<DockerCleanupAccepted, DockerOwnershipError>;
    /** `docker_cleanup`: a preview by default, or the plan applied with its token. */
    readonly agentCleanup: (
      actor: DockerProxy.AgentActor,
      input: DockerToolCleanupInput,
    ) => Effect.Effect<DockerToolCleanupResult, DockerOwnershipError>;
    /**
     * Your Stop or Start on a thread's or project's lane: answers with how many containers it
     * acts on, then stops or starts them one by one (a stop can take Docker's whole timeout).
     */
    readonly laneAction: (
      action: "stop" | "start",
      owner: DockerAdoptOwner,
    ) => Effect.Effect<DockerLaneActionAccepted, DockerOwnershipError>;
    /** Your view of a container's log: its last lines, then new ones while `follow` holds. */
    readonly subscribeLogs: (
      input: DockerLogsInput,
    ) => Stream.Stream<DockerLogsChunk, DockerOwnershipError>;
    /** Live CPU, memory and network of the running containers in the lanes a client shows. */
    readonly subscribeStats: (input: DockerStatsSubscribeInput) => Stream.Stream<DockerStatsEvent>;
    /**
     * `docker_stats`: the thread's running containers (and the project's when granted), each
     * with its latest sample or one read now on a free slot, answered within 3 seconds.
     */
    readonly agentStats: (
      actor: DockerProxy.AgentActor,
      scope: "thread" | "project",
    ) => Effect.Effect<DockerToolStatsResult, DockerOwnershipError>;
    /**
     * Your read of a Thread or Project volume, through a helper container that is never started:
     * a folder's direct entries, or the first 256 KB of a file.
     */
    readonly listVolumeFiles: (
      input: DockerVolumeFilesInput,
    ) => Effect.Effect<DockerVolumeListing, DockerOwnershipError>;
    readonly readVolumeFile: (
      input: DockerVolumeFilesInput,
    ) => Effect.Effect<DockerVolumeFile, DockerOwnershipError>;
    /** The volume's dialog closed; its helper is removed after the answer. */
    readonly closeVolumeFiles: (volume: DockerVolumeRef) => Effect.Effect<void>;
    /** A bounded snapshot, then coalesced updates; the engine is watched while it is open. */
    readonly subscribeResources: (
      input: DockerResourcesSubscribeInput,
    ) => Stream.Stream<DockerResourcesEvent>;
  }
>()("noli/docker/DockerService") {}

type DockerOwnerLike =
  | { readonly kind: "thread"; readonly threadId: ThreadId; readonly projectId: ProjectId }
  | { readonly kind: "project"; readonly projectId: ProjectId }
  | { readonly kind: "user" };

const SKIP_WORDS = {
  kept: "kept",
  waiting: "already waiting to be removed",
  shared: "also used by another thread",
  otherTags: "with tags this thread didn't make",
  inUse: "in use",
} as const;

const listNames = (names: ReadonlyArray<string>) =>
  names.length <= 1 ? (names[0] ?? "") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;

const unavailable = (view: DockerInventory.DockerInventoryView) =>
  new DockerEngineUnavailable({
    endpoint:
      view.state.engine?.status === "unavailable" ? view.state.engine.endpoint.socketPath : null,
  });

const make = Effect.gen(function* () {
  const engine = yield* DockerEngine.DockerEngine;
  const inventory = yield* DockerInventory.DockerInventory;
  const settings = yield* ServerSettings.ServerSettingsService;
  const approvals = yield* DockerApprovals.DockerApprovals;
  const proxy = yield* DockerProxy.DockerProxy;
  const resources = yield* DockerResources.DockerResources;
  const projections = yield* ProjectionStore.ProjectionStoreV2;
  const stats = yield* DockerStats.DockerStats;
  const volumeFiles = yield* DockerVolumeFiles.DockerVolumeFiles;
  const user: DockerProxy.DockerActor = { kind: "user" };

  const summaryOf = Effect.fnUntraced(function* (view: DockerInventory.DockerInventoryView) {
    const setting = yield* settings.getSettings.pipe(
      Effect.map((current) => current.dockerEngine),
      Effect.orElseSucceed(() => ""),
    );
    const { candidates, selected } = yield* engine.discover(setting);
    const byOwner = { thread: [], project: [], user: [] } as Record<
      "thread" | "project" | "user",
      Array<DockerInventory.DockerEntry>
    >;
    for (const entry of view.entries.values()) byOwner[entry.owner.kind].push(entry);
    return {
      engine:
        view.state.engine ??
        (selected === null
          ? { status: "none" as const }
          : { status: "unavailable" as const, endpoint: selected }),
      candidates,
      counts: view.state.listed
        ? {
            thread: countDockerEntries(byOwner.thread),
            project: countDockerEntries(byOwner.project),
            user: countDockerEntries(byOwner.user),
          }
        : null,
      diskUse: view.state.diskUse,
    } satisfies DockerSummary;
  });

  const summary = Effect.gen(function* () {
    yield* inventory.acquire;
    const view = yield* inventory.ready.pipe(
      Effect.timeoutOption(SUMMARY_WAIT),
      Effect.flatMap((ready) =>
        ready._tag === "Some" ? Effect.succeed(ready.value) : inventory.view,
      ),
    );
    return yield* summaryOf(view);
  }).pipe(Effect.scoped, Effect.withSpan("DockerService.summary"));

  const list = Effect.fn("DockerService.list")(function* (input: DockerListInput) {
    yield* inventory.acquire;
    const view = yield* inventory.ready;
    if (view.state.engine?.status !== "connected") return yield* unavailable(view);
    const engineId = view.state.engine.engine.id;
    const page = listDockerLane({
      entries: view.entries.values(),
      scope: input.scope,
      lane: input.lane,
      kind: input.kind,
      offset: input.offset,
      limit: Math.min(input.limit, DOCKER_LIST_PAGE_MAX),
    });
    return {
      rows: page.rows.map((entry) => toDockerResource(entry, engineId, view.sizes)),
      total: page.total,
    } satisfies DockerListResult;
  }, Effect.scoped);

  const refreshDiskUse = inventory.refreshDiskUse.pipe(
    Effect.andThen(inventory.view),
    Effect.flatMap(summaryOf),
    Effect.withSpan("DockerService.refreshDiskUse"),
  );

  const finishedCleanups = yield* PubSub.unbounded<DockerCleanupResult>();
  // A dialog subscribes once its cleanup is accepted, and a client may reconnect meanwhile; a
  // result stays for as long as the dialog waits for it, so a subscriber that joins late sees it.
  const recentCleanups: Array<{ readonly result: DockerCleanupResult; readonly atMs: number }> = [];
  const recentSince = (nowMs: number) =>
    recentCleanups
      .filter((recent) => nowMs - recent.atMs < DOCKER_CLEANUP_PLAN_TTL_MS)
      .map((recent) => recent.result);
  const background = yield* FiberSet.make<void, never>();

  const laneAction = Effect.fn("DockerService.laneAction")(function* (
    action: "stop" | "start",
    owner: DockerAdoptOwner,
  ) {
    yield* inventory.acquire;
    const view = yield* inventory.ready;
    if (view.state.engine?.status !== "connected") return yield* unavailable(view);
    const ids: Array<string> = [];
    for (const entry of view.entries.values()) {
      if (entry.kind !== "container") continue;
      const owned =
        owner.kind === "thread"
          ? entry.owner.kind === "thread" && entry.owner.threadId === owner.threadId
          : entry.owner.kind === "project" && entry.owner.projectId === owner.projectId;
      const running = entry.state === "running" || entry.state === "paused";
      if (owned && running === (action === "stop")) ids.push(entry.id);
    }
    yield* FiberSet.run(background)(
      Effect.forEach(
        ids,
        (id) =>
          proxy
            .containerAction(action, id, user)
            .pipe(
              Effect.catchCause((cause) =>
                Effect.logWarning(`Docker could not ${action} a container.`, cause),
              ),
            ),
        { discard: true },
      ),
    );
    return { count: ids.length } satisfies DockerLaneActionAccepted;
  }, Effect.scoped);

  const subscribeResources = (input: DockerResourcesSubscribeInput) =>
    Stream.unwrap(
      Effect.gen(function* () {
        yield* inventory.acquire;
        // Subscribed before reading the recent ones, so none finishes in between unseen.
        const finished = yield* PubSub.subscribe(finishedCleanups);
        let sent: DockerResourcesSent | null = null;
        // Finished cleanups ride on the next update; one comes even when nothing else changed.
        let cleanups: Array<DockerCleanupResult> = recentSince(yield* Clock.currentTimeMillis);
        const message = inventory.view.pipe(
          Effect.map((view): ReadonlyArray<DockerResourcesEvent> => {
            const next = nextDockerResourcesEvent(view, input, sent);
            if (next === null) return [];
            sent = next.sent;
            if (cleanups.length === 0) return next.event === null ? [] : [next.event];
            const done = cleanups;
            cleanups = [];
            if (next.event !== null && next.event.type === "update") {
              return [{ ...next.event, cleanups: done }];
            }
            const update: DockerResourcesEvent = {
              type: "update",
              lanes: [],
              removedLanes: [],
              moreLanes: next.sent.moreLanes,
              rows: [],
              removedRows: [],
              resync: false,
              diskCountedAt: view.state.diskUse?.countedAt ?? null,
              cleanups: done,
            };
            return next.event === null ? [update] : [next.event, update];
          }),
        );

        return Stream.merge(
          inventory.changes.pipe(Stream.map(() => null)),
          Stream.fromSubscription(finished),
        ).pipe(
          Stream.groupedWithin(Number.MAX_SAFE_INTEGER, DOCKER_UPDATE_COALESCE_MS),
          Stream.mapEffect((batch) =>
            Effect.suspend(() => {
              for (const result of batch) if (result !== null) cleanups.push(result);
              return message;
            }),
          ),
          Stream.flattenIterable,
        );
      }),
    );

  const answerApproval = Effect.fn("DockerService.answerApproval")(function* (
    input: DockerAnswerApprovalInput,
  ) {
    yield* approvals.answer(input);
  });

  const previewAdopt = Effect.fn("DockerService.previewAdopt")(function* (input: DockerAdoptInput) {
    return yield* proxy.previewAdopt(input);
  });
  const adopt = Effect.fn("DockerService.adopt")(function* (input: DockerAdoptInput) {
    yield* proxy.adopt(input);
  });
  const release = Effect.fn("DockerService.release")(function* (input: DockerReleaseInput) {
    yield* proxy.releaseAdopted(input.target);
  });
  const setKeep = Effect.fn("DockerService.setKeep")(function* (
    input: DockerSetKeepInput,
    actor: DockerProxy.DockerActor = user,
  ) {
    yield* proxy.setKeep(input, actor);
  });
  const listAccess = Effect.fn("DockerService.listAccess")(function* (
    input: DockerListAccessInput,
  ) {
    return yield* proxy.listAccess(input);
  });
  const previewRevoke = Effect.fn("DockerService.previewRevoke")(function* (
    input: DockerRevokeAccessInput,
  ) {
    return yield* proxy.previewRevoke(input);
  });
  const revokeAccess = Effect.fn("DockerService.revokeAccess")(function* (
    input: DockerRevokeAccessInput,
  ) {
    return yield* proxy.revokeAccess(input);
  });

  const agentActor = Effect.fn("DockerService.agentActor")(function* (threadId: ThreadId) {
    return yield* proxy.agentActor(threadId);
  });
  const agentStats = Effect.fn("DockerService.agentStats")(function* (
    actor: DockerProxy.AgentActor,
    scope: "thread" | "project",
  ) {
    const startedAt = yield* Clock.currentTimeMillis;
    if (scope === "project" && !actor.projectScope) {
      return yield* new DockerActionRefused({
        reason:
          "Noli: agents may act on this project's Docker resources only when the user allows it in Settings › Agents › Docker. Scope thread reads this thread's.",
      });
    }
    yield* inventory.acquire;
    const view = yield* inventory.ready.pipe(
      Effect.timeoutOption(Duration.seconds(1)),
      Effect.flatMap((ready) =>
        ready._tag === "Some" ? Effect.succeed(ready.value) : inventory.view,
      ),
    );
    if (view.state.engine?.status !== "connected") return yield* unavailable(view);
    const running = [...view.entries.values()]
      .filter(
        ({ kind, state, owner }) =>
          kind === "container" &&
          state === "running" &&
          ((owner.kind === "thread" && owner.threadId === actor.threadId) ||
            (owner.kind === "project" &&
              scope === "project" &&
              owner.projectId === actor.projectId)),
      )
      .toSorted(compareDockerEntries)
      .slice(0, DOCKER_TOOL_LIST_MAX);
    const elapsed = (yield* Clock.currentTimeMillis) - startedAt;
    const read = yield* stats.read(
      running.map(({ id }) => id),
      DOCKER_TOOL_STATS_WITHIN_MS - elapsed,
    );
    const containers = running.flatMap((entry) => {
      const value = read.values.get(entry.id);
      if (value === undefined) return [];
      const limit = value.memoryLimitBytes;
      return [
        {
          id: entry.id.slice(0, DOCKER_STATS_ID_LENGTH),
          name: entry.name,
          cpuPercent: Math.round(value.cpuPercent * 10) / 10,
          memoryBytes: Math.round(value.memoryBytes),
          memoryLimitBytes:
            limit > 0 && limit < read.machine.memoryBytes ? Math.round(limit) : null,
          networkReceivedBytesPerSecond: value.receivedPerSecond,
          networkSentBytesPerSecond: value.sentPerSecond,
        },
      ];
    });
    return {
      containers,
      notSampled: running.length - containers.length,
      machine: read.machine,
    } satisfies DockerToolStatsResult;
  }, Effect.scoped);

  const agentList = Effect.fn("DockerService.agentList")(function* (
    actor: DockerProxy.AgentActor,
    scope: "thread" | "project",
  ) {
    return yield* proxy.agentList(actor, scope);
  });
  const inspect = Effect.fn("DockerService.inspect")(function* (
    target: DockerToolTarget,
    actor: DockerProxy.DockerActor = user,
  ) {
    return yield* proxy.inspect(target, actor);
  });
  const logs = Effect.fn("DockerService.logs")(function* (
    input: DockerToolLogsInput,
    actor: DockerProxy.DockerActor = user,
  ) {
    return yield* proxy.logs(input, actor);
  });
  const stop = Effect.fn("DockerService.stop")(function* (
    container: string,
    actor: DockerProxy.DockerActor = user,
  ) {
    return yield* proxy.containerAction("stop", container, actor);
  });
  const start = Effect.fn("DockerService.start")(function* (
    container: string,
    actor: DockerProxy.DockerActor = user,
  ) {
    return yield* proxy.containerAction("start", container, actor);
  });
  const restart = Effect.fn("DockerService.restart")(function* (
    container: string,
    actor: DockerProxy.DockerActor = user,
  ) {
    return yield* proxy.containerAction("restart", container, actor);
  });
  const remove = Effect.fn("DockerService.remove")(function* (
    target: DockerToolTarget,
    actor: DockerProxy.DockerActor = user,
  ) {
    return yield* proxy.remove(target, actor);
  });

  const previewThreadDeletion = Effect.fn("DockerService.previewThreadDeletion")(function* (
    threadId: ThreadId,
  ) {
    const thread = yield* projections.findThread(threadId).pipe(Effect.orElseSucceed(() => null));
    if (thread === null)
      return { engineId: null, items: [], more: 0 } satisfies DockerThreadDeletionPreview;
    const current = yield* settings.getSettings.pipe(Effect.orElseSucceed(() => null));
    if (current === null)
      return { engineId: null, items: [], more: 0 } satisfies DockerThreadDeletionPreview;
    return yield* proxy.previewThreadDeletion(
      threadId,
      resolveDockerCleanup(current, thread.projectId),
    );
  });
  const scheduleRemoval = Effect.fn("DockerService.scheduleRemoval")(function* (
    input: DockerScheduleRemovalInput,
  ) {
    const nowMs = yield* Clock.currentTimeMillis;
    // The engine the preview read, from its rows: connected or not.
    yield* resources.rows(input.engineId).pipe(
      Effect.flatMap((rows) =>
        resources.apply(DockerMaintenance.planDockerScheduledRemoval(input, rows, nowMs)),
      ),
      Effect.catch((cause) =>
        Effect.logWarning("Could not schedule Docker removals.", cause).pipe(
          Effect.andThen(
            Effect.fail(new DockerActionRefused({ reason: "Noli could not record that change." })),
          ),
        ),
      ),
    );
  });
  const previewProjectRemoval = Effect.fn("DockerService.previewProjectRemoval")(function* (
    projectId: ProjectId,
  ) {
    return yield* proxy.previewProjectRemoval(projectId);
  });

  const quietly =
    (operation: string) =>
    <E>(effect: Effect.Effect<void, E>) =>
      effect.pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning(`Docker ${operation} did not finish.`, cause),
        ),
      );

  const cleanupForThread = Effect.fn("DockerService.cleanupForThread")(function* (
    threadId: ThreadId,
    rules: DockerCleanupRules,
  ) {
    const thread = yield* projections.findThread(threadId);
    if (thread !== null && thread.deletedAt === null) return;
    const nowMs = yield* Clock.currentTimeMillis;
    const rows = yield* resources.threadRows(threadId);
    yield* resources.apply(DockerMaintenance.planDockerThreadCleanup(threadId, rows, rules, nowMs));
    // Unbinding already ended the thread's access to yours; again here in case it ran early.
    yield* resources.endAccess(threadId);
  }, quietly("cleanup after a thread's deletion"));

  const suspendForArchive = Effect.fn("DockerService.suspendForArchive")(function* (
    threadId: ThreadId,
  ) {
    const thread = yield* projections.findThread(threadId);
    if (thread === null || thread.archivedAt === null || thread.deletedAt !== null) return;
    const rows = (yield* resources.threadRows(threadId)).filter(
      (row) => row.kind === "container" && row.owner.kind === "thread",
    );
    if (rows.length === 0) return;
    const { stopped, removedByDocker } = yield* proxy.suspendThread(rows);
    const parts = [
      ...(stopped.length > 0
        ? [`Archived: stopped ${listNames(stopped)}; unarchiving starts them again.`]
        : []),
      ...(removedByDocker.length > 0
        ? [
            `${listNames(removedByDocker)} ran with --rm, so Docker removed ${removedByDocker.length === 1 ? "it" : "them"} with ${removedByDocker.length === 1 ? "its" : "their"} anonymous volumes when stopped; unarchiving can't bring ${removedByDocker.length === 1 ? "it" : "them"} back.`,
          ]
        : []),
    ];
    if (parts.length > 0) yield* approvals.notice(threadId, parts.join(" "));
  }, quietly("stop on archive"));

  const resumeForUnarchive = Effect.fn("DockerService.resumeForUnarchive")(function* (
    threadId: ThreadId,
  ) {
    const thread = yield* projections.findThread(threadId);
    if (thread === null || thread.archivedAt !== null || thread.deletedAt !== null) return;
    const rows = (yield* resources.threadRows(threadId)).filter(
      (row) => row.kind === "container" && row.stoppedBy === "archive",
    );
    if (rows.length === 0) return;
    const failed = yield* proxy.resumeThread(rows);
    if (failed.length > 0) {
      yield* approvals.notice(
        threadId,
        `Unarchived, but not every container started again: ${failed.join(" ")}`,
      );
    }
  }, quietly("start on unarchive"));

  const removeForProject = Effect.fn("DockerService.removeForProject")(function* (
    projectId: ProjectId,
    volumes: DockerProjectVolumesRemoval | null,
  ) {
    const nowMs = yield* Clock.currentTimeMillis;
    const rows = yield* resources.projectRows(projectId);
    yield* resources.apply(
      DockerMaintenance.planDockerProjectRemoval(projectId, rows, volumes, nowMs),
    );
  }, quietly("cleanup after a project's removal"));

  const plans = new DockerCleanup.DockerCleanupPlans();
  const actorKey = (actor: DockerProxy.DockerActor) =>
    actor.kind === "user" ? "user" : `agent:${actor.threadId}`;
  const agentOwns = (actor: DockerProxy.AgentActor, owner: DockerOwnerLike, project: boolean) =>
    (owner.kind === "thread" && owner.threadId === actor.threadId) ||
    (project && owner.kind === "project" && owner.projectId === actor.projectId);

  /** Whose resources the actor may clean up in this scope, and what the plan only counts. */
  const cleanupReach = Effect.fnUntraced(function* (
    input: DockerCleanupInput,
    actor: DockerProxy.DockerActor,
  ) {
    if (actor.kind === "user") {
      return {
        removes: (entry: DockerInventory.DockerEntry) =>
          (input.preset === "prune"
            ? entry.owner.kind === "thread"
            : entry.owner.kind !== "user") && inDockerScope(entry, input.scope),
        projectInScope:
          input.preset === "prune"
            ? (entry: DockerInventory.DockerEntry) => inDockerScope(entry, input.scope)
            : null,
        yours: input.scope.kind === "all",
      };
    }
    const scope = input.scope;
    const project = scope.kind === "project";
    if (
      scope.kind === "all" ||
      (scope.kind === "thread" && scope.threadId !== actor.threadId) ||
      (scope.kind === "project" && (scope.projectId !== actor.projectId || !actor.projectScope))
    ) {
      return yield* new DockerActionRefused({
        reason:
          scope.kind === "project"
            ? "Noli: agents may clean up this project's resources only when the user allows it; clean up this thread's instead."
            : "Noli: an agent cleans up only its own thread's resources.",
      });
    }
    return {
      removes: (entry: DockerInventory.DockerEntry) => agentOwns(actor, entry.owner, project),
      projectInScope: null,
      yours: false,
    };
  });

  const cleanupItem = (
    entry: DockerInventory.DockerEntry,
    category: DockerCleanupItem["category"],
    selected: boolean,
    sizeBytes: number | undefined,
    removeAfterMs: number | null,
  ): DockerCleanupItem => ({
    kind: entry.kind,
    id: entry.id,
    name: entry.name,
    owner: entry.owner,
    category,
    selected,
    ...(sizeBytes === undefined ? {} : { sizeBytes }),
    ...(entry.state === undefined ? {} : { state: entry.state }),
    ...(entry.kind === "image" ? { tags: entry.tags ?? [] } : {}),
    ...(removeAfterMs === null ? {} : { removeAfter: DateTime.makeUnsafe(removeAfterMs) }),
    createdAt: DateTime.makeUnsafe(entry.createdAtMs),
  });

  const previewCleanup = Effect.fn("DockerService.previewCleanup")(function* (
    input: DockerCleanupInput,
    actor: DockerProxy.DockerActor = user,
  ) {
    const reach = yield* cleanupReach(input, actor);
    yield* inventory.acquire;
    const view = yield* inventory.ready;
    if (view.state.engine?.status !== "connected") return yield* unavailable(view);
    const engineId = view.state.engine.engine.id;
    const draft = DockerCleanup.planDockerCleanup({
      entries: view.entries.values(),
      rows: yield* resources.rows(engineId),
      sizes: view.sizes,
      preset: input.preset,
      removes: reach.removes,
      kinds: new Set(input.kinds ?? DOCKER_CLEANUP_DEFAULT_KINDS),
      toggled: new Set((input.toggled ?? []).map((key) => `${key.kind}:${key.id}`)),
      yours: reach.yours,
      projectInScope: reach.projectInScope,
    });
    const nowMs = yield* Clock.currentTimeMillis;
    const selected = draft.candidates.filter((candidate) => candidate.selected);
    const planToken = NodeCrypto.randomBytes(24).toString("base64url");
    plans.issue(
      planToken,
      {
        actor: actorKey(actor),
        engineId,
        expiresAtMs: nowMs + DOCKER_CLEANUP_PLAN_TTL_MS,
        items: selected.map(({ row, sizeBytes }) => ({ row, sizeBytes })),
      },
      nowMs,
    );
    const yours = draft.yours;
    return {
      planToken,
      expiresAt: DateTime.makeUnsafe(nowMs + DOCKER_CLEANUP_PLAN_TTL_MS),
      preset: input.preset,
      items: draft.candidates
        .slice(0, DOCKER_CLEANUP_ITEMS_MAX)
        .map((candidate) =>
          cleanupItem(
            candidate.entry,
            candidate.category,
            candidate.selected,
            candidate.sizeBytes,
            candidate.row.removeAfterMs,
          ),
        ),
      moreItems: Math.max(0, draft.candidates.length - DOCKER_CLEANUP_ITEMS_MAX),
      kinds: DockerCleanup.dockerCleanupKindTotals(draft.candidates),
      skipped: draft.skipped,
      selectedCount: selected.length,
      totalBytes: selected.reduce((total, item) => total + (item.sizeBytes ?? 0), 0),
      yours:
        yours === null
          ? null
          : {
              kinds: DockerCleanup.dockerCleanupKindTotals(yours),
              items: yours
                .slice(0, DOCKER_CLEANUP_YOURS_MAX)
                .map((item) => cleanupItem(item.entry, item.category, false, item.sizeBytes, null)),
              more: Math.max(0, yours.length - DOCKER_CLEANUP_YOURS_MAX),
            },
      project: draft.project,
      buildCacheBytes: view.state.diskUse?.buildCacheBytes ?? null,
      diskCountedAt: view.state.diskUse?.countedAt ?? null,
    } satisfies DockerCleanupPlan;
  }, Effect.scoped);

  type PlannedItem = DockerCleanup.DockerCleanupStoredPlan["items"][number];

  /** The plan's removals, in order; images in passes, since one can be another's parent. */
  const runCleanup = Effect.fnUntraced(
    function* (
      cleanupId: string,
      items: ReadonlyArray<PlannedItem>,
      actor: DockerProxy.DockerActor,
    ) {
      let removed = 0;
      let freedBytes = 0;
      const removeOne = (item: PlannedItem) =>
        proxy.removePlanned(item.row).pipe(
          Effect.catchCause((cause) =>
            Effect.logWarning("Could not remove a Docker resource in a cleanup.", cause).pipe(
              Effect.as({ kind: "unavailable" } as const),
            ),
          ),
          Effect.map((outcome) => {
            if (outcome.kind !== "removed") return outcome;
            removed += 1;
            freedBytes += item.sizeBytes ?? 0;
            return outcome;
          }),
        );
      for (const group of DockerCleanup.orderDockerCleanup(items)) {
        if (group[0]?.row.kind !== "image") {
          yield* Effect.forEach(group, removeOne, {
            concurrency: group[0]?.row.kind === "container" ? 4 : 1,
            discard: true,
          });
          continue;
        }
        let pending: ReadonlyArray<PlannedItem> = group;
        for (;;) {
          const before = removed;
          const refused: Array<PlannedItem> = [];
          for (const item of pending) {
            if ((yield* removeOne(item)).kind === "kept") refused.push(item);
          }
          if (refused.length === 0 || removed === before) break;
          pending = refused;
        }
      }
      const result: DockerCleanupResult = {
        cleanupId,
        removed,
        skipped: items.length - removed,
        freedBytes,
      };
      const nowMs = yield* Clock.currentTimeMillis;
      recentCleanups.push({ result, atMs: nowMs });
      recentCleanups.splice(0, recentCleanups.length - RECENT_CLEANUPS_MAX);
      yield* PubSub.publish(finishedCleanups, result);
      if (actor.kind === "agent") {
        yield* approvals.notice(
          actor.threadId,
          [
            `Docker cleanup finished: removed ${removed} of ${items.length}, freeing about ${formatBytes(freedBytes)}.`,
            ...(result.skipped > 0
              ? [`${result.skipped} skipped: changed since the preview, or Docker refused.`]
              : []),
          ].join(" "),
        );
      }
    },
    Effect.catchCause((cause) => Effect.logWarning("A Docker cleanup did not finish.", cause)),
  );

  const applyCleanup = Effect.fn("DockerService.applyCleanup")(function* (
    planToken: string,
    actor: DockerProxy.DockerActor = user,
  ) {
    // Authority is checked again: the agent's Docker or project scope may have been turned off.
    const current = actor.kind === "agent" ? yield* proxy.agentActor(actor.threadId) : actor;
    const nowMs = yield* Clock.currentTimeMillis;
    const plan = plans.take(planToken, actorKey(current), nowMs);
    if (typeof plan === "string") {
      return yield* new DockerActionRefused({
        reason:
          plan === "expired"
            ? "Noli: that cleanup plan expired (plans last 10 minutes); preview it again."
            : "Noli: that cleanup plan isn't one this machine issued to you, or it was already used; preview it again.",
      });
    }
    const items =
      current.kind === "agent"
        ? plan.items.filter(({ row }) => agentOwns(current, row.owner, current.projectScope))
        : plan.items;
    const cleanupId = NodeCrypto.randomUUID();
    yield* FiberSet.run(background)(runCleanup(cleanupId, items, current));
    return {
      cleanupId,
      count: items.length,
      estimateBytes: items.reduce((total, item) => total + (item.sizeBytes ?? 0), 0),
    } satisfies DockerCleanupAccepted;
  });

  const agentCleanup = Effect.fn("DockerService.agentCleanup")(function* (
    actor: DockerProxy.AgentActor,
    input: DockerToolCleanupInput,
  ) {
    if (input.planToken !== undefined) {
      const accepted = yield* applyCleanup(input.planToken, actor);
      return {
        items: [],
        more: 0,
        result: `Removing ${accepted.count} Docker resources, about ${formatBytes(accepted.estimateBytes)}. Each is checked again first; a notice in this thread says what was freed.`,
      } satisfies DockerToolCleanupResult;
    }
    const plan = yield* previewCleanup(
      {
        preset: "prune",
        scope:
          input.scope === "project"
            ? { kind: "project", projectId: actor.projectId }
            : { kind: "thread", threadId: actor.threadId },
        ...(input.kinds === undefined ? {} : { kinds: input.kinds }),
      },
      actor,
    );
    const selected = plan.items.filter((item) => item.selected);
    const skipped = plan.skipped
      .filter((entry) => entry.reason !== "inUse")
      .map(
        (entry) =>
          `${entry.count} ${entry.kind}${entry.count === 1 ? "" : "s"} ${SKIP_WORDS[entry.reason]}`,
      );
    return {
      ...(plan.selectedCount === 0 ? {} : { planToken: plan.planToken }),
      items: selected.slice(0, DOCKER_TOOL_LIST_MAX).map((item) => ({
        kind: item.kind,
        id: item.kind === "volume" ? item.id : item.id.replace(/^sha256:/, "").slice(0, 12),
        name: item.name,
        category: item.category,
        ...(item.sizeBytes === undefined ? {} : { sizeBytes: item.sizeBytes }),
      })),
      more: Math.max(0, plan.selectedCount - Math.min(selected.length, DOCKER_TOOL_LIST_MAX)),
      result: [
        plan.selectedCount === 0
          ? "Nothing to remove."
          : `Preview: ${plan.selectedCount} to remove, about ${formatBytes(plan.totalBytes)}. Nothing was removed; call again with planToken to apply this plan.`,
        ...(skipped.length > 0 ? [`Left alone: ${skipped.join(", ")}.`] : []),
      ].join(" "),
    } satisfies DockerToolCleanupResult;
  });

  return DockerService.of({
    previewCleanup,
    applyCleanup,
    agentCleanup,
    previewThreadDeletion,
    scheduleRemoval,
    previewProjectRemoval,
    cleanupForThread,
    suspendForArchive,
    resumeForUnarchive,
    removeForProject,
    agentActor,
    agentList,
    inspect,
    logs,
    stop,
    start,
    restart,
    remove,
    summary,
    list,
    refreshDiskUse,
    subscribeResources,
    subscribeLogs: proxy.logStream,
    subscribeStats: stats.subscribe,
    listVolumeFiles: volumeFiles.list,
    readVolumeFile: volumeFiles.read,
    closeVolumeFiles: volumeFiles.close,
    agentStats,
    laneAction,
    answerApproval,
    previewAdopt,
    adopt,
    release,
    setKeep,
    listAccess,
    previewRevoke,
    revokeAccess,
  });
});

/** The service with the inventory and engine it reads, the proxy, and each thread's environment. */
export const layer = Layer.mergeAll(
  Layer.effect(DockerService, make),
  DockerProxy.layerAgentThreadEnvironment,
  DockerMaintenance.layer,
).pipe(
  Layer.provideMerge(DockerProxy.layer),
  Layer.provideMerge(DockerApprovals.layer),
  Layer.provideMerge(DockerVolumeFiles.layer),
  Layer.provideMerge(DockerStats.layer),
  Layer.provideMerge(DockerInventory.layer),
  Layer.provideMerge(DockerResources.layer),
  Layer.provideMerge(DockerEngine.layer),
);
