import {
  DATABASE_MIGRATIONS_FINISHED_MESSAGE,
  DATABASE_MIGRATIONS_STARTED_MESSAGE,
} from "@noli/shared/databaseMigrationLog";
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
import { backupBeforeMigrating } from "./PreMigrationBackup.ts";
import { reconciledV2PreviewHistory } from "./reconcileV2PreviewMigration.ts";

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

const pendingWork = Effect.fn("NoliMigrations.pendingWork")(function* () {
  const recorded = yield* recordedIn("effect_sql_migrations");
  const adopt = recorded.some(isLegacyRow);
  const adoptedId = Math.max(
    0,
    ...recorded.filter(isLegacyRow).map(({ id }) => id - LEGACY_ID_OFFSET),
    ...(yield* recordedIn(LEDGER)).map(({ id }) => id),
  );
  return { recorded, adopt, noli: adoptedId < latestNoliMigrationId };
});

/** Whether `runMigrations` would write, in either ledger. */
export const hasPendingMigrations = Effect.fn("NoliMigrations.hasPendingMigrations")(function* () {
  const { adopt, noli } = yield* pendingWork();
  return adopt || noli || (yield* Migrations.hasPendingMigrations());
});

/** Upstream's migrations, then Noli's, behind one backup. A bounded run stops at upstream's. */
export const runMigrations = Effect.fn("NoliMigrations.runMigrations")(function* (
  options: Migrations.RunMigrationsOptions = {},
) {
  const { recorded, adopt, noli } = yield* pendingWork();
  const through = options.toMigrationInclusive;
  const upstreamRows = recorded.filter((row) => !isLegacyRow(row));
  const latestUpstreamId = Math.max(0, ...upstreamRows.map(({ id }) => id));
  const upstreamPending = Migrations.migrationManifest.some(
    ([id]) => id > latestUpstreamId && (through === undefined || id <= through),
  );
  const noliPending = noli && through === undefined;

  const history = reconciledV2PreviewHistory(upstreamRows);
  // Upstream's run rejects this history below; a backup would only replace a useful older one.
  const refused = history === null || Migrations.skippedV2Migrations(history, through).length > 0;
  if (!refused && recorded.length > 0 && (adopt || upstreamPending || noliPending)) {
    // The desktop waits past its readiness budget from this line to the finished one.
    yield* Effect.log(DATABASE_MIGRATIONS_STARTED_MESSAGE);
    yield* backupBeforeMigrating(Math.max(...recorded.map(({ id }) => id)));
  }
  if (!refused && adopt) yield* adoptLegacyRows();

  const upstream = yield* Migrations.runMigrations(options);
  if (!noliPending) {
    if (adopt) yield* Effect.log(DATABASE_MIGRATIONS_FINISHED_MESSAGE);
    return upstream;
  }
  yield* Effect.log(DATABASE_MIGRATIONS_STARTED_MESSAGE);
  const executed = yield* runNoli({ loader: noliLoader, table: LEDGER });
  yield* Effect.log(DATABASE_MIGRATIONS_FINISHED_MESSAGE).pipe(
    Effect.annotateLogs({ migrations: executed.map(([id, name]) => `noli:${id}_${name}`) }),
  );
  return [...upstream, ...executed];
});
