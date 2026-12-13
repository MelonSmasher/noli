import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Delegated children started on a routing role, which run read-only. Local and never
  // replicated: the child runs on the machine that started it.
  yield* sql`
    CREATE TABLE role_threads (
      thread_id TEXT PRIMARY KEY,
      role TEXT NOT NULL,
      parent_thread_id TEXT NOT NULL,
      created_at_ms INTEGER NOT NULL
    ) WITHOUT ROWID
  `;
});
