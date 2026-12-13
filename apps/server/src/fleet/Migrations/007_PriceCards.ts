import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Insert-only: a cost pinned to a card id must keep resolving to the rates it was priced with.
  // Rates are USD per million tokens; NULL is an unknown rate, never zero.
  yield* sql`
    CREATE TABLE price_cards (
      card_id TEXT PRIMARY KEY NOT NULL,
      model TEXT NOT NULL,
      source TEXT NOT NULL CHECK (source IN ('feed', 'user')),
      input REAL,
      output REAL,
      cache_read REAL,
      cache_write REAL
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE TABLE price_versions (
      version_id INTEGER PRIMARY KEY,
      model TEXT NOT NULL,
      card_id TEXT NOT NULL REFERENCES price_cards (card_id),
      source TEXT NOT NULL CHECK (source IN ('feed', 'user')),
      effective_from_ms INTEGER NOT NULL,
      created_at_ms INTEGER NOT NULL
    )
  `;
  yield* sql`CREATE INDEX price_versions_model ON price_versions (model, effective_from_ms)`;
});
