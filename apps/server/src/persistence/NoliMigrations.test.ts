import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as SqlClient from "effect/sql/SqlClient";

import * as Migrations from "./Migrations.ts";
import { hasPendingMigrations, noliMigrationManifest, runMigrations } from "./NoliMigrations.ts";

const ledger = Effect.fn("ledger")(function* (table: string) {
  const sql = yield* SqlClient.SqlClient;
  const rows = yield* sql<{ readonly migration_id: number; readonly name: string }>`
    SELECT migration_id, name FROM ${sql(table)} ORDER BY migration_id
  `;
  return rows.map((row) => [row.migration_id, row.name] as const);
});

/** Rewrites a current database's ledgers as a build before the split left them. */
const recordAsLegacy = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  yield* sql`
    INSERT INTO effect_sql_migrations (migration_id, created_at, name)
    SELECT migration_id + 135, '2026-12-19 00:00:00', name FROM noli_migrations
    WHERE migration_id <= 7
  `;
  yield* sql`DROP TABLE noli_migrations`;
});

it.layer(NodeServices.layer)("NoliMigrations", (it) => {
  it.effect("moves rows recorded in upstream's ledger, keeping their tables and one backup", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const userdata = yield* fs.makeTempDirectoryScoped({ prefix: "noli-migrations-" });
      yield* Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient;
        assert.deepStrictEqual(yield* runMigrations(), [
          ...Migrations.migrationManifest,
          ...noliMigrationManifest,
        ]);
        yield* recordAsLegacy;
        yield* sql`INSERT INTO docker_helper_images (engine_id, image_id) VALUES ('engine', 'image')`;

        assert.isTrue(yield* hasPendingMigrations());
        assert.deepStrictEqual(yield* runMigrations(), []);

        assert.deepStrictEqual(
          yield* ledger("effect_sql_migrations"),
          Migrations.migrationManifest,
        );
        assert.deepStrictEqual(yield* ledger("noli_migrations"), noliMigrationManifest);
        assert.lengthOf(yield* sql`SELECT * FROM docker_helper_images`, 1);
        assert.lengthOf(
          yield* sql`SELECT * FROM noli_migrations WHERE created_at = '2026-12-19 00:00:00'`,
          7,
        );
        assert.deepStrictEqual(
          (yield* fs.readDirectory(userdata)).filter((name) => name.includes(".pre-migration-")),
          ["statev2.sqlite.pre-migration-v142"],
        );

        // A current database is only read.
        yield* sql`PRAGMA query_only = ON`;
        assert.isFalse(yield* hasPendingMigrations());
        assert.deepStrictEqual(yield* runMigrations(), []);
      }).pipe(
        Effect.provide(NodeSqliteClient.layer({ filename: path.join(userdata, "statev2.sqlite") })),
      );
    }),
  );

  it.effect("runs only what an earlier build had not, and leaves upstream's own 136 alone", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      yield* Migrations.runMigrations();
      const { default: usageSettlementQueue } = yield* Effect.promise(
        () => import("./NoliMigrations/001_UsageSettlementQueue.ts"),
      );
      yield* usageSettlementQueue;
      yield* sql`
        INSERT INTO effect_sql_migrations (migration_id, name) VALUES (136, 'UsageSettlementQueue')
      `;
      assert.deepStrictEqual(yield* runMigrations(), noliMigrationManifest.slice(1));

      yield* sql`
        INSERT INTO effect_sql_migrations (migration_id, name) VALUES (136, 'UpstreamsOwn')
      `;
      yield* runMigrations();
      assert.deepStrictEqual((yield* ledger("effect_sql_migrations")).at(-1), [
        136,
        "UpstreamsOwn",
      ]);
      assert.deepStrictEqual(yield* ledger("noli_migrations"), noliMigrationManifest);
    }).pipe(Effect.provide(NodeSqliteClient.layer({ filename: ":memory:" }))),
  );

  it.effect("registers every migration file", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const files = (yield* fs.readDirectory(path.join(import.meta.dirname, "NoliMigrations")))
        .flatMap((name) => {
          const match = /^(\d+)_(\w+)\.ts$/.exec(name);
          return match ? [[Number(match[1]), match[2]] as const] : [];
        })
        .toSorted(([a], [b]) => a - b);
      assert.deepStrictEqual(files, noliMigrationManifest);
    }),
  );
});
