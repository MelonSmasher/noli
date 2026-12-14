import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Each peer's fleet key, pinned per Mesh transport the first time it bootstraps. A different
  // key waits in `pending_key` until a local administrator approves it.
  yield* sql`
    CREATE TABLE peers (
      transport TEXT PRIMARY KEY NOT NULL,
      public_key TEXT NOT NULL,
      pending_key TEXT,
      pinned_ms INTEGER NOT NULL
    ) WITHOUT ROWID
  `;
});
