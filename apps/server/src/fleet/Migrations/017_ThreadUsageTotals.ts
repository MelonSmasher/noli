import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Each local thread's settled turns per cost kind, kept apart from raw-row retention: daily
  // rollups drop the thread, so this is the only place a thread's older cost survives.
  // `kind` is 'unclassified' for turns whose account was not known.
  yield* sql`
    CREATE TABLE thread_usage_totals (
      thread_id TEXT NOT NULL,
      kind TEXT NOT NULL CHECK (kind IN ('api_estimate', 'subscription_equiv', 'unclassified')),
      turns INTEGER NOT NULL,
      cost_micros INTEGER,
      partial_turns INTEGER NOT NULL,
      unpriced_turns INTEGER NOT NULL,
      PRIMARY KEY (thread_id, kind)
    ) WITHOUT ROWID
  `;
  // The last settlement applied per thread, and the facts that could not be accounted.
  // `last_usage_key` is that turn's usage as settled, so a replay after a crash can tell whether
  // the usage changed while the fact waited to be acknowledged.
  yield* sql`
    CREATE TABLE thread_usage_watermarks (
      thread_id TEXT PRIMARY KEY NOT NULL,
      last_seq INTEGER NOT NULL,
      unaccounted_turns INTEGER NOT NULL DEFAULT 0,
      late_usage_turns INTEGER NOT NULL DEFAULT 0,
      last_usage_key TEXT
    ) WITHOUT ROWID
  `;
  // A provider session's running reported cost at its latest settled turn, so the next turn's
  // reported cost is a difference even after that turn's raw row is rolled up.
  yield* sql`
    CREATE TABLE provider_session_cost_baselines (
      provider_thread_id TEXT PRIMARY KEY NOT NULL,
      thread_id TEXT NOT NULL,
      turn_ordinal INTEGER NOT NULL,
      session_cost REAL NOT NULL,
      currency TEXT NOT NULL
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE INDEX provider_session_cost_baselines_thread
    ON provider_session_cost_baselines (thread_id)
  `;
  // Owner-only facts about what the totals miss: a usage report after its turn settled, once per
  // turn. Deleted with the thread's totals.
  yield* sql`
    CREATE TABLE thread_usage_late_reports (
      thread_id TEXT NOT NULL,
      turn_id TEXT NOT NULL,
      recorded_at_ms INTEGER NOT NULL,
      PRIMARY KEY (thread_id, turn_id)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE TABLE usage_ledger_meta (
      key TEXT PRIMARY KEY NOT NULL,
      value INTEGER NOT NULL
    ) WITHOUT ROWID
  `;

  // Backfill from the raw rows still kept; older turns were rolled up without their thread.
  // Threads deleted before this migration keep their backfilled totals: no deletion fact will
  // come for them. That is a bounded, one-time leftover.
  yield* sql`
    INSERT INTO thread_usage_totals (
      thread_id, kind, turns, cost_micros, partial_turns, unpriced_turns
    )
    SELECT thread_id, coalesce(cost_kind, 'unclassified'), count(*), sum(cost_micros),
      sum(cost_partial), sum(cost_micros IS NULL)
    FROM usage_ledger_turns
    GROUP BY thread_id, coalesce(cost_kind, 'unclassified')
  `;
  // One baseline per provider thread, from its highest-ordinal row with a reported total, the
  // latest finished on a tie: an ordinal is not unique in the ledger (a provider can reuse one
  // across a restart), and two rows for one key would fail the upgrade.
  yield* sql`
    INSERT OR IGNORE INTO provider_session_cost_baselines (
      provider_thread_id, thread_id, turn_ordinal, session_cost, currency
    )
    SELECT provider_thread_id, thread_id, turn_ordinal, reported_session_cost, reported_currency
    FROM (
      SELECT *, row_number() OVER (
        PARTITION BY provider_thread_id
        ORDER BY turn_ordinal DESC, finished_at_ms DESC, turn_id DESC
      ) AS newest
      FROM usage_ledger_turns
      WHERE reported_session_cost IS NOT NULL AND reported_currency IS NOT NULL
    )
    WHERE newest = 1
  `;
  // Per-thread history starts with the oldest raw row kept, or now on a machine with none.
  yield* sql`
    INSERT INTO usage_ledger_meta (key, value)
    SELECT 'thread_history_from_ms',
      coalesce(
        (SELECT min(finished_at_ms) FROM usage_ledger_turns),
        CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
      )
  `;
});
