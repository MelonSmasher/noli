import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  yield* sql`
    CREATE TABLE usage_judge_calls (
      recorded_at_ms INTEGER NOT NULL,
      instance_id TEXT,
      account_id TEXT,
      model TEXT,
      outcome TEXT NOT NULL,
      latency_ms INTEGER NOT NULL,
      uncached_input_tokens INTEGER,
      cached_input_tokens INTEGER,
      cache_creation_tokens INTEGER,
      output_tokens INTEGER,
      reasoning_tokens INTEGER
    )
  `;
  yield* sql`CREATE INDEX usage_judge_calls_recorded_at ON usage_judge_calls (recorded_at_ms)`;
});
