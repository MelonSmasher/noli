import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // The replicated layers of this machine's settings: per profile and field, the value its heads
  // agree on. Rewritten in the transaction that applies an operation; no row while heads disagree.
  yield* sql`
    CREATE TABLE policy_snapshot (
      profile TEXT NOT NULL,
      field TEXT NOT NULL,
      desired_json TEXT NOT NULL,
      PRIMARY KEY (profile, field)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE TABLE fleet_state (
      key TEXT PRIMARY KEY NOT NULL,
      value TEXT NOT NULL
    ) WITHOUT ROWID
  `;
});
