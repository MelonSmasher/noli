import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // One row per ended provider turn, written once with its cost pinned. NULL is unknown, never
  // zero. `reported_session_cost` is the provider's running session total at this turn, kept so
  // the next turn's reported cost can be taken as the difference.
  yield* sql`
    CREATE TABLE usage_ledger_turns (
      turn_id TEXT PRIMARY KEY NOT NULL,
      origin_author TEXT NOT NULL,
      thread_id TEXT NOT NULL,
      run_id TEXT NOT NULL,
      project_id TEXT,
      provider_thread_id TEXT NOT NULL,
      turn_ordinal INTEGER NOT NULL,
      account_id TEXT,
      driver TEXT,
      provider_instance_id TEXT NOT NULL,
      model TEXT NOT NULL,
      models_json TEXT,
      status TEXT NOT NULL,
      started_at_ms INTEGER,
      finished_at_ms INTEGER NOT NULL,
      uncached_input_tokens INTEGER,
      cached_input_tokens INTEGER,
      cache_write_tokens INTEGER,
      output_tokens INTEGER,
      reasoning_tokens INTEGER,
      usage_status TEXT NOT NULL CHECK (usage_status IN ('complete', 'partial', 'unavailable')),
      reported_cost REAL,
      reported_currency TEXT,
      reported_session_cost REAL,
      cost_micros INTEGER,
      cost_partial INTEGER NOT NULL,
      price_card_id TEXT,
      cost_kind TEXT CHECK (cost_kind IN ('subscription_equiv', 'api_estimate')),
      recorded_at_ms INTEGER NOT NULL
    ) WITHOUT ROWID
  `;
  yield* sql`CREATE INDEX usage_ledger_turns_finished ON usage_ledger_turns (finished_at_ms)`;
  yield* sql`
    CREATE INDEX usage_ledger_turns_provider_thread
    ON usage_ledger_turns (provider_thread_id, turn_ordinal)
  `;
  // Raw rows past retention, summed per UTC day. `rollup_key` is the JSON array of the grouping
  // columns, because SQLite treats NULLs as distinct in a composite key.
  yield* sql`
    CREATE TABLE usage_ledger_daily (
      rollup_key TEXT PRIMARY KEY NOT NULL,
      day TEXT NOT NULL,
      origin_author TEXT NOT NULL,
      account_id TEXT,
      model TEXT NOT NULL,
      project_id TEXT,
      cost_kind TEXT,
      reported_currency TEXT,
      turns INTEGER NOT NULL,
      incomplete_usage_turns INTEGER NOT NULL,
      uncached_input_tokens INTEGER,
      cached_input_tokens INTEGER,
      cache_write_tokens INTEGER,
      output_tokens INTEGER,
      reasoning_tokens INTEGER,
      reported_cost REAL,
      cost_micros INTEGER,
      partial_cost_turns INTEGER NOT NULL,
      unpriced_turns INTEGER NOT NULL
    ) WITHOUT ROWID
  `;
  yield* sql`CREATE INDEX usage_ledger_daily_day ON usage_ledger_daily (day)`;
});
