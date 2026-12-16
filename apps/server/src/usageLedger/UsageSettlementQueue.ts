/**
 * The state database's side of usage settlement: the facts the projection writes into
 * `usage_settlement_queue` in the transaction of the event they come from. `UsageSettlement`
 * delivers them to the fleet database's ledger in order and deletes each one it delivered.
 */
import type { OrchestrationV2ProviderTurn, RunId, ThreadId } from "@noli/contracts";
import * as Effect from "effect/Effect";
import type * as SqlClient from "effect/sql/SqlClient";

import { UNKNOWN_MODEL } from "./turnCost.ts";

const OPEN_STATUSES: ReadonlySet<string> = new Set(["pending", "running"]);

export { UNKNOWN_MODEL } from "./turnCost.ts";

/**
 * The deadline of a fact queued behind others of its thread. Only a thread's first fact carries
 * a real deadline (its retry time); the ones behind it wait here and are made due when the fact
 * ahead of them settles, so the deadline index alone finds the work that is due.
 */
export const QUEUED_BEHIND_MS = 8_640_000_000_000_000;

/**
 * Due at once (0, so a clock stepped back cannot delay it), unless the thread already has facts
 * waiting, which this one then queues behind. Only a retry carries a real time.
 */
export const deadlineOf = (sql: SqlClient.SqlClient, threadId: ThreadId) => sql`
  CASE WHEN EXISTS (SELECT 1 FROM usage_settlement_queue WHERE thread_id = ${threadId})
    THEN ${QUEUED_BEHIND_MS} ELSE 0 END
`;

/** The thread's next settlement sequence; it never restarts while the thread is kept. */
export const nextSettlementSeq = (sql: SqlClient.SqlClient, threadId: ThreadId) =>
  sql<{ readonly last_seq: number }>`
    INSERT INTO usage_settlement_sequences (thread_id, last_seq) VALUES (${threadId}, 1)
    ON CONFLICT (thread_id) DO UPDATE SET last_seq = last_seq + 1
    RETURNING last_seq
  `.pipe(Effect.map(([row]) => row!.last_seq));

/** What the waiting fact's turn says it ran on: its model and the usage's reported models. */
const waitingModels = (sql: SqlClient.SqlClient, threadId: ThreadId, turnId: string) =>
  sql<{ readonly model: string | null; readonly models: string | null }>`
    SELECT
      json_extract(payload_json, '$.turn.model') AS model,
      json_extract(payload_json, '$.turn.turnTokenUsage.models') AS models
    FROM usage_settlement_queue
    WHERE thread_id = ${threadId} AND kind = 'turn' AND provider_turn_id = ${turnId}
  `.pipe(Effect.map(([row]) => ({ model: row?.model ?? null, models: row?.models ?? null })));

/**
 * The projection does not carry a turn's reported model from one end to the next, so a waiting
 * fact replaced by an end naming no model at all keeps what it had: the model, and the models
 * its usage ran on (several leave it unpriced rather than priced at one).
 */
const keepReportedModels = Effect.fn("UsageSettlementQueue.keepReportedModels")(function* (
  sql: SqlClient.SqlClient,
  threadId: ThreadId,
  turnId: string,
  turnJson: string,
  kept: { readonly model: string | null; readonly models: string | null },
) {
  if (kept.model !== null) {
    yield* sql`
      UPDATE usage_settlement_queue
      SET payload_json = json_set(payload_json, '$.turn.model', ${kept.model})
      WHERE thread_id = ${threadId} AND kind = 'turn' AND provider_turn_id = ${turnId}
        AND json_extract(${turnJson}, '$.model') IS NULL
        AND json_extract(${turnJson}, '$.turnTokenUsage.models') IS NULL
    `;
  }
  if (kept.models !== null) {
    yield* sql`
      UPDATE usage_settlement_queue
      SET payload_json = json_set(payload_json, '$.turn.turnTokenUsage.models', json(${kept.models}))
      WHERE thread_id = ${threadId} AND kind = 'turn' AND provider_turn_id = ${turnId}
        AND json_extract(${turnJson}, '$.model') IS NULL
        AND json_extract(${turnJson}, '$.turnTokenUsage.models') IS NULL
        AND json_extract(payload_json, '$.turn.turnTokenUsage') IS NOT NULL
    `;
  }
});

/**
 * Queues an ended provider turn with what the projection knows now (its attempt's instance, the
 * run's model unless a restart moved the run on). Usage changing again refreshes the waiting
 * fact, and once settled is queued as a late report, so a settled cost never changes.
 */
export const queueProviderTurn = Effect.fn("UsageSettlementQueue.queueProviderTurn")(function* (
  sql: SqlClient.SqlClient,
  input: {
    readonly threadId: ThreadId;
    readonly runId: RunId | undefined;
    readonly turn: Pick<
      OrchestrationV2ProviderTurn,
      "id" | "providerThreadId" | "status" | "turnTokenUsage"
    >;
    /** The turn as the projection held it before this event, if it did. */
    readonly previous: { readonly status: string; readonly usageJson: string | null } | undefined;
    /** The turn as the projection stores it. */
    readonly turnJson: string;
    readonly driver: string | null;
    readonly nowMs: number;
  },
) {
  const { threadId, turn, previous } = input;
  if (OPEN_STATUSES.has(turn.status)) return;
  // Turns outside a run (imports, history) were never billed by this machine.
  if (input.runId === undefined) return;
  // A turn ending after its thread was deleted (a run the deletion interrupted) was still billed,
  // so it is queued like any other; delivery decides what a deleted thread keeps.
  if (previous !== undefined && !OPEN_STATUSES.has(previous.status)) {
    // Read through SQLite so both sides are in its JSON form.
    // Usage reported as unavailable is no report at all, as is the same usage again.
    const [usage] = yield* sql<{ readonly usage_json: string | null }>`
      SELECT CASE
        WHEN json_extract(${input.turnJson}, '$.turnTokenUsage.usageStatus') = 'unavailable' THEN NULL
        ELSE json_extract(${input.turnJson}, '$.turnTokenUsage')
      END AS usage_json
    `;
    const usageJson = usage?.usage_json ?? null;
    if (usageJson === null || usageJson === previous.usageJson) return;
    const kept = yield* waitingModels(sql, threadId, turn.id);
    const refreshed = yield* sql`
      UPDATE usage_settlement_queue
      SET payload_json = json_set(payload_json, '$.turn', json(${input.turnJson}))
      WHERE thread_id = ${threadId} AND kind = 'turn' AND provider_turn_id = ${turn.id}
      RETURNING seq
    `;
    if (refreshed.length > 0)
      return yield* keepReportedModels(sql, threadId, turn.id, input.turnJson, kept);
    // The ledger compares the newest report with what it settled.
    const waiting = yield* sql`
      UPDATE usage_settlement_queue
      SET payload_json = json_set(payload_json, '$.usage', json(${usageJson}))
      WHERE thread_id = ${threadId} AND kind = 'late_usage' AND provider_turn_id = ${turn.id}
      RETURNING seq
    `;
    if (waiting.length > 0) return;
    const seq = yield* nextSettlementSeq(sql, threadId);
    yield* sql`
      INSERT INTO usage_settlement_queue (
        thread_id, seq, kind, provider_turn_id, queued_at_ms, deadline_ms, payload_json
      )
      VALUES (
        ${threadId}, ${seq}, 'late_usage', ${turn.id}, ${input.nowMs},
        ${deadlineOf(sql, threadId)},
        json_object('observedAtMs', ${input.nowMs}, 'usage', json(${usageJson}))
      )
    `;
    return;
  }
  // A turn that ended, reopened and ended again while its first fact waits updates that fact,
  // keeping the usage it reported if the new end reports none (or reports it unavailable).
  const kept = yield* waitingModels(sql, threadId, turn.id);
  const reopened = yield* sql`
    UPDATE usage_settlement_queue
    SET payload_json = json_set(
      payload_json,
      '$.turn',
      CASE
        WHEN coalesce(
            json_extract(${input.turnJson}, '$.turnTokenUsage.usageStatus'), 'unavailable'
          ) = 'unavailable'
          AND coalesce(
            json_extract(payload_json, '$.turn.turnTokenUsage.usageStatus'), 'unavailable'
          ) != 'unavailable'
        -- The kept usage keeps the model it ran on, too.
        THEN CASE WHEN json_extract(payload_json, '$.turn.model') IS NULL
          THEN json_set(
            json_remove(json(${input.turnJson}), '$.model'),
            '$.turnTokenUsage',
            json(json_extract(payload_json, '$.turn.turnTokenUsage'))
          )
          ELSE json_set(
            json(${input.turnJson}),
            '$.turnTokenUsage',
            json(json_extract(payload_json, '$.turn.turnTokenUsage')),
            '$.model',
            json_extract(payload_json, '$.turn.model')
          )
        END
        ELSE json(${input.turnJson})
      END
    )
    WHERE thread_id = ${threadId} AND kind = 'turn' AND provider_turn_id = ${turn.id}
    RETURNING seq
  `;
  if (reopened.length > 0)
    return yield* keepReportedModels(sql, threadId, turn.id, input.turnJson, kept);
  const [run] = yield* sql<{
    readonly provider_instance_id: string | null;
    readonly model: string | null;
    readonly account_id: string | null;
    readonly account_kind: string | null;
  }>`
    SELECT
      json_extract(payload_json, '$.providerInstanceId') AS provider_instance_id,
      -- A native child runs under its parent's run but may run another model: its own thread's
      -- selection is its fallback, or none (unpriced) rather than the parent's price. A turn ending
      -- after a restart moved its run to another attempt may have run another model than the
      -- run now selects, so it has no fallback either.
      CASE WHEN thread_id = ${threadId}
        THEN CASE
          WHEN json_extract(${input.turnJson}, '$.runAttemptId') IS NOT NULL
            AND json_extract(payload_json, '$.activeAttemptId')
              IS NOT json_extract(${input.turnJson}, '$.runAttemptId')
          THEN NULL
          ELSE json_extract(payload_json, '$.modelSelection.model')
        END
        ELSE (
          SELECT json_extract(child.payload_json, '$.modelSelection.model')
          FROM orchestration_v2_projection_threads AS child WHERE child.thread_id = ${threadId}
        )
      END AS model,
      json_extract(payload_json, '$.accountRoute.accountId') AS account_id,
      json_extract(payload_json, '$.accountRoute.accountKind') AS account_kind
    FROM orchestration_v2_projection_runs WHERE run_id = ${input.runId}
  `;
  if (run === undefined || run.provider_instance_id === null) return;
  const seq = yield* nextSettlementSeq(sql, threadId);
  // Terminal is each adapter's final usage signal: none has shown usage arriving after it, so a
  // turn is due at once, or as soon as the facts ahead of it settle.
  yield* sql`
    INSERT INTO usage_settlement_queue (
      thread_id, seq, kind, provider_turn_id, queued_at_ms, deadline_ms, payload_json
    )
    VALUES (
      ${threadId}, ${seq}, 'turn', ${turn.id}, ${input.nowMs},
      ${deadlineOf(sql, threadId)},
      json_object(
        'turn', json(${input.turnJson}),
        'runId', ${input.runId},
        'projectId', (
          SELECT json_extract(payload_json, '$.projectId')
          FROM orchestration_v2_projection_threads WHERE thread_id = ${threadId}
        ),
        -- Where the turn ran. A steering restart moves the run, and may rewrite its provider
        -- thread, before the interrupted turn ends; only the turn's own attempt never changes.
        'providerInstanceId', coalesce(
          (
            SELECT json_extract(payload_json, '$.providerInstanceId')
            FROM orchestration_v2_projection_run_attempts
            WHERE attempt_id = json_extract(${input.turnJson}, '$.runAttemptId')
          ),
          (
            SELECT json_extract(payload_json, '$.providerInstanceId')
            FROM orchestration_v2_projection_provider_threads
            WHERE provider_thread_id = ${turn.providerThreadId}
          ),
          ${run.provider_instance_id}
        ),
        'driver', coalesce((
          SELECT json_extract(payload_json, '$.driver')
          FROM orchestration_v2_projection_provider_threads
          WHERE provider_thread_id = ${turn.providerThreadId}
        ), ${input.driver}),
        'requestedModel', ${run.model ?? UNKNOWN_MODEL},
        'routedAccountId', ${run.account_id},
        'routedAccountKind', ${run.account_kind},
        'sessionCost', json((
          SELECT json_extract(payload_json, '$.contextUsage.cost')
          FROM orchestration_v2_projection_provider_threads
          WHERE provider_thread_id = ${turn.providerThreadId}
        )),
        'observedAtMs', ${input.nowMs}
      )
    )
  `;
});

/**
 * Queues the thread's deletion after its other facts, so the lane settles them first and then
 * drops the thread's totals. A deletion applied again is not queued twice.
 */
export const queueThreadDeleted = Effect.fn("UsageSettlementQueue.queueThreadDeleted")(function* (
  sql: SqlClient.SqlClient,
  input: { readonly threadId: ThreadId; readonly nowMs: number },
) {
  const [alreadyDeleted] = yield* sql`
    SELECT 1 FROM orchestration_v2_projection_threads
    WHERE thread_id = ${input.threadId} AND deleted_at IS NOT NULL
  `;
  if (alreadyDeleted !== undefined) return;
  const seq = yield* nextSettlementSeq(sql, input.threadId);
  yield* sql`
    INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms)
    VALUES (
      ${input.threadId}, ${seq}, 'thread_deleted', ${input.nowMs},
      ${deadlineOf(sql, input.threadId)}
    )
  `;
});
