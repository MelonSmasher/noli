// oxlint-disable effecttsgo/node-builtin-import -- `runMigrations` runs under callers that provide only SqlClient; requiring FileSystem and Path would reach all of them for three file operations.
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";

import * as Effect from "effect/Effect";
import * as Migrator from "effect/sql/Migrator";
import * as SqlClient from "effect/sql/SqlClient";

const backupInfix = ".pre-migration-v";

/**
 * Copies the database beside itself as `<file>.pre-migration-v<id>` before migrations change it,
 * so a failed update can go back to the data the previous build wrote. Keeps only that copy.
 * Failures are `MigrationError`s and node:fs does the file work, so `runMigrations` keeps the
 * error and requirement types its many callers already provide.
 */
export const backupBeforeMigrating = Effect.fn("PreMigrationBackup.backupBeforeMigrating")(
  function* (fromMigrationId: number) {
    const sql = yield* SqlClient.SqlClient;
    const databases = yield* sql<{ readonly name: string; readonly file: string }>`
      PRAGMA database_list
    `;
    const databasePath = databases.find((database) => database.name === "main")?.file ?? "";
    // An empty path is an in-memory or temporary database: nothing survives to restore.
    if (databasePath === "") return;

    const backupPath = `${databasePath}${backupInfix}${fromMigrationId}`;
    const partialPath = `${backupPath}.partial`;
    const backupFailed = (cause: unknown) =>
      new Migrator.MigrationError({
        kind: "Failed",
        message: `Could not back up the database to ${backupPath} before migrating it, so it was not migrated. Free some disk space or make its folder writable, then start again.`,
        cause,
      });
    // VACUUM INTO writes a consistent copy, WAL included, but refuses an existing target.
    yield* Effect.tryPromise({
      try: () => NodeFSP.rm(partialPath, { force: true }),
      catch: backupFailed,
    });
    yield* sql`VACUUM INTO ${partialPath}`.pipe(Effect.mapError(backupFailed));
    yield* Effect.tryPromise({
      try: () => NodeFSP.rename(partialPath, backupPath),
      catch: backupFailed,
    });
    yield* Effect.log("Backed up the database before migrating").pipe(
      Effect.annotateLogs({ path: backupPath, fromMigrationId }),
    );

    // Each update would otherwise leave another full copy; only the newest is needed.
    const directory = NodePath.dirname(databasePath);
    const prefix = `${NodePath.basename(databasePath)}${backupInfix}`;
    const keep = NodePath.basename(backupPath);
    yield* Effect.tryPromise({ try: () => NodeFSP.readdir(directory), catch: backupFailed }).pipe(
      Effect.flatMap((names) =>
        Effect.forEach(
          names.filter((name) => name.startsWith(prefix) && name !== keep),
          (name) =>
            Effect.tryPromise({
              try: () => NodeFSP.rm(NodePath.join(directory, name), { force: true }),
              catch: backupFailed,
            }),
          { concurrency: "unbounded", discard: true },
        ),
      ),
      // The new backup is in place; an old copy left behind costs disk, not data.
      Effect.catch(() =>
        Effect.logWarning("Could not remove older pre-migration backups").pipe(
          Effect.annotateLogs({ directory }),
        ),
      ),
    );
  },
);
