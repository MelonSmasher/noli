import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Live thread references, per machine pair and never replicated. `issued` rows are grants this
  // machine made as the source; the others were imported as the destination. Rows are immutable
  // apart from their flags, and revocation is final.
  yield* sql`
    CREATE TABLE thread_references (
      reference_id TEXT NOT NULL,
      issued INTEGER NOT NULL,
      grant_json TEXT NOT NULL,
      controller_id TEXT NOT NULL,
      expires_at_ms INTEGER NOT NULL,
      stored_at_ms INTEGER NOT NULL,
      activated INTEGER NOT NULL DEFAULT 0,
      revoked INTEGER NOT NULL DEFAULT 0,
      confirmed_source INTEGER NOT NULL DEFAULT 0,
      message_id TEXT,
      PRIMARY KEY (reference_id, issued)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE INDEX thread_references_controller
    ON thread_references (controller_id) WHERE issued = 1 AND revoked = 0
  `;
  // Pending and unconfirmed rows: the cap, the maintenance pass and its idle check read only these.
  yield* sql`
    CREATE INDEX thread_references_open
    ON thread_references (issued, activated, expires_at_ms)
    WHERE revoked = 0 AND (activated = 0 OR confirmed_source = 0)
  `;
});
