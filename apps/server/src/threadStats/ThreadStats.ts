/**
 * A thread's own statistics for its status bar, from the machine that runs it: the settled cost
 * of its provider turns from the fleet database's per-thread totals, the provisional cost of its
 * turns still waiting to settle, and the output rate of its latest measured response. Clients get
 * a snapshot when they subscribe, then a new one after each change, coalesced.
 */
import {
  type FleetUsageCost,
  type FleetUsageCostKind,
  type ThreadCost,
  type ThreadId,
  type ThreadStats as ThreadStatsValue,
  ThreadStatsError,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Schedule from "effect/Schedule";
import * as Stream from "effect/Stream";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as Prices from "../routing/prices.ts";
import { forkParked } from "../serverActivation.ts";
import { priceTurnUsage, turnUsageOf } from "../usageLedger/turnCost.ts";
import { costKindOf } from "../usageLedger/UsageLedger.ts";
import * as UsageSettlement from "../usageLedger/UsageSettlement.ts";
import * as ThreadThroughput from "./ThreadThroughput.ts";

/** Threads whose waiting turns keep their provisional prices between reads. */
const MAX_PRICED_THREADS = 512;

const REFRESH_RETRY_CAP = Duration.minutes(1);
const REFRESH_RETRY = Schedule.exponential(Duration.seconds(1)).pipe(
  Schedule.modifyDelay(({ duration }) => Effect.succeed(Duration.min(duration, REFRESH_RETRY_CAP))),
);
const REFRESH_RETRIES = 10;

interface Subscriber {
  readonly wake: Queue.Queue<true>;
  costChanged: boolean;
  /** Failed read cycles in a row, for rate-limited logging. */
  failures: number;
}

/** Changes closer together than this publish once. */
export const THREAD_STATS_COALESCE_MS = 250;

export class ThreadStats extends Context.Service<
  ThreadStats,
  {
    readonly subscribe: (threadId: ThreadId) => Stream.Stream<ThreadStatsValue, ThreadStatsError>;
  }
>()("noli/threadStats/ThreadStats") {}

interface CostSum {
  turns: number;
  costMicros: number | null;
  partialTurns: number;
  unpricedTurns: number;
}

const COST_ORDER: ReadonlyArray<FleetUsageCostKind | null> = [
  "api_estimate",
  "subscription_equiv",
  null,
];

/** The Usage page's rule: unpriced turns make a known sum partial. */
export const costsOf = (sums: ReadonlyMap<FleetUsageCostKind | null, CostSum>): FleetUsageCost[] =>
  COST_ORDER.flatMap((kind) => {
    const sum = sums.get(kind);
    if (sum === undefined || sum.turns === 0) return [];
    return [
      {
        kind,
        turns: sum.turns,
        costMicros: sum.costMicros,
        partial: sum.partialTurns > 0 || (sum.costMicros !== null && sum.unpricedTurns > 0),
      },
    ];
  });

const kindOfColumn = (kind: string): FleetUsageCostKind | null =>
  kind === "api_estimate" || kind === "subscription_equiv" ? kind : null;

export const make = Effect.gen(function* () {
  const { sql: fleetSql } = yield* FleetDatabase.FleetDatabase;
  const prices = yield* Prices.Prices;
  const settlement = yield* UsageSettlement.UsageSettlement;
  const throughput = yield* ThreadThroughput.ThreadThroughput;
  const projections = yield* ProjectionStore.ProjectionStoreV2;
  const orchestrator = yield* Orchestrator.OrchestratorV2;
  const revision = yield* Ref.make(0);
  // Each subscriber has a one-slot wake and a sticky "cost changed" flag, registered under its
  // thread: a slow subscriber holds one pending wake, never a backlog of every thread's changes.
  const subscribers = new Map<ThreadId, Set<Subscriber>>();
  const notify = (change: { readonly threadId: ThreadId; readonly cost: boolean }) =>
    Effect.suspend(() => {
      const waiting = subscribers.get(change.threadId);
      if (waiting === undefined) return Effect.void;
      return Effect.forEach(
        waiting,
        (subscriber) => {
          if (change.cost) subscriber.costChanged = true;
          return Queue.offer(subscriber.wake, true);
        },
        { discard: true },
      );
    });

  // Each waiting turn is priced once and shared by every subscriber until it settles or its
  // usage changes, so a backed-up queue is not repriced on every refresh. Kept per thread and
  // replaced on each read, so settled turns leave it.
  const pricedPending = new Map<
    ThreadId,
    ReadonlyMap<
      number,
      {
        readonly payloadJson: string;
        readonly sum: CostSum;
        readonly kind: FleetUsageCostKind | null;
      }
    >
  >();
  const priceProvisional = Effect.fn("ThreadStats.priceProvisional")(function* (
    threadId: ThreadId,
    pending: ReadonlyArray<UsageSettlement.PendingTurn>,
  ) {
    const sums = new Map<FleetUsageCostKind | null, CostSum>();
    const previous = pricedPending.get(threadId);
    const current = new Map<
      number,
      {
        readonly payloadJson: string;
        readonly sum: CostSum;
        readonly kind: FleetUsageCostKind | null;
      }
    >();
    for (const { seq, payloadJson, turn: queued } of pending) {
      let priced = previous?.get(seq);
      let cacheable = true;
      if (priced?.payloadJson !== payloadJson) {
        const usage = turnUsageOf(queued.turn, queued.requestedModel);
        const atMs =
          queued.turn.completedAt === null
            ? queued.observedAtMs
            : DateTime.toEpochMillis(queued.turn.completedAt);
        // A pure read: an estimate must not wait on the fleet writer recording a feed snapshot.
        const cost = yield* priceTurnUsage({ priceAt: prices.recordedPriceAt }, usage, atMs);
        // No card yet (its feed not recorded): looked up again next read rather than kept unpriced.
        cacheable = cost.cardId !== null;
        priced = {
          payloadJson,
          kind: costKindOf(queued.accountKind),
          sum: {
            turns: 1,
            costMicros: cost.micros,
            partialTurns: cost.partial ? 1 : 0,
            unpricedTurns: cost.micros === null ? 1 : 0,
          },
        };
      }
      if (cacheable) current.set(seq, priced);
      const sum = sums.get(priced.kind) ?? {
        turns: 0,
        costMicros: null,
        partialTurns: 0,
        unpricedTurns: 0,
      };
      sum.turns += priced.sum.turns;
      sum.costMicros =
        priced.sum.costMicros === null
          ? sum.costMicros
          : (sum.costMicros ?? 0) + priced.sum.costMicros;
      sum.partialTurns += priced.sum.partialTurns;
      sum.unpricedTurns += priced.sum.unpricedTurns;
      sums.set(priced.kind, sum);
    }
    pricedPending.delete(threadId);
    // A read that finished after its last subscriber left keeps nothing.
    if (current.size > 0 && subscribers.has(threadId)) {
      pricedPending.set(threadId, current);
      for (const oldest of pricedPending.keys()) {
        if (pricedPending.size <= MAX_PRICED_THREADS) break;
        pricedPending.delete(oldest);
      }
    }
    return costsOf(sums);
  });

  const costOf = Effect.fn("ThreadStats.costOf")(function* (threadId: ThreadId) {
    // The queue first, then the ledger with its watermark in one read: a turn delivered between
    // the two reads is in both, and the watermark drops it from the queue's side.
    const pending = yield* settlement.pending(threadId);
    const pendingIds = pending.turns.map(({ turn }) => turn.turn.id);
    const [totals, marks, meta, held] = yield* NodeSqliteClient.readOnly(
      fleetSql.withTransaction(
        Effect.all([
          fleetSql<{
            readonly kind: string;
            readonly turns: number;
            readonly cost_micros: number | null;
            readonly partial_turns: number;
            readonly unpriced_turns: number;
          }>`
            SELECT kind, turns, cost_micros, partial_turns, unpriced_turns
            FROM thread_usage_totals WHERE thread_id = ${threadId}
          `,
          fleetSql<{
            readonly last_seq: number;
            readonly unaccounted_turns: number;
            readonly late_usage_turns: number;
          }>`
            SELECT last_seq, unaccounted_turns, late_usage_turns FROM thread_usage_watermarks
            WHERE thread_id = ${threadId}
          `,
          fleetSql<{ readonly value: number }>`
            SELECT value FROM usage_ledger_meta WHERE key = 'thread_history_from_ms'
          `,
          // A turn that reopened after settling waits again, but its cost is already settled.
          pendingIds.length === 0
            ? Effect.succeed([])
            : fleetSql<{ readonly turn_id: string }>`
                SELECT turn_id FROM usage_ledger_turns WHERE ${fleetSql.in("turn_id", pendingIds)}
              `,
        ]),
      ),
    );
    const lastSeq = marks[0]?.last_seq ?? 0;
    const settledIds = new Set(held.map((row) => row.turn_id));
    const sums = new Map<FleetUsageCostKind | null, CostSum>();
    for (const row of totals) {
      sums.set(kindOfColumn(row.kind), {
        turns: row.turns,
        costMicros: row.cost_micros,
        partialTurns: row.partial_turns,
        unpricedTurns: row.unpriced_turns,
      });
    }
    const thread = yield* projections.findThread(threadId);
    const createdAtMs = thread === null ? null : DateTime.toEpochMillis(thread.createdAt);
    const historyFromMs = meta[0]?.value ?? null;
    return {
      settled: costsOf(sums),
      provisional: yield* priceProvisional(
        threadId,
        pending.turns.filter((turn) => turn.seq > lastSeq && !settledIds.has(turn.turn.turn.id)),
      ),
      // Only a thread that ran before per-thread history began is missing turns.
      historyFromMs:
        historyFromMs !== null && createdAtMs !== null && createdAtMs < historyFromMs
          ? historyFromMs
          : null,
      // Gaps waiting to settle count already, so giving up on a turn never hides it.
      unaccountedTurns:
        (marks[0]?.unaccounted_turns ?? 0) +
        pending.gaps.filter((gap) => gap.seq > lastSeq).reduce((sum, gap) => sum + gap.turns, 0),
      lateUsageTurns: marks[0]?.late_usage_turns ?? 0,
    } satisfies ThreadCost;
  });

  /** The thread's numbers; `cost` reuses a cost read when only the rate changed. */
  const read = Effect.fn("ThreadStats.read")(function* (threadId: ThreadId, cost?: ThreadCost) {
    return {
      threadId,
      throughput: yield* throughput.latest(threadId),
      cost: cost ?? (yield* costOf(threadId)),
      revision: yield* Ref.updateAndGet(revision, (value) => value + 1),
    } satisfies ThreadStatsValue;
  });
  let listenerFailures = 0;

  // One listener for every subscriber: what changed, by thread.
  yield* forkParked(
    Stream.runForEach(
      Stream.mergeAll(
        [
          throughput.changes.pipe(Stream.map((threadId) => ({ threadId, cost: false }))),
          settlement.settled.pipe(Stream.map((threadId) => ({ threadId, cost: true }))),
          orchestrator.streamDomainEvents.pipe(
            // Resubscribes after a failure, so resets and cost refreshes never stop for good.
            // The first failure and then each doubling log, so a stuck stream stays quiet.
            Stream.tapCause((cause) =>
              Effect.suspend(() => {
                listenerFailures += 1;
                return (listenerFailures & (listenerFailures - 1)) === 0
                  ? Effect.logWarning("thread-stats.events-failed", {
                      cause,
                      failures: listenerFailures,
                    })
                  : Effect.void;
              }),
            ),
            Stream.retry(REFRESH_RETRY),
            Stream.tap(() =>
              Effect.sync(() => {
                listenerFailures = 0;
              }),
            ),
            Stream.mapEffect((event) => {
              // A new model's or provider's rate is not known yet; dropping it publishes the change.
              // An options-only change (effort) keeps it.
              if (
                event.type === "thread.created" ||
                event.type === "thread.model-selection-updated" ||
                event.type === "thread.provider-switched"
              ) {
                return throughput
                  .selectionChanged(event.threadId, {
                    model: event.payload.modelSelection.model,
                    providerSwitched: event.type === "thread.provider-switched",
                  })
                  .pipe(Effect.as(null));
              }
              // The router and fallback can run a thread on another instance than its picker
              // shows, so the run's own instance (a routed account's, which its session runs on)
              // and model decide.
              // Only a run that is starting or running decides; queued and finished runs do not.
              if (
                (event.type === "run.created" || event.type === "run.updated") &&
                (event.payload.status === "starting" || event.payload.status === "running")
              ) {
                return throughput
                  .runSelected(event.threadId, {
                    runId: event.payload.id,
                    attemptId: event.payload.activeAttemptId,
                    instance: event.payload.providerInstanceId,
                    model: event.payload.modelSelection.model,
                  })
                  .pipe(Effect.as(null));
              }
              return Effect.succeed(
                event.type === "provider-turn.updated" &&
                  event.payload.status !== "pending" &&
                  event.payload.status !== "running"
                  ? { threadId: event.threadId, cost: true }
                  : null,
              );
            }),
            Stream.filter((change) => change !== null),
          ),
        ],
        { concurrency: "unbounded" },
      ),
      notify,
    ),
  );

  // Registers before the first read, so a change during that read still wakes it.
  const subscribe = (threadId: ThreadId) =>
    Stream.unwrap(
      Effect.gen(function* () {
        const subscriber: Subscriber = {
          wake: yield* Queue.sliding<true>(1),
          costChanged: true,
          failures: 0,
        };
        yield* Effect.acquireRelease(
          Effect.sync(() => {
            const waiting = subscribers.get(threadId) ?? new Set();
            waiting.add(subscriber);
            subscribers.set(threadId, waiting);
          }),
          () =>
            Effect.sync(() => {
              const waiting = subscribers.get(threadId);
              waiting?.delete(subscriber);
              if (waiting?.size === 0) {
                subscribers.delete(threadId);
                // Nobody watches its cost now; its waiting turns are priced again if someone does.
                pricedPending.delete(threadId);
              }
            }),
        );
        const lastCost = yield* Ref.make<ThreadCost | undefined>(undefined);
        // The subscription's own scope: a wake scheduled in it stops when the subscriber leaves.
        const scope = yield* Effect.scope;
        return Stream.concat(
          Stream.make(undefined),
          // At most one read per window, even while changes keep coming (a backlog draining):
          // a debounce would hold the bar until they stopped.
          Stream.fromQueue(subscriber.wake).pipe(
            Stream.throttle({
              cost: () => 1,
              units: 1,
              duration: Duration.millis(THREAD_STATS_COALESCE_MS),
              strategy: "shape",
            }),
          ),
        ).pipe(
          Stream.mapEffect(() =>
            Effect.gen(function* () {
              const reuse = !subscriber.costChanged;
              subscriber.costChanged = false;
              const previous = yield* Ref.get(lastCost);
              // A failed read, the first included, is retried with backoff while the subscriber
              // stays, since its last change may be the only one for a while. If storage is down
              // longer, it wakes itself again later instead of ending or going quiet.
              const stats = yield* read(threadId, reuse ? previous : undefined).pipe(
                Effect.retry({ schedule: REFRESH_RETRY, times: REFRESH_RETRIES }),
                Effect.tap(() =>
                  Effect.sync(() => {
                    subscriber.failures = 0;
                  }),
                ),
                Effect.catch((cause) =>
                  Effect.suspend(() => {
                    subscriber.costChanged = true;
                    subscriber.failures += 1;
                    // The first failed cycle and then each doubling log, so a long outage stays
                    // quiet however many subscribers wait.
                    return (subscriber.failures & (subscriber.failures - 1)) === 0
                      ? Effect.logWarning("thread-stats.read-failed", {
                          cause,
                          failures: subscriber.failures,
                        })
                      : Effect.void;
                  }).pipe(
                    Effect.andThen(
                      Effect.forkIn(
                        Effect.sleep(REFRESH_RETRY_CAP).pipe(
                          Effect.andThen(Queue.offer(subscriber.wake, true)),
                        ),
                        scope,
                      ),
                    ),
                    Effect.as(undefined),
                  ),
                ),
              );
              if (stats !== undefined) yield* Ref.set(lastCost, stats.cost);
              return stats;
            }),
          ),
          Stream.filter((stats) => stats !== undefined),
          // A change elsewhere in the stack can leave this thread's numbers as they were.
          Stream.changesWith(
            (left, right) =>
              JSON.stringify([left.throughput, left.cost]) ===
              JSON.stringify([right.throughput, right.cost]),
          ),
        );
      }),
    );

  return ThreadStats.of({ subscribe });
});

export const layer = Layer.effect(ThreadStats, make);
