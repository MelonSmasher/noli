import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Ledger rows other machines published in `fleet.usage`, as their origin pinned them. Same
  // columns and NULL-is-unknown rule as `usage_ledger_turns`; the same rollup moves them into
  // `usage_ledger_daily` keyed by their origin.
  yield* sql`
    CREATE TABLE fleet_usage_rows (
      origin_author TEXT NOT NULL,
      turn_id TEXT NOT NULL,
      thread_id TEXT NOT NULL,
      run_id TEXT NOT NULL,
      project_id TEXT,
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
      cost_micros INTEGER,
      cost_partial INTEGER NOT NULL,
      price_card_id TEXT,
      cost_kind TEXT CHECK (cost_kind IN ('subscription_equiv', 'api_estimate')),
      PRIMARY KEY (origin_author, turn_id)
    ) WITHOUT ROWID
  `;
  yield* sql`CREATE INDEX fleet_usage_rows_finished ON fleet_usage_rows (finished_at_ms)`;
  // Local turns waiting to be signed into `fleet.usage`. The triggers keep it in the ledger
  // write's own transaction, so no turn is lost or queued twice.
  yield* sql`
    CREATE TABLE fleet_usage_outbox (
      id INTEGER PRIMARY KEY,
      turn_id TEXT NOT NULL UNIQUE
    )
  `;
  yield* sql`
    INSERT INTO fleet_usage_outbox (turn_id)
    SELECT turn_id FROM usage_ledger_turns ORDER BY finished_at_ms
  `;
  yield* sql`
    CREATE TRIGGER usage_ledger_turns_outbox AFTER INSERT ON usage_ledger_turns BEGIN
      INSERT OR IGNORE INTO fleet_usage_outbox (turn_id) VALUES (NEW.turn_id);
    END
  `;
  yield* sql`
    CREATE TRIGGER usage_ledger_turns_outbox_rolled_up AFTER DELETE ON usage_ledger_turns BEGIN
      DELETE FROM fleet_usage_outbox WHERE turn_id = OLD.turn_id;
    END
  `;
  yield* sql`CREATE INDEX ops_usage_key ON ops (author, key) WHERE domain = 'fleet.usage'`;
});
