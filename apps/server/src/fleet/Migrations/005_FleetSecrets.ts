import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // What `fleet.secrets` resolves to, rewritten in the transaction that applies an operation.
  yield* sql`
    CREATE TABLE secret_keys (
      group_id TEXT NOT NULL,
      author TEXT NOT NULL,
      public_key TEXT NOT NULL,
      PRIMARY KEY (group_id, author)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE TABLE secret_leases (
      group_id TEXT NOT NULL,
      account_id TEXT NOT NULL,
      lease_json TEXT NOT NULL,
      PRIMARY KEY (group_id, account_id)
    ) WITHOUT ROWID
  `;
  // The newest envelope per account; `installed` once this machine has acted on it.
  yield* sql`
    CREATE TABLE secret_heads (
      group_id TEXT NOT NULL,
      account_id TEXT NOT NULL,
      author TEXT NOT NULL,
      seq INTEGER NOT NULL,
      envelope_json TEXT NOT NULL,
      installed INTEGER NOT NULL DEFAULT 0,
      PRIMARY KEY (group_id, account_id)
    ) WITHOUT ROWID
  `;
  yield* sql`CREATE INDEX secret_heads_pending ON secret_heads (group_id) WHERE installed = 0`;
  // A durable deletion barrier; a later envelope passes it only after its author re-enabled it.
  yield* sql`
    CREATE TABLE secret_withdrawals (
      group_id TEXT NOT NULL,
      account_id TEXT NOT NULL,
      epoch INTEGER NOT NULL,
      sequence INTEGER NOT NULL,
      retain_local INTEGER NOT NULL,
      author TEXT NOT NULL,
      seq INTEGER NOT NULL,
      installed INTEGER NOT NULL DEFAULT 0,
      PRIMARY KEY (group_id, account_id)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE INDEX secret_withdrawals_pending ON secret_withdrawals (group_id) WHERE installed = 0
  `;
  yield* sql`
    CREATE TABLE secret_reenabled (
      group_id TEXT NOT NULL,
      account_id TEXT NOT NULL,
      withdrawal_author TEXT NOT NULL,
      withdrawal_seq INTEGER NOT NULL,
      author TEXT NOT NULL,
      seq INTEGER NOT NULL,
      PRIMARY KEY (group_id, account_id)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE TABLE secret_status (
      group_id TEXT NOT NULL,
      account_id TEXT NOT NULL,
      epoch INTEGER NOT NULL,
      holder TEXT NOT NULL,
      sequence INTEGER NOT NULL,
      handled INTEGER NOT NULL DEFAULT 0,
      PRIMARY KEY (group_id, account_id)
    ) WITHOUT ROWID
  `;
  yield* sql`CREATE INDEX secret_status_pending ON secret_status (group_id) WHERE handled = 0`;
  // Each signer's latest veto or grant per recipient.
  yield* sql`
    CREATE TABLE secret_grants (
      group_id TEXT NOT NULL,
      subject TEXT NOT NULL,
      author TEXT NOT NULL,
      seq INTEGER NOT NULL,
      granted INTEGER NOT NULL,
      PRIMARY KEY (group_id, subject, author)
    ) WITHOUT ROWID
  `;
  // Local only: the credentials this machine stored in its vault from a received envelope.
  yield* sql`
    CREATE TABLE secret_received (
      account_id TEXT PRIMARY KEY NOT NULL,
      namespace TEXT NOT NULL,
      author TEXT NOT NULL,
      seq INTEGER NOT NULL
    ) WITHOUT ROWID
  `;
});
