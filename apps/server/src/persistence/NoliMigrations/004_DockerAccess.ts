import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Access to yours: one row per resource of yours a thread may use, by identity (a volume by
  // name plus `created_at`). Access is not ownership: the resource stays the user's. A service
  // the thread rebuilt records its original in `replacement_of`; when the access ends that row
  // stays with `thread_id = ''` (check-only), so Docker's restarts of it are still checked.
  yield* sql`
    CREATE TABLE docker_access (
      engine_id TEXT NOT NULL,
      thread_id TEXT NOT NULL,
      kind TEXT NOT NULL CHECK (kind IN ('container', 'volume', 'network')),
      docker_id TEXT NOT NULL,
      created_at INTEGER NOT NULL,
      granted_at INTEGER NOT NULL,
      start_checked INTEGER NOT NULL DEFAULT 0,
      bind_roots TEXT NOT NULL DEFAULT '[]',
      replacement_of TEXT,
      PRIMARY KEY (engine_id, thread_id, kind, docker_id)
    ) WITHOUT ROWID
  `;
  yield* sql`CREATE INDEX docker_access_resource ON docker_access (engine_id, kind, docker_id)`;
  yield* sql`
    CREATE INDEX docker_access_start_checked ON docker_access (engine_id)
    WHERE start_checked = 1
  `;
});
