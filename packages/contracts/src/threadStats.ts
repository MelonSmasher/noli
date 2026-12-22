import * as Schema from "effect/Schema";

import { NonNegativeInt, PositiveInt, ThreadId } from "./baseSchemas.ts";
import { FleetUsageCost } from "./fleetUsage.ts";

/**
 * A thread's own statistics for its status bar: the observed output rate of its latest model
 * response, and the cost of its provider turns. The owning environment computes both.
 */

/** Below these a response is too short to measure; no rate is shown for it. */
export const THREAD_THROUGHPUT_MIN_OUTPUT_TOKENS = 20;
export const THREAD_THROUGHPUT_MIN_DURATION_MS = 1_000;

/**
 * Output tokens the provider reported for one model response, reasoning included where it
 * reports and streams it, over the time that response was observed generating. Client tool runs
 * and waits on the user are left out; a response with a server-side tool inside is not measured.
 */
export const ThreadThroughput = Schema.Struct({
  outputTokens: PositiveInt,
  durationMs: PositiveInt,
  /** The model that produced the response. */
  model: Schema.String.check(Schema.isMaxLength(256)),
  observedAt: Schema.String,
});
export type ThreadThroughput = typeof ThreadThroughput.Type;

export const threadThroughputRate = (sample: ThreadThroughput): number =>
  sample.outputTokens / (sample.durationMs / 1_000);

/** Whether a response is long enough to publish as a sample. */
export const isMeasurableThroughput = (outputTokens: number, durationMs: number): boolean =>
  Number.isFinite(outputTokens) &&
  Number.isFinite(durationMs) &&
  outputTokens >= THREAD_THROUGHPUT_MIN_OUTPUT_TOKENS &&
  durationMs >= THREAD_THROUGHPUT_MIN_DURATION_MS;

export const ThreadCost = Schema.Struct({
  /** Settled turns, by cost kind. Costs are pinned when a turn settles and never change. */
  settled: Schema.Array(FleetUsageCost),
  /**
   * Ended turns waiting to settle, priced from the usage reported so far. Reported usage can still
   * change before a turn settles, so this can move, down as well as up. Running turns report no
   * usage until they end, so they are not here.
   */
  provisional: Schema.Array(FleetUsageCost),
  /**
   * Set when the thread is older than this machine's per-thread history: turns before this time
   * were summed without their thread and are not in `settled`.
   */
  historyFromMs: Schema.NullOr(NonNegativeInt),
  /** Turns whose usage could not be accounted at all; the true cost is higher. */
  unaccountedTurns: NonNegativeInt,
  /** Settled turns whose provider reported different usage afterwards; their cost stays as settled. */
  lateUsageTurns: NonNegativeInt,
});
export type ThreadCost = typeof ThreadCost.Type;

export const ThreadStats = Schema.Struct({
  threadId: ThreadId,
  /** Rises with every change this server publishes; a resubscription starts from a snapshot. */
  revision: NonNegativeInt,
  /** Null until a response of the thread's current model has been measured. */
  throughput: Schema.NullOr(ThreadThroughput),
  cost: ThreadCost,
});
export type ThreadStats = typeof ThreadStats.Type;

export const ThreadStatsSubscribeInput = Schema.Struct({ threadId: ThreadId });
export type ThreadStatsSubscribeInput = typeof ThreadStatsSubscribeInput.Type;

export class ThreadStatsError extends Schema.TaggedError<ThreadStatsError>()("ThreadStatsError", {
  reason: Schema.Literals(["storage"]),
}) {
  override get message(): string {
    return "The thread's statistics could not be read.";
  }
}
