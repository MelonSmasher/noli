/**
 * Moves a failed turn to another account, model or harness, re-sending or (after work) continuing
 * it. Under Ask first a usage limit records an offer the user accepts. When nothing serves, it
 * waits for the harness's account that frees up before the failed one; upstream's recovery stays.
 */
import {
  accountIdOfInstance,
  anyAccountDriverOf,
  CommandId,
  fallbackModelChain,
  isDelegatedAppThread,
  isOrchestrationV2WorkActive,
  type OrchestrationV2AppThread,
  type OrchestrationV2DomainEvent,
  type OrchestrationV2Rollover,
  type OrchestrationV2Run,
  type OrchestrationV2ThreadProjection,
  type RunId,
  type ThreadId,
} from "@noli/contracts";
import {
  latestExecutedRun,
  latestRootProviderFailure,
} from "@noli/shared/orchestrationV2ThreadError";
import type * as Cause from "effect/Cause";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as AccountCooldowns from "../routing/AccountCooldowns.ts";
import * as AccountResolver from "../routing/AccountResolver.ts";
import * as DueHint from "../scheduling/DueHint.ts";
import * as Scheduler from "../scheduling/Scheduler.ts";
import { forkParked } from "../serverActivation.ts";
import * as ServerSettings from "../serverSettings.ts";
import {
  awaitedCommandWaitMs,
  FALLBACK_WORK_ITEM_TYPES,
  fallbackCommand,
  fallbackPolicyOf,
  fallbackSource,
  type FallbackSource,
  planFallback,
} from "./FallbackPlan.ts";
import * as Orchestrator from "./Orchestrator.ts";
import * as ProjectionStore from "./ProjectionStore.ts";
import * as ThreadManagement from "./ThreadManagementService.ts";
import * as RoleThreads from "../roles/RoleThreads.ts";
import * as KeyedLock from "@noli/shared/KeyedLock";
import { modelSelectionsEqual } from "@noli/shared/model";
import { modelSlugOf } from "@noli/shared/usageLimits";
import { routineSpan } from "@noli/shared/observability";

/** A dispatch the orchestrator refused is tried again this often. */
const MAX_DISPATCH_ATTEMPTS = 5;

/**
 * After a session refused as busy: 1, 2, 4 and 8 seconds. Together they outlast the moment a session
 * may ask for once its last subagent ended.
 */
const busyRetryMs = (attempts: number) => 1000 * 2 ** (attempts - 1);

const isBusyRefusal = Schema.is(
  Schema.TaggedStruct("OrchestratorDispatchError", { busy: Schema.Literal(true) }),
);

const sameRollover = (
  left: OrchestrationV2Rollover | null | undefined,
  right: OrchestrationV2Rollover | null,
) =>
  (left ?? null) === right ||
  (left != null &&
    right !== null &&
    left.runId === right.runId &&
    left.status === right.status &&
    left.step === right.step &&
    left.availableAt === right.availableAt &&
    modelSelectionsEqual(left.to, right.to));

/**
 * Ask first asks once per user turn, at its first move; later moves follow that answer. Nobody
 * watches a delegated or scheduled thread's banner, so those never wait on a question, and the
 * question needs upstream's limit banner, which only a `usage_limit` failure class shows.
 */
const asksFirst = (
  thread: Pick<OrchestrationV2AppThread, "lineage" | "delegatedFrom">,
  source: FallbackSource,
  limitBanner: boolean,
) =>
  // A rate limit's short backoff moves without asking, though it shares the limit failure class.
  source.reason === "usage_limit" &&
  limitBanner &&
  source.run.fallback === undefined &&
  !isDelegatedAppThread(thread) &&
  source.message.scheduledTaskId === undefined;

export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const threads = yield* ThreadManagement.ThreadManagementService;
    const settings = yield* ServerSettings.ServerSettingsService;
    const accountResolver = yield* AccountResolver.AccountResolver;
    const providerRegistry = yield* ProviderRegistry.ProviderRegistry;
    const roleThreads = yield* RoleThreads.RoleThreads;
    const scheduler = yield* Scheduler.Scheduler;
    // Threads whose failed run waits on background work or on another try.
    const waiting = new Map<
      ThreadId,
      {
        readonly runId: RunId;
        readonly attempts: number;
        /** Until then no event may spend another try: several arrive as the last work ends. */
        readonly retryAtMs?: number;
      }
    >();
    // Threads whose failed run waits for a command, each with one timer for the end of that wait.
    const awaitingCommand = new Map<ThreadId, RunId>();
    // Threads whose failed run could not move while a question was pending.
    const askedFirst = new Set<ThreadId>();
    const queued = new Set<ThreadId>();
    const scope = yield* Effect.scope;
    // When each waiting thread was last enqueued; a failed evaluation forgets it to retry later.
    const swept = new Map<ThreadId, number>();
    const wakeups = yield* Queue.unbounded<ThreadId>();
    const due = DueHint.make();

    const wakes = (event: OrchestrationV2DomainEvent) =>
      (event.type === "run.updated" && event.payload.status === "failed") ||
      (event.type === "thread.metadata-updated" && event.payload.rollover?.status === "accepted") ||
      (event.type === "runtime-request.updated" && askedFirst.has(event.threadId)) ||
      (waiting.has(event.threadId) &&
        (event.type === "run.updated" ||
          event.type === "provider-thread.updated" ||
          (event.type === "turn-item.updated" &&
            event.payload.type === "command_execution" &&
            !isOrchestrationV2WorkActive(event.payload.status)) ||
          event.type.startsWith("provider-session.")));

    // Each write needs its own command id: a repeated id returns the first result and does nothing.
    let ids = 0;
    const nextId = Effect.map(DateTime.now, (at) => `${DateTime.toEpochMillis(at)}:${(ids += 1)}`);
    const record = Effect.fnUntraced(function* (
      thread: Pick<OrchestrationV2AppThread, "id" | "rollover">,
      rollover: OrchestrationV2Rollover | null,
    ) {
      if (sameRollover(thread.rollover, rollover)) return;
      yield* threads.dispatch({
        type: "thread.rollover.record",
        commandId: CommandId.make(`rollover:${thread.id}:${yield* nextId}`),
        threadId: thread.id,
        rollover,
      });
    });

    /** The run itself when its queue may go on, or null while this worker may still move it. */
    const moveFailedRun = Effect.fn("FallbackWorker.moveFailedRun")(function* (
      threadId: ThreadId,
      head: Pick<OrchestrationV2ThreadProjection, "thread" | "runs" | "runtimeRequests">,
      failed: OrchestrationV2Run,
    ) {
      const preferences = yield* settings.getSettings;
      const standing = head.thread.rollover ?? null;
      if (head.runtimeRequests.some((request) => request.status === "pending")) {
        askedFirst.add(threadId);
        return failed.id;
      }
      askedFirst.delete(threadId);
      const previous = waiting.get(threadId);
      const attempts = previous?.runId === failed.id ? previous.attempts : 0;
      const retryAtMs = previous?.runId === failed.id ? previous.retryAtMs : undefined;
      // Registered before the reads below, so work that ends during them still wakes this.
      waiting.set(threadId, {
        runId: failed.id,
        attempts,
        ...(retryAtMs === undefined ? {} : { retryAtMs }),
      });
      const detail = yield* projections.getThreadRecords(
        threadId,
        ["turnItems", "messages", "checkpoints", "providerThreads"],
        {
          turnItemRunIds: [failed.id],
          turnItemTypes: ["error", ...FALLBACK_WORK_ITEM_TYPES],
          messageIds: [failed.userMessageId],
          checkpointIds: failed.checkpointId === null ? [] : [failed.checkpointId],
          providerThreadsWithPendingBackgroundTasksOnly: true,
        },
      );
      const source = fallbackSource({ ...head, ...detail }, fallbackPolicyOf(preferences));
      if (source === null) {
        waiting.delete(threadId);
        // Nothing may move this run now (Wait, a cap, a settled thread): no offer or wait stands.
        if (standing !== null) yield* record(head.thread, null);
        return failed.id;
      }
      if (retryAtMs !== undefined && retryAtMs > DateTime.toEpochMillis(yield* DateTime.now))
        return null;
      const failure = latestRootProviderFailure(source.run, detail.turnItems);
      // An API key out of credit moves as a usage limit does, but shows no limit banner.
      const limitBanner = failure?.class === "usage_limit";
      const accepted = standing?.runId === source.run.id && standing.status === "accepted";
      const providers = yield* providerRegistry.getProviders;
      const plan = yield* planFallback({
        source,
        runs: head.runs,
        chain: RoleThreads.roleFallbackChain(
          yield* roleThreads.roleOf(threadId),
          fallbackModelChain(preferences),
        ),
        driverOf: (instanceId) =>
          providers.find((provider) => provider.instanceId === instanceId && provider.enabled)
            ?.driver ?? anyAccountDriverOf(instanceId),
        modelOf: (selection) =>
          modelSlugOf(
            providers.find((provider) => provider.instanceId === selection.instanceId),
            selection.model,
          ),
        failedAccountOut:
          failure != null && AccountCooldowns.classifyFailure(failure)?.scope === "account",
        route: (selection, { excludeInstanceIds }) =>
          accountResolver
            .resolve({
              selection,
              projectId: head.thread.projectId,
              excludeAccountIds: excludeInstanceIds.flatMap(
                (instanceId) => accountIdOfInstance(instanceId) ?? [],
              ),
              // A chain entry pinned to an account that cannot serve the model is skipped.
              refuseOutPin: true,
              // The router keeps the accepted account while it can serve, under any schedule.
              ...(accepted && standing !== null ? { lastInstanceId: standing.to.instanceId } : {}),
            })
            .pipe(
              Effect.map((resolution) => ({
                selection: resolution.selection,
                soonestOnly: resolution.route?.reason === "soonest_available",
                availableAt: resolution.availableAt,
              })),
              Effect.orElseSucceed(() => undefined),
            ),
      });
      const target = plan.target;
      if (target === undefined) {
        waiting.delete(threadId);
        const resetAt = failure?.resetAt;
        const resetMs = resetAt == null ? Number.POSITIVE_INFINITY : Date.parse(resetAt);
        const nowMs = DateTime.toEpochMillis(yield* DateTime.now);
        // Only another account that frees up before a usage limit's own reset is worth waiting
        // for; at that reset upstream's recovery resumes the turn, and other failures have no banner.
        const soonest =
          limitBanner &&
          plan.soonest !== undefined &&
          plan.soonest.availableAt > nowMs &&
          plan.soonest.availableAt < resetMs
            ? plan.soonest
            : undefined;
        yield* record(
          head.thread,
          soonest === undefined
            ? null
            : {
                runId: source.run.id,
                status: "waiting",
                to: soonest.selection,
                step: soonest.step,
                availableAt: DateTime.formatIso(DateTime.makeUnsafe(soonest.availableAt)),
              },
        );
        return failed.id;
      }
      // The user agreed to the account on the button; anywhere else needs asking again.
      if (accepted && standing !== null && !modelSelectionsEqual(target.selection, standing.to)) {
        waiting.delete(threadId);
        yield* record(head.thread, {
          runId: source.run.id,
          status: "offered",
          to: target.selection,
          step: target.step,
        });
        return failed.id;
      }
      if (
        !accepted &&
        preferences.onUsageLimit === "ask" &&
        asksFirst(head.thread, source, limitBanner)
      ) {
        waiting.delete(threadId);
        yield* record(head.thread, {
          runId: source.run.id,
          status: "offered",
          to: target.selection,
          step: target.step,
        });
        return failed.id;
      }
      // The move ends whatever the failed account still runs, and the next turn hears of it. Only a
      // command the agent is waiting for is worth a short wait; its end wakes this.
      const waitMs = awaitedCommandWaitMs({
        failed,
        providerThreads: detail.providerThreads,
        openItems: (yield* projections.getThreadRecords(threadId, ["turnItems"], {
          turnItemTypes: ["command_execution"],
          turnItemStatuses: ["pending", "running", "waiting"],
        })).turnItems,
        nowMs: DateTime.toEpochMillis(yield* DateTime.now),
      });
      if (waitMs > 0) {
        if (awaitingCommand.get(threadId) !== failed.id) {
          awaitingCommand.set(threadId, failed.id);
          yield* Effect.sleep(waitMs).pipe(
            Effect.andThen(
              Effect.suspend(() => {
                // The clock may still read a moment early, which then needs a timer of its own.
                awaitingCommand.delete(threadId);
                return enqueue(threadId);
              }),
            ),
            Effect.forkIn(scope),
          );
        }
        return null;
      }
      awaitingCommand.delete(threadId);
      const spent = attempts + 1;
      waiting.set(threadId, { runId: source.run.id, attempts: spent });
      const busy = yield* threads
        .dispatch(fallbackCommand(threadId, source, target, yield* nextId))
        .pipe(
          Effect.as(false),
          Effect.catchIf(
            (error) => isBusyRefusal(error) && spent < MAX_DISPATCH_ATTEMPTS,
            () => Effect.succeed(true),
          ),
          Effect.tapCause(() =>
            Effect.sync(() => {
              if (spent >= MAX_DISPATCH_ATTEMPTS) waiting.delete(threadId);
            }),
          ),
        );
      if (busy) {
        const delayMs = busyRetryMs(spent);
        waiting.set(threadId, {
          runId: source.run.id,
          attempts: spent,
          retryAtMs: DateTime.toEpochMillis(yield* DateTime.now) + delayMs,
        });
        // The timer can fire just before `retryAtMs` by the clock, so it lifts that bound itself.
        yield* Effect.sleep(delayMs).pipe(
          Effect.andThen(
            Effect.suspend(() => {
              const current = waiting.get(threadId);
              if (current?.runId === source.run.id && current.attempts === spent) {
                waiting.set(threadId, { runId: source.run.id, attempts: spent });
              }
              return enqueue(threadId);
            }),
          ),
          Effect.forkIn(scope),
        );
        return null;
      }
      waiting.delete(threadId);
      if (standing !== null) yield* record(head.thread, null);
      // The orchestrator can accept a move without making a run, such as for a stopped turn.
      return failed.id;
    });

    /** After a decision that failed: the sweep and the next approval both start afresh. */
    const recover = Effect.fnUntraced(
      function* (threadId: ThreadId, cause: Cause.Cause<unknown>) {
        swept.delete(threadId);
        yield* Effect.logWarning("orchestration-v2.fallback.failed", { threadId, cause });
        // An accepted move that failed becomes an offer again, or it would stand forever.
        const thread = yield* projections.getThread(threadId);
        if (thread.rollover?.status !== "accepted") return;
        waiting.delete(threadId);
        yield* record(thread, { ...thread.rollover, status: "offered" });
      },
      (recovery, threadId) =>
        Effect.catchCause(recovery, (cause) =>
          Effect.logWarning("orchestration-v2.fallback.recovery-failed", { threadId, cause }),
        ),
    );

    /** The failed run whose queue may go on, or null when there is none or it may still move. */
    const evaluate = Effect.fn("FallbackWorker.evaluate")(function* (threadId: ThreadId) {
      const head = yield* projections.getThreadRecords(threadId, ["runs", "runtimeRequests"]);
      const failed = latestExecutedRun(head.runs);
      if (failed?.status !== "failed") {
        waiting.delete(threadId);
        awaitingCommand.delete(threadId);
        askedFirst.delete(threadId);
        // The turn moved or the user went on; a decision about an older run no longer applies.
        if (head.thread.rollover != null) yield* record(head.thread, null);
        return null;
      }
      return yield* moveFailedRun(threadId, head, failed).pipe(
        Effect.catchCause((cause) => recover(threadId, cause).pipe(Effect.as(failed.id))),
      );
    });

    const decide = (threadId: ThreadId) =>
      evaluate(threadId).pipe(
        Effect.catchCause((cause) => recover(threadId, cause).pipe(Effect.as(undefined))),
        Effect.flatMap((runId) =>
          runId === null ? Effect.void : orchestrator.startQueueAfterFailedRun(threadId, runId),
        ),
        Effect.catchCause((cause) =>
          Effect.logWarning("orchestration-v2.fallback.queue-failed", { threadId, cause }),
        ),
      );

    const enqueue = (threadId: ThreadId) => {
      if (queued.has(threadId)) return Effect.void;
      queued.add(threadId);
      return Queue.offer(wakeups, threadId);
    };

    yield* forkParked(
      Stream.runForEach(orchestrator.streamDomainEvents, (event) => {
        const rolloverChanged =
          event.type === "thread.metadata-updated" && event.payload.rollover != null;
        return Effect.andThen(
          rolloverChanged ? due.invalidate : Effect.void,
          wakes(event) ? enqueue(event.threadId) : Effect.void,
        );
      }),
    );
    // One thread's move can wait on that thread's lock; it must not hold up another thread's queue.
    const evaluations = yield* KeyedLock.makeRunner<ThreadId>();
    yield* orchestrator.decideQueueAfterFailedRun(enqueue);
    // Dispatch publishes events, so the stream only enqueues and this fiber hands out the work.
    yield* forkParked(
      Effect.forever(
        Queue.take(wakeups).pipe(
          Effect.flatMap((threadId) =>
            evaluations.run(
              threadId,
              // Only now, so that events during an evaluation cause one more, not one each.
              Effect.suspend(() => {
                queued.delete(threadId);
                return decide(threadId);
              }),
            ),
          ),
        ),
      ),
    );

    // A thread waiting for another account to free up is evaluated again at that time, once per
    // recorded time: a wait it cannot clear is not retried every tick.
    const sweep = Effect.fn("FallbackWorker.sweepWaits", { attributes: routineSpan })(function* () {
      const nowMs = DateTime.toEpochMillis(yield* DateTime.now);
      if (yield* due.isIdle(nowMs)) return;
      const readVersion = yield* due.version;
      const waits = yield* projections.getRolloverWaits();
      const current = new Set(waits.map((wait) => wait.threadId));
      for (const threadId of swept.keys()) if (!current.has(threadId)) swept.delete(threadId);
      let next = Number.POSITIVE_INFINITY;
      for (const wait of waits) {
        if (wait.availableAtMs > nowMs) next = Math.min(next, wait.availableAtMs);
        else if (swept.get(wait.threadId) !== wait.availableAtMs) {
          swept.set(wait.threadId, wait.availableAtMs);
          yield* enqueue(wait.threadId);
        }
      }
      yield* due.record(readVersion, next, nowMs);
    });
    yield* scheduler.register("fallback-rollover-waits", sweep());
  }),
);
