// oxlint-disable effecttsgo/node-builtin-import -- `runMigrations` runs under callers that provide only SqlClient; requiring FileSystem and Path would reach all of them for three file operations.
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";

import * as Clock from "effect/Clock";
import * as Effect from "effect/Effect";
import * as Migrator from "effect/sql/Migrator";
import * as SqlClient from "effect/sql/SqlClient";

const COPY_INFIX = ".pre-migration-v";
/** A second name for the same copy: builds before v0.1.17 delete every other `COPY_INFIX` file. */
const KEPT_INFIX = ".upgrade-copy-v";

const copyNames = Effect.fn("PreMigrationBackup.copyNames")(function* (fromMigrationId: number) {
  const sql = yield* SqlClient.SqlClient;
  const databases = yield* sql<{ readonly name: string; readonly file: string }>`
    PRAGMA database_list
  `;
  const databasePath = databases.find((database) => database.name === "main")?.file ?? "";
  // An empty path is an in-memory or temporary database: nothing survives to restore.
  if (databasePath === "") return null;
  return {
    databasePath,
    copy: `${databasePath}${COPY_INFIX}${fromMigrationId}`,
    kept: `${databasePath}${KEPT_INFIX}${fromMigrationId}`,
  };
});

/** File work whose failure costs disk or a second name, never the copy itself. */
const attempt = (run: () => Promise<unknown>) =>
  Effect.promise(() =>
    run().then(
      () => true,
      () => false,
    ),
  );

/**
 * Copies the database beside itself as `<file>.pre-migration-v<id>` before migrations change it,
 * so a failed update can go back to the data the previous build wrote. Keeps only that copy,
 * under a second name too until `releaseBackup`. Failures are `MigrationError`s and node:fs does
 * the file work, so `runMigrations` keeps the error and requirement types its callers provide.
 */
export const backupBeforeMigrating = Effect.fn("PreMigrationBackup.backupBeforeMigrating")(
  function* (fromMigrationId: number) {
    const names = yield* copyNames(fromMigrationId);
    if (names === null) return;
    const { databasePath, copy, kept } = names;
    const partialPath = `${copy}.partial`;
    const backupFailed = (cause: unknown) =>
      new Migrator.MigrationError({
        kind: "Failed",
        message: `Could not back up the database to ${copy} before migrating it, so it was not migrated. Free some disk space or make its folder writable, then start again.`,
        cause,
      });
    const sql = yield* SqlClient.SqlClient;
    // VACUUM INTO writes a consistent copy, WAL included, but refuses an existing target.
    yield* Effect.tryPromise({
      try: () => NodeFSP.rm(partialPath, { force: true }),
      catch: backupFailed,
    });
    yield* sql`VACUUM INTO ${partialPath}`.pipe(Effect.mapError(backupFailed));
    yield* Effect.tryPromise({
      try: () => NodeFSP.rename(partialPath, copy),
      catch: backupFailed,
    });
    // Without hard links the copy keeps its one name, as before.
    yield* attempt(() => NodeFSP.rm(kept, { force: true }));
    yield* attempt(() => NodeFSP.link(copy, kept));
    yield* Effect.log("Backed up the database before migrating").pipe(
      Effect.annotateLogs({ path: copy, fromMigrationId }),
    );

    // Each update would otherwise leave another full copy; only the newest is needed.
    const directory = NodePath.dirname(databasePath);
    const base = NodePath.basename(databasePath);
    const keep = new Set([NodePath.basename(copy), NodePath.basename(kept)]);
    yield* Effect.tryPromise({ try: () => NodeFSP.readdir(directory), catch: backupFailed }).pipe(
      Effect.flatMap((files) =>
        Effect.forEach(
          files.filter(
            (name) =>
              (name.startsWith(`${base}${COPY_INFIX}`) ||
                name.startsWith(`${base}${KEPT_INFIX}`)) &&
              !keep.has(name),
          ),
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

/** Whether an interrupted upgrade's copy is still there, under either name; restores the first. */
export const reuseBackup = Effect.fn("PreMigrationBackup.reuseBackup")(function* (
  fromMigrationId: number,
) {
  const names = yield* copyNames(fromMigrationId);
  if (names === null) return false;
  yield* attempt(() => NodeFSP.link(names.kept, names.copy));
  // `noli update` offers only a copy at least as new as its own attempt.
  const now = yield* Clock.currentTimeMillis;
  return yield* attempt(() => NodeFSP.utimes(names.copy, now / 1000, now / 1000));
});

/** The upgrade finished: the copy keeps only its documented name. */
export const releaseBackup = Effect.fn("PreMigrationBackup.releaseBackup")(function* (
  fromMigrationId: number,
) {
  const names = yield* copyNames(fromMigrationId);
  if (names === null) return;
  yield* attempt(() => NodeFSP.link(names.kept, names.copy));
  yield* attempt(() => NodeFSP.rm(names.kept, { force: true }));
});
