import {
  DOCKER_LIST_PAGE_MAX,
  DOCKER_UPDATE_COALESCE_MS,
  DockerEngineUnavailable,
  type DockerAnswerApprovalInput,
  type DockerApprovalUnavailable,
  type DockerListInput,
  type DockerListResult,
  type DockerRequestError,
  type DockerResourcesEvent,
  type DockerResourcesSubscribeInput,
  type DockerSummary,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";

import * as ServerSettings from "../serverSettings.ts";
import * as DockerApprovals from "./DockerApprovals.ts";
import * as DockerEngine from "./DockerEngine.ts";
import * as DockerInventory from "./DockerInventory.ts";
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
    /** A bounded snapshot, then coalesced updates; the engine is watched while it is open. */
    readonly subscribeResources: (
      input: DockerResourcesSubscribeInput,
    ) => Stream.Stream<DockerResourcesEvent>;
  }
>()("noli/docker/DockerService") {}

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

  return DockerService.of({ summary, list, refreshDiskUse, subscribeResources, answerApproval });
});

/** The service with the inventory and engine it reads, the proxy, and each thread's environment. */
export const layer = Layer.merge(
  Layer.effect(DockerService, make),
  DockerProxy.layerAgentThreadEnvironment,
).pipe(
  Layer.provideMerge(DockerProxy.layer),
  Layer.provideMerge(DockerApprovals.layer),
  Layer.provideMerge(DockerInventory.layer),
  Layer.provideMerge(DockerResources.layer),
  Layer.provideMerge(DockerEngine.layer),
);
