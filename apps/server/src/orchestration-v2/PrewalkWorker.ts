/**
 * Sends a prewalk's implementation turn once its plan run settles, or records why it never will.
 * Event-driven: a settled plan run wakes it; a plan run whose session still runs background work
 * waits for that work's events, since a handoff to another model would end it.
 */
import {
  CommandId,
  type OrchestrationV2DomainEvent,
  type RunId,
  type ThreadId,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

import { forkParked } from "../serverActivation.ts";
import * as ServerSettings from "../serverSettings.ts";
import { fallbackPolicyOf, fallbackSource } from "./FallbackPlan.ts";
import * as Orchestrator from "./Orchestrator.ts";
import {
  autoPrewalkRestartCommands,
  decidePrewalk,
  prewalkImplementationCommand,
} from "./PrewalkPlan.ts";
import * as ProjectionStore from "./ProjectionStore.ts";
import * as ThreadManagement from "./ThreadManagementService.ts";

/** A dispatch the orchestrator refused is tried again on the thread's next events, this often. */
const MAX_DISPATCH_ATTEMPTS = 5;

const SETTLED: Partial<Record<string, true>> = {
  completed: true,
  failed: true,
  cancelled: true,
  interrupted: true,
};

export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const threads = yield* ThreadManagement.ThreadManagementService;
    const settings = yield* ServerSettings.ServerSettingsService;
    // Plan runs whose handoff waits on background work or on another try.
    const waiting = new Map<ThreadId, { readonly runId: RunId; readonly attempts: number }>();
    const queued = new Map<ThreadId, RunId>();
    const wakeups = yield* Queue.unbounded<ThreadId>();

    const wakeRun = (event: OrchestrationV2DomainEvent): RunId | undefined => {
      if (
        event.type === "run.updated" &&
        event.payload.prewalk?.phase === "plan" &&
        SETTLED[event.payload.status] === true
      ) {
        return event.payload.id;
      }
      const pending = waiting.get(event.threadId);
      return pending !== undefined &&
        (event.type === "run.updated" ||
          event.type === "provider-thread.updated" ||
          event.type.startsWith("provider-session."))
        ? pending.runId
        : undefined;
    };

    const evaluate = Effect.fn("PrewalkWorker.evaluate")(function* (
      threadId: ThreadId,
      runId: RunId,
    ) {
      const head = yield* projections.getThreadRecords(threadId, ["runs", "runtimeRequests"]);
      const run = head.runs.find((candidate) => candidate.id === runId);
      if (run === undefined) {
        waiting.delete(threadId);
        return;
      }
      const detail = yield* projections.getThreadRecords(
        threadId,
        ["turnItems", "messages", "checkpoints", "providerThreads"],
        {
          turnItemRunIds: [run.id],
          messageIds: [run.userMessageId],
          checkpointIds: run.checkpointId === null ? [] : [run.checkpointId],
          providerThreadsWithPendingBackgroundTasksOnly: true,
        },
      );
      const planItem = detail.turnItems.findLast((item) => item.type === "proposed_plan");
      const artifact =
        planItem?.type === "proposed_plan"
          ? yield* projections.getPlan(threadId, planItem.planId)
          : undefined;
      const preferences = yield* settings.getSettings;
      const decision = decidePrewalk({
        run,
        runs: head.runs,
        plan: artifact?.kind === "proposed_plan" ? artifact : null,
        fallbackMayMove:
          fallbackSource({ ...head, ...detail }, fallbackPolicyOf(preferences)) !== null,
      });
      if (decision.type === "none") {
        waiting.delete(threadId);
        return;
      }
      if (decision.type === "end") {
        waiting.delete(threadId);
        yield* threads.dispatch({
          type: "run.prewalk.end",
          commandId: CommandId.make(`prewalk-end:${run.id}`),
          threadId,
          runId: run.id,
          reason: decision.reason,
        });
        return;
      }
      const previous = waiting.get(threadId);
      const attempts = previous?.runId === run.id ? previous.attempts : 0;
      if (detail.providerThreads.length > 0) {
        waiting.set(threadId, { runId: run.id, attempts });
        return;
      }
      if (attempts >= MAX_DISPATCH_ATTEMPTS || run.prewalk === undefined) {
        waiting.delete(threadId);
        return;
      }
      waiting.set(threadId, { runId: run.id, attempts: attempts + 1 });
      yield* threads.dispatch(
        prewalkImplementationCommand({ ...run, prewalk: run.prewalk }, decision.plan, attempts),
      );
      waiting.delete(threadId);
    });

    // Automatic prewalk that plans on another model: restart the routed turn as Plan first, once.
    const restarted = new Set<RunId>();
    const restarts = yield* Queue.unbounded<{
      readonly threadId: ThreadId;
      readonly runId: RunId;
    }>();
    const restart = Effect.fn("PrewalkWorker.restart")(function* (
      threadId: ThreadId,
      runId: RunId,
    ) {
      const head = yield* projections.getThreadRecords(threadId, ["runs"]);
      const run = head.runs.find((candidate) => candidate.id === runId);
      if (run === undefined) return;
      const detail = yield* projections.getThreadRecords(
        threadId,
        ["turnItems", "messages", "checkpoints"],
        {
          turnItemRunIds: [run.id],
          messageIds: [run.userMessageId],
          checkpointIds: run.checkpointId === null ? [] : [run.checkpointId],
        },
      );
      const commands = autoPrewalkRestartCommands({
        run,
        projection: { runs: head.runs, ...detail },
        message: detail.messages.find((message) => message.id === run.userMessageId),
      });
      if (commands === undefined) return;
      // The plan turn queues first, so a refused one leaves the turn running untouched.
      for (const command of commands) yield* threads.dispatch(command);
    });

    yield* forkParked(
      Stream.runForEach(orchestrator.streamDomainEvents, (event) => {
        if (event.type === "run.updated" && event.payload.prewalkSuggested?.restart === true) {
          const runId = event.payload.id;
          if (SETTLED[event.payload.status] === true) restarted.delete(runId);
          else if (!restarted.has(runId)) {
            restarted.add(runId);
            return Queue.offer(restarts, { threadId: event.threadId, runId });
          }
        }
        const runId = wakeRun(event);
        if (runId === undefined || queued.has(event.threadId)) return Effect.void;
        queued.set(event.threadId, runId);
        return Queue.offer(wakeups, event.threadId);
      }),
    );
    yield* forkParked(
      Effect.forever(
        Queue.take(restarts).pipe(
          Effect.flatMap(({ threadId, runId }) =>
            restart(threadId, runId).pipe(
              Effect.catchCause((cause) =>
                Effect.logWarning("orchestration-v2.prewalk.restart-failed", { threadId, cause }),
              ),
            ),
          ),
        ),
      ),
    );
    // Dispatch publishes events, so the stream only enqueues and this fiber does the work.
    yield* forkParked(
      Effect.forever(
        Queue.take(wakeups).pipe(
          Effect.flatMap((threadId) => {
            const runId = queued.get(threadId);
            queued.delete(threadId);
            return runId === undefined
              ? Effect.void
              : evaluate(threadId, runId).pipe(
                  Effect.catchCause((cause) =>
                    Effect.logWarning("orchestration-v2.prewalk.failed", { threadId, cause }),
                  ),
                );
          }),
        ),
      ),
    );
  }),
);
