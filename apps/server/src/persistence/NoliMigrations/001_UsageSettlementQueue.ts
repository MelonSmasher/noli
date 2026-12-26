import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Usage facts waiting to be settled into the fleet database's ledger, written in the same
  // transaction as the event they come from. `seq` orders one thread's facts; the fleet database
  // keeps the last one it applied, so a delivery replayed after a crash is a no-op. An
  // `unaccounted` fact is one whose detail was given up; it settles as a gap in the thread's totals.
  yield* sql`
    CREATE TABLE usage_settlement_queue (
      thread_id TEXT NOT NULL,
      seq INTEGER NOT NULL,
      kind TEXT NOT NULL CHECK (kind IN ('turn', 'late_usage', 'unaccounted', 'thread_deleted')),
      provider_turn_id TEXT,
      queued_at_ms INTEGER NOT NULL,
      deadline_ms INTEGER NOT NULL,
      attempts INTEGER NOT NULL DEFAULT 0,
      payload_json TEXT,
      PRIMARY KEY (thread_id, seq)
    ) WITHOUT ROWID
  `;
  yield* sql`CREATE INDEX usage_settlement_queue_deadline ON usage_settlement_queue (deadline_ms)`;
  // The backlog bound trims waiting turns, oldest first, while the ledger is down.
  yield* sql`
    CREATE INDEX usage_settlement_queue_turns_queued ON usage_settlement_queue (queued_at_ms)
    WHERE kind = 'turn'
  `;
  // A thread's waiting gaps, which the bound merges, found without walking its other facts.
  yield* sql`
    CREATE INDEX usage_settlement_queue_gaps ON usage_settlement_queue (thread_id, seq)
    WHERE kind = 'unaccounted'
  `;
  // A thread's waiting turns and gaps, which its provisional cost reads on every refresh,
  // without walking the late reports beside them.
  yield* sql`
    CREATE INDEX usage_settlement_queue_pending ON usage_settlement_queue (thread_id, seq)
    WHERE kind IN ('turn', 'unaccounted')
  `;
  // How many waiting turns keep their detail, kept by triggers in each write's own transaction,
  // so the bound reads one row instead of counting the backlog on every wake.
  yield* sql`
    CREATE TABLE usage_settlement_detail (
      id INTEGER PRIMARY KEY CHECK (id = 1),
      turns INTEGER NOT NULL
    )
  `;
  yield* sql`INSERT INTO usage_settlement_detail (id, turns) VALUES (1, 0)`;
  yield* sql`
    CREATE TRIGGER usage_settlement_detail_insert AFTER INSERT ON usage_settlement_queue
    WHEN NEW.kind = 'turn'
    BEGIN UPDATE usage_settlement_detail SET turns = turns + 1 WHERE id = 1; END
  `;
  yield* sql`
    CREATE TRIGGER usage_settlement_detail_delete AFTER DELETE ON usage_settlement_queue
    WHEN OLD.kind = 'turn'
    BEGIN UPDATE usage_settlement_detail SET turns = turns - 1 WHERE id = 1; END
  `;
  yield* sql`
    CREATE TRIGGER usage_settlement_detail_update AFTER UPDATE OF kind ON usage_settlement_queue
    WHEN (OLD.kind = 'turn') <> (NEW.kind = 'turn')
    BEGIN
      UPDATE usage_settlement_detail
      SET turns = turns + CASE WHEN NEW.kind = 'turn' THEN 1 ELSE -1 END
      WHERE id = 1;
    END
  `;
  // The projection finds a turn's waiting fact when the turn reports again.
  yield* sql`
    CREATE INDEX usage_settlement_queue_turn ON usage_settlement_queue (provider_turn_id)
    WHERE provider_turn_id IS NOT NULL
  `;
  // Outlives its queue rows, so a thread's sequence never restarts while its watermark is kept.
  yield* sql`
    CREATE TABLE usage_settlement_sequences (
      thread_id TEXT PRIMARY KEY NOT NULL,
      last_seq INTEGER NOT NULL
    ) WITHOUT ROWID
  `;
});
