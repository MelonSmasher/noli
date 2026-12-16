/**
 * The accounting lane: delivers the state database's settlement queue to the fleet database. Each
 * fact commits there first (ledger row, totals, cost baseline and watermark together), then
 * leaves the queue; a crash between the two replays it, and the watermark makes that a no-op.
 * It runs on its own fiber, so a failing fleet database never holds up a thread or Stop.
 */
import {
  AccountId,
  AccountKind,
  accountIdOfInstance,
  OrchestrationV2ProviderTurnJson,
  ProjectId,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  type ThreadId,
  TurnTokenUsage,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as SqlClient from "effect/sql/SqlClient";
import type * as SqlError from "effect/sql/SqlError";
import * as Stream from "effect/Stream";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as EventSink from "../orchestration-v2/EventSink.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import { forkParked } from "../serverActivation.ts";
import * as UsageLedger from "./UsageLedger.ts";
import { deadlineOf, nextSettlementSeq, QUEUED_BEHIND_MS } from "./UsageSettlementQueue.ts";

/** Facts delivered per pass; a full pass is followed at once by another. */
const BATCH = 64;
/**
 * A fact still failing this long after it was queued, and after this many failures, is given up
 * on and settles as a gap. Age, so minutes of outage cost no turn its detail; failures too (about
 * an hour of retrying), so a machine back from a week off does not give up on its first one.
 */
export const MAX_FACT_AGE_MS = 7 * 24 * 60 * 60 * 1000;
export const MIN_GIVE_UP_ATTEMPTS = 16;
const MAX_BACKOFF_MS = 10 * 60_000;
/** Threads whose decoded waiting turns are kept between reads. */
const MAX_CACHED_THREADS = 512;
/** Past this many waiting facts the oldest lose their detail and settle as gaps. */
export const MAX_DETAILED_BACKLOG = 10_000;

export const retryDelayMs = (attempts: number) =>
  Math.min(MAX_BACKOFF_MS, 1_000 * 2 ** Math.max(0, attempts - 1));

const QueuedTurn = Schema.Struct({
  turn: OrchestrationV2ProviderTurnJson,
  runId: RunId,
  projectId: Schema.NullOr(ProjectId),
  providerInstanceId: ProviderInstanceId,
  driver: Schema.NullOr(ProviderDriverKind),
  requestedModel: Schema.String,
  routedAccountId: Schema.NullOr(AccountId),
  // A string, so a kind this build does not know leaves the turn readable, as unclassified.
  routedAccountKind: Schema.optional(Schema.NullOr(Schema.String)),
  sessionCost: Schema.NullOr(Schema.Struct({ amount: Schema.Number, currency: Schema.String })),
  observedAtMs: Schema.Number,
});
export type QueuedTurn = typeof QueuedTurn.Type;
const isAccountKind = Schema.is(AccountKind);
const decodeQueuedTurn = Schema.decodeUnknownEffect(Schema.fromJsonString(QueuedTurn));
const decodeLateUsage = Schema.decodeUnknownEffect(
  Schema.fromJsonString(
    Schema.Struct({ observedAtMs: Schema.Number, usage: Schema.optional(Schema.Unknown) }),
  ),
);
// Usage this build cannot read leaves the report counted, as one queued without usage.
const readLateUsage = Schema.decodeUnknownOption(TurnTokenUsage);
const decodeGap = Schema.decodeUnknownEffect(
  Schema.fromJsonString(Schema.Struct({ turns: Schema.Number })),
);

/** A queued turn and its place in its thread's order. */
export interface PendingTurn {
  readonly seq: number;
  /** The fact as queued; it changes when the provider reports the turn's usage again. */
  readonly payloadJson: string;
  readonly turn: UsageLedger.LedgerTurn;
}

interface QueueRow {
  readonly thread_id: ThreadId;
  readonly seq: number;
  readonly kind: "turn" | "late_usage" | "unaccounted" | "thread_deleted";
  readonly provider_turn_id: string | null;
  readonly queued_at_ms: number;
  readonly attempts: number;
  readonly payload_json: string | null;
}

export class UsageSettlement extends Context.Service<
  UsageSettlement,
  {
    /**
     * The thread's facts that wait to settle: ended turns, whose cost is provisional, and gaps,
     * turns given up on that the ledger has not counted yet.
     */
    readonly pending: (threadId: ThreadId) => Effect.Effect<
      {
        readonly turns: ReadonlyArray<PendingTurn>;
        readonly gaps: ReadonlyArray<{ readonly seq: number; readonly turns: number }>;
      },
      SqlError.SqlError
    >;
    /** Threads whose settled or waiting numbers may have changed. */
    readonly settled: Stream.Stream<ThreadId>;
    /** Delivers every due fact; returns when the next waiting fact is due, or null. */
    readonly drain: Effect.Effect<{ readonly nextDueMs: number | null }, SqlError.SqlError>;
  }
>()("noli/usageLedger/UsageSettlement") {}

export const make = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const ledger = yield* UsageLedger.UsageLedger;
  const accounts = yield* AccountStore.AccountStore;
  const settledHub = yield* PubSub.unbounded<ThreadId>();
  let unreadableFacts = 0;
  let truncations = 0;
  /** Passes in a row with a failed delivery; reset by a pass without one. */
  let failedPasses = 0;
  // Threads given a gap since the last backlog bound; only they can have gaps to merge.
  const newGapThreads = new Set<ThreadId>();
  // Once at start: a thread's first fact is always due by its own deadline, never left waiting
  // behind a fact that is gone.
  const startedAtMs = yield* Clock.currentTimeMillis;
  yield* sql`
    UPDATE usage_settlement_queue AS fact SET deadline_ms = min(fact.queued_at_ms, ${startedAtMs})
    WHERE fact.deadline_ms = ${QUEUED_BEHIND_MS}
      AND fact.seq = (SELECT min(seq) FROM usage_settlement_queue WHERE thread_id = fact.thread_id)
  `;

  const ledgerTurnOf = Effect.fn("UsageSettlement.ledgerTurnOf")(function* (
    threadId: ThreadId,
    queued: QueuedTurn,
  ) {
    // The router only routes to an account's own instance, so the instance names the account; a
    // steering restart keeps the old route, so a route the instance disagrees with is stale.
    const instanceAccount = accountIdOfInstance(queued.providerInstanceId);
    const accountId = instanceAccount ?? null;
    // Routed runs pinned the kind; a pinned account's is read now, and one removed since is unclassified.
    const routedKind =
      instanceAccount !== undefined && instanceAccount === queued.routedAccountId
        ? queued.routedAccountKind
        : null;
    const accountKind =
      (routedKind != null && isAccountKind(routedKind) ? routedKind : null) ??
      (accountId === null
        ? null
        : ((yield* accounts.list).find((candidate) => candidate.id === accountId)?.kind ?? null));
    return {
      turn: queued.turn,
      threadId,
      runId: queued.runId,
      projectId: queued.projectId,
      providerInstanceId: queued.providerInstanceId,
      driver: queued.driver,
      requestedModel: queued.requestedModel,
      accountId,
      accountKind,
      sessionCost: queued.sessionCost,
      observedAtMs: queued.observedAtMs,
    } satisfies UsageLedger.LedgerTurn;
  });

  const factOf = Effect.fn("UsageSettlement.factOf")(function* (
    row: QueueRow,
    threadDeleted: boolean,
  ) {
    switch (row.kind) {
      case "turn": {
        const queued = yield* decodeQueuedTurn(row.payload_json);
        return {
          kind: "turn",
          turn: yield* ledgerTurnOf(row.thread_id, queued),
          ledgerOnly: threadDeleted,
        } satisfies UsageLedger.SettlementFact;
      }
      case "late_usage": {
        const { observedAtMs, usage } = yield* decodeLateUsage(row.payload_json);
        return {
          kind: "late_usage",
          turnId: row.provider_turn_id ?? "",
          observedAtMs,
          usage: usage === undefined ? undefined : Option.getOrUndefined(readLateUsage(usage)),
        } satisfies UsageLedger.SettlementFact;
      }
      case "unaccounted": {
        // Compacted gaps carry how many turns they stand for; a single one carries none.
        const turns = row.payload_json === null ? 1 : (yield* decodeGap(row.payload_json)).turns;
        return {
          kind: "unaccounted",
          turns,
          ledgerOnly: threadDeleted,
        } satisfies UsageLedger.SettlementFact;
      }
      case "thread_deleted":
        return { kind: "thread_deleted" } satisfies UsageLedger.SettlementFact;
    }
  });

  // Waiting turns decoded once (a pinned account's kind as it was then), reused while their payload
  // stands, so outage refreshes do not decode the backlog again. Bounded; facts leave as they
  // settle or lose detail. Used only for a row with the same sequence and payload, which never
  // repeat, so an entry a racing read puts back is never served and the next read replaces it.
  const decodedPending = new Map<ThreadId, Map<number, PendingTurn>>();
  const forgetDecoded = (threadId: ThreadId) => decodedPending.delete(threadId);

  // Deletes exactly the fact delivered. Usage reported again while it was delivered changed the
  // row (or, after a crash, the ledger saw the change); the settled cost stays as delivered, and
  // the change becomes a late report after it, unless the thread is being deleted.
  const acknowledge = (
    row: QueueRow,
    nowMs: number,
    changedSinceSettled: boolean,
    threadDeleted: boolean,
  ) =>
    sql
      .withTransaction(
        Effect.gen(function* () {
          const deleted = changedSinceSettled
            ? []
            : yield* sql`
              DELETE FROM usage_settlement_queue
              WHERE thread_id = ${row.thread_id} AND seq = ${row.seq}
                AND payload_json IS ${row.payload_json}
              RETURNING seq
            `;
          if (deleted.length === 0) {
            // Only a change in usage is news; a reopen that kept it (or reported none) is not. A
            // late report updated while it was delivered is compared the same way.
            const usagePath = row.kind === "turn" ? "$.turn.turnTokenUsage" : "$.usage";
            const changed = yield* sql<{
              readonly same_usage: number;
              readonly usage_json: string | null;
            }>`
            DELETE FROM usage_settlement_queue
            WHERE thread_id = ${row.thread_id} AND seq = ${row.seq}
            RETURNING json_extract(payload_json, ${usagePath})
              IS json_extract(${row.payload_json}, ${usagePath}) AS same_usage,
              CASE WHEN json_extract(payload_json, ${usagePath} || '.usageStatus') = 'unavailable'
                THEN NULL ELSE json_extract(payload_json, ${usagePath}) END AS usage_json
          `;
            // Usage that went away, or became unavailable, is no report.
            const usageJson = changed[0]?.usage_json ?? null;
            // Deleted since delivery: its deletion was queued with `deleted_at`, read here by key.
            const [deleting] = yield* sql`
            SELECT 1 FROM orchestration_v2_projection_threads
            WHERE thread_id = ${row.thread_id} AND deleted_at IS NOT NULL
          `;
            if (
              usageJson !== null &&
              (changedSinceSettled || changed[0]?.same_usage !== 1) &&
              (row.kind === "turn" || row.kind === "late_usage") &&
              !threadDeleted &&
              deleting === undefined
            ) {
              const seq = yield* nextSettlementSeq(sql, row.thread_id);
              yield* sql`
              INSERT INTO usage_settlement_queue (
                thread_id, seq, kind, provider_turn_id, queued_at_ms, deadline_ms, payload_json
              )
              VALUES (
                ${row.thread_id}, ${seq}, 'late_usage', ${row.provider_turn_id}, ${nowMs},
                ${deadlineOf(sql, row.thread_id)},
                json_object('observedAtMs', ${nowMs}, 'usage', json(${usageJson}))
              )
            `;
            }
          }
          // The thread's next fact is due now that the one ahead of it is gone. Its own queue time,
          // not 0, so backed-up threads settle oldest first rather than in thread id order.
          yield* sql`
          UPDATE usage_settlement_queue SET deadline_ms = min(queued_at_ms, ${nowMs})
          WHERE thread_id = ${row.thread_id} AND deadline_ms = ${QUEUED_BEHIND_MS}
            AND seq = (SELECT min(seq) FROM usage_settlement_queue WHERE thread_id = ${row.thread_id})
        `;
          // A deleted thread's sequence goes once nothing of it waits; a fact queued after the
          // deletion still needs it to stay above the watermark until then.
          yield* sql`
          DELETE FROM usage_settlement_sequences
          WHERE thread_id = ${row.thread_id}
            AND NOT EXISTS (
              SELECT 1 FROM usage_settlement_queue WHERE thread_id = ${row.thread_id}
            )
            AND (
              ${row.kind === "thread_deleted" ? 1 : 0} = 1
              OR ${threadDeleted ? 1 : 0} = 1
            )
        `;
        }),
      )
      .pipe(
        // After the commit: only a read already running can put it back, and the next replaces it.
        Effect.tap(() =>
          Effect.sync(() => {
            const decoded = decodedPending.get(row.thread_id);
            decoded?.delete(row.seq);
            if (decoded?.size === 0) decodedPending.delete(row.thread_id);
          }),
        ),
      );

  // Decided at delivery, not when queued: once the thread is deleted, nothing of it may bring its
  // accounting back. Its turns still join the ledger (they were billed); its late reports go.
  const isThreadDeleted = (threadId: ThreadId) =>
    NodeSqliteClient.readOnly(
      sql`
        SELECT 1 FROM orchestration_v2_projection_threads
        WHERE thread_id = ${threadId} AND deleted_at IS NOT NULL
      `,
    ).pipe(Effect.map((rows) => rows.length > 0));

  /** Delivers one fact; the failure when it failed and was rescheduled. */
  const deliver = Effect.fn("UsageSettlement.deliver")(function* (row: QueueRow, nowMs: number) {
    const threadDeleted = row.kind !== "thread_deleted" && (yield* isThreadDeleted(row.thread_id));
    if (threadDeleted && row.kind === "late_usage") {
      yield* acknowledge(row, nowMs, false, true);
      return undefined;
    }
    // A fact that cannot be read can never be: it settles as a gap at once.
    const fact = yield* factOf(row, threadDeleted).pipe(
      Effect.catchTags({
        // Counted, not logged per fact: the failure could quote the queued payload, and a run of
        // unreadable facts would log once each. The drain reports the count once per pass.
        SchemaError: () =>
          Effect.sync(() => {
            unreadableFacts += 1;
          }).pipe(
            // An unreadable turn or gap is a gap; anything else only advances the watermark.
            Effect.as(
              row.kind === "turn" || row.kind === "unaccounted"
                ? ({
                    kind: "unaccounted",
                    turns: 1,
                    ledgerOnly: threadDeleted,
                  } satisfies UsageLedger.SettlementFact)
                : ({
                    kind: "late_usage",
                    turnId: "",
                    observedAtMs: nowMs,
                  } satisfies UsageLedger.SettlementFact),
            ),
          ),
      }),
    );
    const exit = yield* Effect.exit(ledger.settle({ threadId: row.thread_id, seq: row.seq, fact }));
    if (exit._tag === "Success") {
      yield* acknowledge(row, nowMs, exit.value === "replayed_changed", threadDeleted);
      yield* PubSub.publish(settledHub, row.thread_id);
      return undefined;
    }
    const attempts = row.attempts + 1;
    // A failure can take seconds (a locked database), so its retry counts from when it failed.
    const failedAtMs = yield* Clock.currentTimeMillis;
    // Given up: the detail goes, and the fact settles as a gap once the ledger takes writes.
    const giveUp =
      failedAtMs - row.queued_at_ms >= MAX_FACT_AGE_MS && attempts >= MIN_GIVE_UP_ATTEMPTS;
    yield* sql`
      UPDATE usage_settlement_queue
      SET attempts = ${attempts},
        deadline_ms = ${failedAtMs + retryDelayMs(attempts)},
        kind = CASE WHEN ${giveUp ? 1 : 0} = 1 AND kind = 'turn' THEN 'unaccounted' ELSE kind END,
        payload_json = CASE WHEN ${giveUp ? 1 : 0} = 1 AND kind = 'turn'
          THEN NULL ELSE payload_json END
      WHERE thread_id = ${row.thread_id} AND seq = ${row.seq}
    `;
    // The gap shows in the thread's numbers before it settles, and may merge with its others.
    if (giveUp && row.kind === "turn") {
      forgetDecoded(row.thread_id);
      newGapThreads.add(row.thread_id);
      yield* PubSub.publish(settledHub, row.thread_id);
    }
    return exit.cause;
  });

  // Keeps the queue bounded while the ledger refuses writes, the only time it grows: past the
  // bound the oldest turns keep only their place, and each thread's gaps merge into one row.
  const boundBacklog = Effect.gen(function* () {
    const [count] = yield* NodeSqliteClient.readOnly(
      sql<{ readonly detailed: number }>`
        SELECT turns AS detailed FROM usage_settlement_detail WHERE id = 1
      `,
    );
    const excess = (count?.detailed ?? 0) - MAX_DETAILED_BACKLOG;
    if (excess > 0) {
      const truncated = yield* sql<{ readonly thread_id: ThreadId }>`
        UPDATE usage_settlement_queue SET kind = 'unaccounted', payload_json = NULL
        WHERE (thread_id, seq) IN (
          SELECT thread_id, seq FROM usage_settlement_queue
          WHERE kind = 'turn' ORDER BY queued_at_ms LIMIT ${excess}
        )
        RETURNING thread_id
      `;
      for (const threadId of new Set(truncated.map((row) => row.thread_id))) {
        forgetDecoded(threadId);
        newGapThreads.add(threadId);
        yield* PubSub.publish(settledHub, threadId);
      }
      truncations += 1;
      // The first truncation and then each doubling log, so a long outage stays quiet.
      if ((truncations & (truncations - 1)) === 0) {
        yield* Effect.logWarning("usage-settlement.backlog-truncated", {
          facts: excess,
          truncations,
        });
      }
    }
    // Only threads that just gained a gap can have gaps to merge; each is walked by its key.
    // Gaps merge behind the thread's earliest fact only: that one may already be in the fleet
    // database (a crash before its acknowledgement), with its sequence spent.
    const threads = [...newGapThreads];
    newGapThreads.clear();
    for (const threadId of threads) {
      yield* sql.withTransaction(
        Effect.gen(function* () {
          // INDEXED BY needs the partial index's `kind = 'unaccounted'` kept verbatim, or it fails.
          const gaps = yield* sql<{ readonly seq: number; readonly payload_json: string | null }>`
            SELECT seq, payload_json
            FROM usage_settlement_queue INDEXED BY usage_settlement_queue_gaps
            WHERE thread_id = ${threadId} AND kind = 'unaccounted'
              AND seq > (SELECT min(seq) FROM usage_settlement_queue WHERE thread_id = ${threadId})
            ORDER BY seq
          `;
          const [into, ...rest] = gaps;
          if (into === undefined || rest.length === 0) return;
          let turns = 0;
          for (const gap of gaps) {
            const decoded =
              gap.payload_json === null
                ? Option.some({ turns: 1 })
                : yield* decodeGap(gap.payload_json).pipe(Effect.option);
            turns += Option.isSome(decoded) ? decoded.value.turns : 1;
          }
          // node:sqlite binds a JS number as REAL, which json_object would write as 5.0.
          yield* sql`
            UPDATE usage_settlement_queue
            SET payload_json = json_object('turns', CAST(${turns} AS INTEGER))
            WHERE thread_id = ${threadId} AND seq = ${into.seq}
          `;
          yield* sql`
            DELETE FROM usage_settlement_queue INDEXED BY usage_settlement_queue_gaps
            WHERE thread_id = ${threadId} AND kind = 'unaccounted' AND seq > ${into.seq}
          `;
        }),
      );
    }
  });

  // A thread's earliest fact decides when the thread is due. Facts behind it wait at
  // QUEUED_BEHIND_MS, so walking the deadline index in order reaches due heads without scanning
  // the backlog; the head check by primary key guards facts queued before that rule.
  const IS_HEAD = sql.literal(
    "fact.seq = (SELECT min(seq) FROM usage_settlement_queue WHERE thread_id = fact.thread_id)",
  );

  const drain = Effect.gen(function* () {
    let failed = 0;
    let delivered = 0;
    let firstFailure: unknown;
    while (true) {
      const nowMs = yield* Clock.currentTimeMillis;
      const dueThreads = yield* NodeSqliteClient.readOnly(
        sql<{ readonly thread_id: ThreadId }>`
          SELECT fact.thread_id FROM usage_settlement_queue AS fact
          WHERE fact.deadline_ms <= ${nowMs} AND ${IS_HEAD}
          ORDER BY fact.deadline_ms
          LIMIT ${BATCH}
        `,
      );
      if (dueThreads.length === 0) break;
      // Up to a batch of facts per pass, each thread's in order, so a backed-up thread drains a
      // batch at a time; a thread stops at its first failure, so its later facts never pass it.
      let budget = BATCH;
      // Shared out, so one thread's long backlog does not hold up the others due with it.
      const perThread = Math.max(1, Math.floor(BATCH / dueThreads.length));
      for (const { thread_id: threadId } of dueThreads) {
        if (budget <= 0) break;
        const seqs = yield* NodeSqliteClient.readOnly(
          sql<{ readonly seq: number }>`
            SELECT seq FROM usage_settlement_queue WHERE thread_id = ${threadId}
            ORDER BY seq LIMIT ${Math.min(budget, perThread)}
          `,
        );
        for (const { seq } of seqs) {
          budget -= 1;
          // Read just before delivering, so a correction made while it waited is what settles.
          const [row] = yield* NodeSqliteClient.readOnly(
            sql<QueueRow>`
              SELECT thread_id, seq, kind, provider_turn_id, queued_at_ms, attempts, payload_json
              FROM usage_settlement_queue WHERE thread_id = ${threadId} AND seq = ${seq}
            `,
          );
          if (row === undefined) continue;
          const failure = yield* deliver(row, nowMs);
          if (failure === undefined) {
            delivered += 1;
            continue;
          }
          failed += 1;
          firstFailure ??= failure;
          break;
        }
      }
      // A failing ledger ends the drain after this pass, so the backlog bound and the warning
      // run even when each failure is slow; due healthy threads drain on the next wake at once.
      if (failed > 0) break;
    }
    if (unreadableFacts > 0) {
      yield* Effect.logWarning("usage-settlement.unreadable-facts", { facts: unreadableFacts });
      unreadableFacts = 0;
    }
    if (failed > 0) {
      failedPasses += 1;
      // The first failed pass and then each doubling log, so an outage stays quiet however much
      // new work keeps arriving.
      if ((failedPasses & (failedPasses - 1)) === 0) {
        yield* Effect.logWarning("usage-settlement.deliver-failed", {
          facts: failed,
          failedPasses,
          cause: firstFailure,
        });
      }
    } else if (delivered > 0) {
      // Only a delivery shows the ledger recovered; a pass with nothing due proves nothing.
      failedPasses = 0;
    }
    // A fact behind a rescheduled head waits for it, so only heads set the next wake.
    const [next] = yield* NodeSqliteClient.readOnly(
      sql<{ readonly next: number }>`
        SELECT fact.deadline_ms AS next FROM usage_settlement_queue AS fact
        WHERE ${IS_HEAD}
        ORDER BY fact.deadline_ms
        LIMIT 1
      `,
    );
    const nextDueMs = next?.next ?? null;
    // While a head waits out a backoff, turns can pile up behind it without any delivery
    // failing, so the bound also runs whenever one is waiting. Healthy, it never runs.
    if (failed > 0 || (nextDueMs !== null && nextDueMs > (yield* Clock.currentTimeMillis))) {
      yield* boundBacklog;
    }
    return { nextDueMs };
  }).pipe(Effect.withSpan("UsageSettlement.drain"));

  const pending = Effect.fn("UsageSettlement.pending")(function* (threadId: ThreadId) {
    // INDEXED BY needs the partial index's `kind IN (...)` kept verbatim, or it fails.
    const rows = yield* NodeSqliteClient.readOnly(
      sql<{
        readonly seq: number;
        readonly kind: QueueRow["kind"];
        readonly payload_json: string | null;
      }>`
        SELECT seq, kind, payload_json
        FROM usage_settlement_queue INDEXED BY usage_settlement_queue_pending
        WHERE thread_id = ${threadId} AND kind IN ('turn', 'unaccounted')
        ORDER BY seq
      `,
    );
    const previous = decodedPending.get(threadId);
    const turns: Array<PendingTurn> = [];
    const gaps: Array<{ readonly seq: number; readonly turns: number }> = [];
    for (const row of rows) {
      if (row.kind === "unaccounted") {
        const gap =
          row.payload_json === null
            ? Option.some({ turns: 1 })
            : yield* decodeGap(row.payload_json).pipe(Effect.option);
        gaps.push({ seq: row.seq, turns: Option.isSome(gap) ? gap.value.turns : 1 });
        continue;
      }
      if (row.payload_json === null) continue;
      const cached = previous?.get(row.seq);
      if (cached?.payloadJson === row.payload_json) {
        turns.push(cached);
        continue;
      }
      const queued = yield* decodeQueuedTurn(row.payload_json).pipe(Effect.option);
      if (Option.isSome(queued)) {
        const turn = {
          seq: row.seq,
          payloadJson: row.payload_json,
          turn: yield* ledgerTurnOf(threadId, queued.value),
        };
        turns.push(turn);
      }
    }
    decodedPending.delete(threadId);
    if (turns.length > 0) {
      decodedPending.set(threadId, new Map(turns.map((turn) => [turn.seq, turn])));
      for (const oldest of decodedPending.keys()) {
        if (decodedPending.size <= MAX_CACHED_THREADS) break;
        decodedPending.delete(oldest);
      }
    }
    return { turns, gaps };
  });

  return UsageSettlement.of({
    pending,
    settled: Stream.fromPubSub(settledHub),
    drain,
  });
});

export const layer = Layer.effect(UsageSettlement, make);

/**
 * Drains the queue at start, whenever the projection may have queued a fact, and when the
 * earliest waiting fact falls due; otherwise it waits, with no timer while nothing waits.
 */
export const layerWorker = Layer.effectDiscard(
  Effect.gen(function* () {
    const settlement = yield* UsageSettlement;
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const eventSink = yield* EventSink.EventSinkV2;
    const wake = yield* Queue.sliding<true>(1);

    let listenerFailures = 0;
    // Takes its place in the event log first, then wakes the drain, then reads from that place:
    // a fact committed between the drain and the subscription still wakes it. Resubscribes after
    // any end, so facts committed while it was not listening still settle.
    yield* forkParked(
      Effect.forever(
        eventSink.latestSequence().pipe(
          Effect.tap(() => Queue.offer(wake, true)),
          Effect.flatMap((sequence) =>
            Stream.runForEach(orchestrator.streamDomainEventsFrom(sequence), (event) =>
              (event.type === "provider-turn.updated" &&
                event.payload.status !== "pending" &&
                event.payload.status !== "running") ||
              event.type === "thread.deleted"
                ? Queue.offer(wake, true).pipe(Effect.asVoid)
                : Effect.void,
            ),
          ),
          Effect.matchCauseEffect({
            onSuccess: () =>
              Effect.sync(() => {
                listenerFailures = 0;
              }).pipe(Effect.andThen(Effect.sleep(Duration.seconds(1)))),
            onFailure: (cause) =>
              Effect.suspend(() => {
                listenerFailures += 1;
                // The first failure and then each doubling log, so a stuck stream stays quiet.
                const log = (listenerFailures & (listenerFailures - 1)) === 0;
                return (
                  log
                    ? Effect.logWarning("usage-settlement.events-failed", {
                        cause,
                        failures: listenerFailures,
                      })
                    : Effect.void
                ).pipe(
                  Effect.andThen(Effect.sleep(Duration.millis(retryDelayMs(listenerFailures)))),
                );
              }),
          }),
        ),
      ),
    );

    // Consecutive drain failures back off from a second up to the cap; a success resets it.
    let drainFailures = 0;
    yield* forkParked(
      Effect.forever(
        Effect.gen(function* () {
          const { nextDueMs } = yield* settlement.drain;
          drainFailures = 0;
          const nowMs = yield* Clock.currentTimeMillis;
          const woken = Queue.take(wake).pipe(Effect.asVoid);
          yield* nextDueMs === null
            ? woken
            : Effect.raceFirst(
                woken,
                Effect.sleep(Duration.millis(Math.max(0, nextDueMs - nowMs))),
              );
        }).pipe(
          Effect.catchCause((cause) =>
            Effect.logWarning("usage-settlement.drain-failed", { cause }).pipe(
              Effect.andThen(
                Effect.suspend(() => Effect.sleep(Duration.millis(retryDelayMs(++drainFailures)))),
              ),
            ),
          ),
        ),
      ),
    );
  }),
);
