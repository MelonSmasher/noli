/**
 * Moves a failed turn to the next account, model or harness the routing policy allows, as a new
 * run that re-sends the prompt (`fallback` on the run). Event-driven: a failed run wakes it, and
 * a thread whose failed run still has background work waits for that work's events, then moves.
 */
import {
  accountIdOfInstance,
  anyAccountDriverOf,
  fallbackModelChain,
  type OrchestrationV2DomainEvent,
  type RunId,
  type ThreadId,
} from "@noli/contracts";
import { latestExecutedRun } from "@noli/shared/orchestrationV2ThreadError";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as AccountResolver from "../routing/AccountResolver.ts";
import { forkParked } from "../serverActivation.ts";
import * as ServerSettings from "../serverSettings.ts";
import { fallbackCommand, fallbackSource, planFallback } from "./FallbackPlan.ts";
import * as Orchestrator from "./Orchestrator.ts";
import * as ProjectionStore from "./ProjectionStore.ts";
import * as ThreadManagement from "./ThreadManagementService.ts";
import * as RoleThreads from "../roles/RoleThreads.ts";

/** A dispatch the orchestrator refused is tried again on the thread's next events, this often. */
const MAX_DISPATCH_ATTEMPTS = 5;

export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const threads = yield* ThreadManagement.ThreadManagementService;
    const settings = yield* ServerSettings.ServerSettingsService;
    const accountResolver = yield* AccountResolver.AccountResolver;
    const providerRegistry = yield* ProviderRegistry.ProviderRegistry;
    const roleThreads = yield* RoleThreads.RoleThreads;
    // Threads whose failed run waits on background work or on another try.
    const waiting = new Map<ThreadId, { readonly runId: RunId; readonly attempts: number }>();
    const queued = new Set<ThreadId>();
    const wakeups = yield* Queue.unbounded<ThreadId>();

    const wakes = (event: OrchestrationV2DomainEvent) =>
      (event.type === "run.updated" && event.payload.status === "failed") ||
      (waiting.has(event.threadId) &&
        (event.type === "run.updated" ||
          event.type === "provider-thread.updated" ||
          event.type.startsWith("provider-session.")));

    const evaluate = Effect.fn("FallbackWorker.evaluate")(function* (threadId: ThreadId) {
      const preferences = yield* settings.getSettings;
      const head = yield* projections.getThreadRecords(threadId, ["runs", "runtimeRequests"]);
      const failed = latestExecutedRun(head.runs);
      if (failed?.status !== "failed") {
        waiting.delete(threadId);
        return;
      }
      const detail = yield* projections.getThreadRecords(
        threadId,
        ["turnItems", "messages", "checkpoints", "providerThreads"],
        {
          turnItemRunIds: [failed.id],
          messageIds: [failed.userMessageId],
          checkpointIds: failed.checkpointId === null ? [] : [failed.checkpointId],
          providerThreadsWithPendingBackgroundTasksOnly: true,
        },
      );
      const source = fallbackSource({ ...head, ...detail }, preferences.accountRouting.switchWhen);
      if (source === null) {
        waiting.delete(threadId);
        return;
      }
      const previous = waiting.get(threadId);
      const attempts = previous?.runId === source.run.id ? previous.attempts : 0;
      // Moving would end the failed run's background agents or commands; their end wakes this.
      if (detail.providerThreads.length > 0) {
        waiting.set(threadId, { runId: source.run.id, attempts });
        return;
      }
      const providers = yield* providerRegistry.getProviders;
      const failedAccountId = accountIdOfInstance(source.run.providerInstanceId);
      const target = yield* planFallback({
        source,
        runs: head.runs,
        chain: RoleThreads.roleFallbackChain(
          yield* roleThreads.roleOf(threadId),
          fallbackModelChain(preferences),
        ),
        driverOf: (instanceId) =>
          providers.find((provider) => provider.instanceId === instanceId && provider.enabled)
            ?.driver ?? anyAccountDriverOf(instanceId),
        route: (selection, { excludeFailedAccount }) =>
          accountResolver
            .resolve({
              selection,
              projectId: head.thread.projectId,
              ...(excludeFailedAccount && failedAccountId !== undefined
                ? { excludeAccountIds: [failedAccountId] }
                : {}),
            })
            .pipe(
              Effect.map((resolution) => ({
                selection: resolution.selection,
                soonestOnly: resolution.route?.reason === "soonest_available",
              })),
              Effect.orElseSucceed(() => undefined),
            ),
      });
      if (target === undefined || attempts >= MAX_DISPATCH_ATTEMPTS) {
        waiting.delete(threadId);
        return;
      }
      waiting.set(threadId, { runId: source.run.id, attempts: attempts + 1 });
      yield* threads.dispatch(fallbackCommand(threadId, source, target, attempts));
      waiting.delete(threadId);
    });

    yield* forkParked(
      Stream.runForEach(orchestrator.streamDomainEvents, (event) => {
        if (!wakes(event) || queued.has(event.threadId)) return Effect.void;
        queued.add(event.threadId);
        return Queue.offer(wakeups, event.threadId);
      }),
    );
    // Dispatch publishes events, so the stream only enqueues and this fiber does the work.
    yield* forkParked(
      Effect.forever(
        Queue.take(wakeups).pipe(
          Effect.tap((threadId) => Effect.sync(() => queued.delete(threadId))),
          Effect.flatMap((threadId) =>
            evaluate(threadId).pipe(
              Effect.catchCause((cause) =>
                Effect.logWarning("orchestration-v2.fallback.failed", { threadId, cause }),
              ),
            ),
          ),
        ),
      ),
    );
  }),
);
