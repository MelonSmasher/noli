import {
  DOCKER_LIST_PAGE_MAX,
  DOCKER_UPDATE_COALESCE_MS,
  DockerEngineUnavailable,
  type DockerAccessList,
  type DockerAdoptInput,
  type DockerAdoptPreview,
  type DockerAnswerApprovalInput,
  type DockerApprovalUnavailable,
  type DockerListInput,
  type DockerListAccessInput,
  type DockerListResult,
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
  type DockerActionRefused,
  type DockerCleanupRules,
  type DockerProjectRemovalPreview,
  type DockerResourceKey,
  type DockerThreadDeletionPreview,
  type ProjectId,
  type ThreadId,
} from "@noli/contracts";
import { resolveDockerCleanup } from "@noli/shared/projectSettings";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";

import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as DockerApprovals from "./DockerApprovals.ts";
import * as DockerEngine from "./DockerEngine.ts";
import * as DockerInventory from "./DockerInventory.ts";
import * as DockerMaintenance from "./DockerMaintenance.ts";
import * as DockerProxy from "./DockerProxy.ts";
import * as DockerResources from "./DockerResources.ts";
import {
  countDockerEntries,
  listDockerLane,
  nextDockerResourcesEvent,
  toDockerResource,
  type DockerResourcesSent,
} from "./DockerLanes.ts";

/** A summary waits at most this long for the engine to be listed, then answers what it has. */
const SUMMARY_WAIT = Duration.seconds(10);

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
    ) => Effect.Effect<DockerAccessList, DockerEngineUnavailable>;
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
      resources: ReadonlyArray<DockerResourceKey>,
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
    /** Project removal: everything of it and its threads goes, volumes only when asked. */
    readonly removeForProject: (projectId: ProjectId, volumes: boolean) => Effect.Effect<void>;
    /** A bounded snapshot, then coalesced updates; the engine is watched while it is open. */
    readonly subscribeResources: (
      input: DockerResourcesSubscribeInput,
    ) => Stream.Stream<DockerResourcesEvent>;
  }
>()("noli/docker/DockerService") {}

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

  const subscribeResources = (input: DockerResourcesSubscribeInput) =>
    Stream.unwrap(
      Effect.gen(function* () {
        yield* inventory.acquire;
        let sent: DockerResourcesSent | null = null;
        const message = inventory.view.pipe(
          Effect.map((view) => {
            const next = nextDockerResourcesEvent(view, input, sent);
            if (next === null) return null;
            sent = next.sent;
            return next.event;
          }),
        );

        return inventory.changes.pipe(
          Stream.groupedWithin(Number.MAX_SAFE_INTEGER, DOCKER_UPDATE_COALESCE_MS),
          Stream.mapEffect(() => message),
          Stream.filter((event): event is DockerResourcesEvent => event !== null),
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
    if (thread === null) return { items: [], more: 0 } satisfies DockerThreadDeletionPreview;
    const current = yield* settings.getSettings.pipe(Effect.orElseSucceed(() => null));
    if (current === null) return { items: [], more: 0 } satisfies DockerThreadDeletionPreview;
    return yield* proxy.previewThreadDeletion(
      threadId,
      resolveDockerCleanup(current, thread.projectId),
    );
  });
  const scheduleRemoval = Effect.fn("DockerService.scheduleRemoval")(function* (
    keys: ReadonlyArray<DockerResourceKey>,
  ) {
    yield* proxy.scheduleRemoval(keys);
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
    volumes: boolean,
  ) {
    const nowMs = yield* Clock.currentTimeMillis;
    const rows = yield* resources.projectRows(projectId);
    yield* resources.apply(
      DockerMaintenance.planDockerProjectRemoval(projectId, rows, volumes, nowMs),
    );
  }, quietly("cleanup after a project's removal"));

  return DockerService.of({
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
  Layer.provideMerge(DockerInventory.layer),
  Layer.provideMerge(DockerResources.layer),
  Layer.provideMerge(DockerEngine.layer),
);
