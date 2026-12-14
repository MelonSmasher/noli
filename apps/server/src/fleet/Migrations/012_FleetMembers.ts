import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Each author's latest `fleet.members` statement: the machines it shares each domain with. A
  // projection of the journal, so a statement stays here after its author stops being accepted;
  // the closure reads only the statements of authors it accepts.
  yield* sql`
    CREATE TABLE member_statements (
      author TEXT PRIMARY KEY,
      seq INTEGER NOT NULL,
      statement_json TEXT NOT NULL,
      FOREIGN KEY (author, seq) REFERENCES ops (author, seq)
    ) WITHOUT ROWID
  `;
});
