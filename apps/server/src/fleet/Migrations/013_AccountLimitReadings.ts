import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // One fleet account's shared usage record, replaced in place: bounded by the accounts, never a
  // log. Rows of accounts no longer shared are deleted.
  yield* sql`
    CREATE TABLE account_limit_readings (
      account_id TEXT PRIMARY KEY,
      record_json TEXT NOT NULL
    ) WITHOUT ROWID
  `;
});
