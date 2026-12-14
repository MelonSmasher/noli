import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Causal heads per account: an operation drops the heads its context covers.
  yield* sql`
    CREATE TABLE account_heads (
      account_id TEXT NOT NULL,
      author TEXT NOT NULL,
      seq INTEGER NOT NULL,
      PRIMARY KEY (account_id, author, seq)
    ) WITHOUT ROWID
  `;
  // What the heads resolve to, rewritten in the transaction that applies an operation. A
  // tombstone is permanent; `withdrawn_by` names the one author that keeps a withdrawn account.
  yield* sql`
    CREATE TABLE account_snapshot (
      account_id TEXT PRIMARY KEY NOT NULL,
      origin TEXT NOT NULL,
      fields_json TEXT,
      withdrawn_by TEXT,
      tombstone INTEGER NOT NULL DEFAULT 0
    ) WITHOUT ROWID
  `;
});
