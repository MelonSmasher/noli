import {
  DATABASE_MIGRATIONS_FINISHED_MESSAGE,
  DATABASE_MIGRATIONS_STARTED_MESSAGE,
} from "@noli/shared/databaseMigrationLog";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as Migrator from "effect/sql/Migrator";
import * as SqlClient from "effect/sql/SqlClient";

import * as Migrations from "./Migrations.ts";
import Migration0001 from "./NoliMigrations/001_UsageSettlementQueue.ts";
import Migration0002 from "./NoliMigrations/002_DockerResources.ts";
import Migration0003 from "./NoliMigrations/003_DockerApprovalRequests.ts";
import Migration0004 from "./NoliMigrations/004_DockerAccess.ts";
import Migration0005 from "./NoliMigrations/005_DockerLifecycle.ts";
import Migration0006 from "./NoliMigrations/006_DockerImageIntermediates.ts";
import Migration0007 from "./NoliMigrations/007_DockerHelpers.ts";
import { backupBeforeMigrating, releaseBackup, reuseBackup } from "./PreMigrationBackup.ts";

/**
 * Noli's own migrations of the server database, numbered apart from upstream's `Migrations.ts` in
 * their own `noli_migrations` ledger, so an upstream release can never take a number Noli used.
 * They run after upstream's and may build on its tables.
 */
const noliMigrationEntries = [
  [1, "UsageSettlementQueue", Migration0001],
  [2, "DockerResources", Migration0002],
  [3, "DockerApprovalRequests", Migration0003],
  [4, "DockerAccess", Migration0004],
  [5, "DockerLifecycle", Migration0005],
  [6, "DockerImageIntermediates", Migration0006],
  [7, "DockerHelpers", Migration0007],
] as const;

export const noliMigrationManifest = noliMigrationEntries.map(([id, name]) => [id, name] as const);

const LEDGER = "noli_migrations";
const latestNoliMigrationId = Math.max(...noliMigrationManifest.map(([id]) => id));

/**
 * Builds before the split recorded the first seven in upstream's ledger as 136 to 142, numbers
 * upstream v0.1.17 uses for other migrations. Closed: a new migration never joins this list.
 */
const LEGACY_ID_OFFSET = 135;
const LEGACY_ROWS = noliMigrationManifest
  .slice(0, 7)
  .map(([id, name]) => ({ id: id + LEGACY_ID_OFFSET, name }));

type MigrationRow = { readonly id: number; readonly name: string };

const isLegacyRow = (row: MigrationRow) =>
  LEGACY_ROWS.some((legacy) => legacy.id === row.id && legacy.name === row.name);

const recordedIn = Effect.fn("NoliMigrations.recordedIn")(function* (table: string) {
  const sql = yield* SqlClient.SqlClient;
  const tables = yield* sql`
    SELECT name FROM sqlite_master WHERE type = 'table' AND name = ${table}
  `;
  if (tables.length === 0) return [];
  return yield* sql<MigrationRow>`
    SELECT migration_id AS id, name FROM ${sql(table)} ORDER BY migration_id
  `;
});

const runNoli = Migrator.make({});
const noliLoader = Migrator.fromRecord(
  Object.fromEntries(
    noliMigrationEntries.map(([id, name, migration]) => [`${id}_${name}`, migration]),
  ),
);

/** Moves the rows an earlier build left in upstream's ledger, before upstream's checks read it. */
const adoptLegacyRows = Effect.fn("NoliMigrations.adoptLegacyRows")(function* () {
  const sql = yield* SqlClient.SqlClient;
  yield* sql.withTransaction(
    Effect.gen(function* () {
      // An empty run only creates the ledger.
      yield* runNoli({ loader: Migrator.fromRecord({}), table: LEDGER });
      for (const { id, name } of LEGACY_ROWS) {
        yield* sql`
          INSERT INTO ${sql(LEDGER)} (migration_id, created_at, name)
          SELECT migration_id - ${LEGACY_ID_OFFSET}, created_at, name FROM effect_sql_migrations
          WHERE migration_id = ${id} AND name = ${name}
        `;
        yield* sql`
          DELETE FROM effect_sql_migrations WHERE migration_id = ${id} AND name = ${name}
        `;
      }
    }),
  );
});

/**
 * An upgrade that has begun: the copy it took, both ledgers as they were then, and where it ends.
 * It lives in the database, so restoring the copy, which predates it, removes it.
 */
const RECORD = "noli_upgrade";
interface UpgradeRecord {
  readonly fromUpstream: number;
  readonly fromNoli: number;
  readonly toUpstream: number;
  readonly toNoli: number;
}

const readRecord = Effect.fn("NoliMigrations.readRecord")(function* () {
  const sql = yield* SqlClient.SqlClient;
  const tables = yield* sql`
    SELECT name FROM sqlite_master WHERE type = 'table' AND name = ${RECORD}
  `;
  if (tables.length === 0) return undefined;
  const [record] = yield* sql<UpgradeRecord>`
    SELECT from_upstream AS fromUpstream, from_noli AS fromNoli,
      to_upstream AS toUpstream, to_noli AS toNoli
    FROM ${sql(RECORD)}
  `;
  return record;
});

const writeRecord = Effect.fn("NoliMigrations.writeRecord")(function* (record: UpgradeRecord) {
  const sql = yield* SqlClient.SqlClient;
  yield* sql.withTransaction(
    Effect.gen(function* () {
      yield* sql`DROP TABLE IF EXISTS ${sql(RECORD)}`;
      yield* sql`
        CREATE TABLE ${sql(RECORD)} (
          from_upstream INTEGER NOT NULL,
          from_noli INTEGER NOT NULL,
          to_upstream INTEGER NOT NULL,
          to_noli INTEGER NOT NULL
        )
      `;
      yield* sql`
        INSERT INTO ${sql(RECORD)} (from_upstream, from_noli, to_upstream, to_noli)
        VALUES (${record.fromUpstream}, ${record.fromNoli}, ${record.toUpstream}, ${record.toNoli})
      `;
    }),
  );
});

const clearRecord = Effect.fn("NoliMigrations.clearRecord")(function* (record: UpgradeRecord) {
  const sql = yield* SqlClient.SqlClient;
  yield* releaseBackup(record.fromUpstream);
  yield* sql`DROP TABLE IF EXISTS ${sql(RECORD)}`;
});

const highest = (rows: ReadonlyArray<MigrationRow>) => Math.max(0, ...rows.map(({ id }) => id));

/**
 * Upstream's check of the recorded history, before anything is written, with the rows an earlier
 * Noli build left there set aside. Upstream's own `runMigrations` keeps refusing them, so only
 * `runMigrations` below, which moves them first, may call it.
 */
export const checkMigrations = Effect.fn("NoliMigrations.checkMigrations")(function* (
  throughId?: number,
) {
  const recorded = yield* recordedIn("effect_sql_migrations");
  if (!recorded.some(isLegacyRow)) return yield* Migrations.checkMigrations(throughId);
  const result = Migrations.checkMigrationHistory(
    recorded.filter((row) => !isLegacyRow(row)),
    throughId,
  );
  if (result.reason !== undefined) {
    return yield* new Migrator.MigrationError({ kind: "BadState", message: result.reason });
  }
  return { latest: result.latest, preview: result.preview };
});

/** `checkMigrations` on a file nothing has opened yet, without closing a writer over its WAL. */
export const checkDatabaseFile = Effect.fn("NoliMigrations.checkDatabaseFile")(function* (
  filename: string,
  options?: {
    readonly writerWorker?: boolean;
    readonly sqliteClientLayer?: typeof NodeSqliteClient.layer;
  },
) {
  const clientLayer = options?.sqliteClientLayer ?? NodeSqliteClient.layer;
  yield* checkMigrations().pipe(
    Effect.provide(
      clientLayer({
        ...(options?.writerWorker === undefined ? {} : { writerWorker: options.writerWorker }),
        filename,
        readonly: true,
      }),
    ),
  );
});

/** What a run up to `through` has left to do. Refuses a history upstream refuses. */
const pendingWork = Effect.fn("NoliMigrations.pendingWork")(function* (through?: number) {
  const { latest, preview } = yield* checkMigrations(through);
  const recorded = yield* recordedIn("effect_sql_migrations");
  const noliId = highest(yield* recordedIn(LEDGER));
  const adopt = recorded.some(isLegacyRow);
  const adoptedId = Math.max(noliId, highest(recorded.filter(isLegacyRow)) - LEGACY_ID_OFFSET);
  const toUpstream = through ?? Migrations.BUILD_MIGRATION_HEAD;
  return {
    recorded,
    noliId,
    adopt,
    toUpstream,
    upstream: preview || latest < toUpstream,
    noli: through === undefined && adoptedId < latestNoliMigrationId,
    record: yield* readRecord(),
  };
});

/** Whether `runMigrations` would write. Only reads, and refuses a history upstream refuses. */
export const hasPendingMigrations = Effect.fn("NoliMigrations.hasPendingMigrations")(function* () {
  const { adopt, upstream, noli, record } = yield* pendingWork();
  return adopt || upstream || noli || record !== undefined;
});

/** Upstream's migrations, then Noli's, behind one copy. A bounded run stops at upstream's. */
export const runMigrations = Effect.fn("NoliMigrations.runMigrations")(function* (
  options: Migrations.RunMigrationsOptions = {},
) {
  const work = yield* pendingWork(options.toMigrationInclusive);
  const { recorded, noliId, adopt, toUpstream, noli, record } = work;
  const fromUpstream = highest(recorded);
  const pending = adopt || work.upstream || noli;
  const finished =
    record !== undefined && !adopt && fromUpstream >= record.toUpstream && noliId >= record.toNoli;
  if (record !== undefined && (finished || !pending)) yield* clearRecord(record);
  if (!pending) return [];

  // A new database has nothing to lose.
  if (recorded.length > 0) {
    // The desktop waits past its readiness budget from this line to the finished one.
    yield* Effect.log(DATABASE_MIGRATIONS_STARTED_MESSAGE);
    // Migrations commit one at a time. A copy taken now, halfway through an interrupted upgrade,
    // would replace the only one the previous build can open. An unchanged database is copied
    // again: that build may have worked in it since.
    const interrupted =
      record !== undefined &&
      !finished &&
      (fromUpstream !== record.fromUpstream || noliId !== record.fromNoli) &&
      (yield* reuseBackup(record.fromUpstream));
    if (!interrupted) yield* backupBeforeMigrating(fromUpstream);
    yield* writeRecord({
      fromUpstream: interrupted ? record.fromUpstream : fromUpstream,
      fromNoli: interrupted ? record.fromNoli : noliId,
      toUpstream,
      toNoli: options.toMigrationInclusive === undefined ? latestNoliMigrationId : noliId,
    });
  }
  if (adopt) yield* adoptLegacyRows();

  const executed = [...(yield* Migrations.runMigrations(options))];
  if (noli) {
    yield* Effect.log(DATABASE_MIGRATIONS_STARTED_MESSAGE);
    executed.push(...(yield* runNoli({ loader: noliLoader, table: LEDGER })));
  }
  const begun = yield* readRecord();
  if (begun !== undefined) yield* clearRecord(begun);
  if (noli || adopt) {
    yield* Effect.log(DATABASE_MIGRATIONS_FINISHED_MESSAGE).pipe(
      Effect.annotateLogs({ migrations: executed.map(([id, name]) => `${id}_${name}`) }),
    );
  }
  return executed;
});
