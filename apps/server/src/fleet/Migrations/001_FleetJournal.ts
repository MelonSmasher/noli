import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  yield* sql`
    CREATE TABLE domain_grants (
      peer TEXT NOT NULL,
      domain TEXT NOT NULL,
      granted_ms INTEGER NOT NULL,
      revoked_ms INTEGER,
      PRIMARY KEY (peer, domain)
    ) WITHOUT ROWID
  `;
  // Keeps its rowid: pending work is ordered by arrival.
  yield* sql`
    CREATE TABLE ops (
      author TEXT NOT NULL,
      seq INTEGER NOT NULL CHECK (seq > 0),
      group_id TEXT NOT NULL,
      domain TEXT NOT NULL,
      key TEXT NOT NULL,
      payload_json TEXT NOT NULL,
      context_json TEXT NOT NULL,
      signature TEXT NOT NULL,
      received_ms INTEGER NOT NULL,
      PRIMARY KEY (author, seq)
    )
  `;
  yield* sql`CREATE INDEX ops_domain ON ops (domain, author, seq)`;
  yield* sql`
    CREATE TABLE heads (
      domain TEXT NOT NULL,
      author TEXT NOT NULL,
      max_seq INTEGER NOT NULL,
      PRIMARY KEY (domain, author)
    ) WITHOUT ROWID
  `;
  yield* sql`CREATE INDEX heads_author ON heads (author, max_seq)`;
  yield* sql`
    CREATE TABLE pending (
      domain TEXT NOT NULL,
      author TEXT NOT NULL,
      seq INTEGER NOT NULL,
      op_rowid INTEGER NOT NULL,
      PRIMARY KEY (domain, author, seq)
    ) WITHOUT ROWID
  `;
  yield* sql`CREATE INDEX pending_order ON pending (domain, op_rowid)`;
  yield* sql`
    CREATE TABLE applied (
      domain TEXT NOT NULL,
      author TEXT NOT NULL,
      seq INTEGER NOT NULL,
      PRIMARY KEY (domain, author, seq),
      FOREIGN KEY (author, seq) REFERENCES ops (author, seq)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE TABLE policy_heads (
      profile TEXT NOT NULL,
      key TEXT NOT NULL,
      author TEXT NOT NULL,
      seq INTEGER NOT NULL,
      PRIMARY KEY (profile, key, author, seq),
      FOREIGN KEY (author, seq) REFERENCES ops (author, seq)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE TABLE peer_frontier (
      peer TEXT NOT NULL,
      domain TEXT NOT NULL,
      author TEXT NOT NULL,
      max_seq INTEGER NOT NULL CHECK (max_seq > 0),
      PRIMARY KEY (peer, domain, author)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE TABLE peer_domains (
      peer TEXT NOT NULL,
      domain TEXT NOT NULL,
      authors_json TEXT NOT NULL,
      PRIMARY KEY (peer, domain)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE TABLE rejected (
      peer TEXT NOT NULL,
      domain TEXT NOT NULL,
      author TEXT NOT NULL,
      seq INTEGER NOT NULL,
      received_ms INTEGER NOT NULL,
      PRIMARY KEY (peer, domain, author, seq)
    ) WITHOUT ROWID
  `;
  // Local-only policy values: they layer over replicated heads and never enter the journal.
  yield* sql`
    CREATE TABLE machine_fields (
      profile TEXT NOT NULL,
      field TEXT NOT NULL,
      desired_json TEXT NOT NULL,
      updated_ms INTEGER NOT NULL,
      PRIMARY KEY (profile, field)
    ) WITHOUT ROWID
  `;
  yield* sql`
    CREATE TRIGGER ops_insert AFTER INSERT ON ops BEGIN
      INSERT INTO heads (domain, author, max_seq) VALUES (NEW.domain, NEW.author, NEW.seq)
        ON CONFLICT (domain, author) DO UPDATE SET max_seq = excluded.max_seq
        WHERE excluded.max_seq > max_seq;
      INSERT INTO pending (domain, author, seq, op_rowid)
        SELECT NEW.domain, NEW.author, NEW.seq, NEW.rowid
        WHERE NOT EXISTS (
          SELECT 1 FROM applied WHERE domain = NEW.domain AND author = NEW.author AND seq = NEW.seq
        );
    END
  `;
  yield* sql`
    CREATE TRIGGER applied_insert AFTER INSERT ON applied BEGIN
      DELETE FROM pending WHERE domain = NEW.domain AND author = NEW.author AND seq = NEW.seq;
    END
  `;
  yield* sql`
    CREATE TRIGGER ops_delete AFTER DELETE ON ops BEGIN
      DELETE FROM pending WHERE domain = OLD.domain AND author = OLD.author AND seq = OLD.seq;
    END
  `;
});
