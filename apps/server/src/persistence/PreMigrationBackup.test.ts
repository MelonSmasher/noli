import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as SqlClient from "effect/sql/SqlClient";

import { runMigrations } from "./NoliMigrations.ts";

const latestMigrationId = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const [row] = yield* sql<{ readonly id: number }>`
    SELECT MAX(migration_id) AS id FROM effect_sql_migrations
  `;
  return row?.id;
});

it.layer(NodeServices.layer)("PreMigrationBackup", (it) => {
  it.effect("keeps a copy of the newest pre-migration database beside it", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const userdata = yield* fs.makeTempDirectoryScoped({ prefix: "noli-pre-migration-" });
      const dbPath = path.join(userdata, "statev2.sqlite");
      const database = NodeSqliteClient.layer({ filename: dbPath });
      const backups = fs
        .readDirectory(userdata)
        .pipe(
          Effect.map((names) => names.filter((name) => name.includes(".pre-migration-")).sort()),
        );

      // A fresh database has nothing to lose.
      yield* runMigrations({ toMigrationInclusive: 81 }).pipe(Effect.provide(database));
      assert.deepStrictEqual(yield* backups, []);

      yield* runMigrations({ toMigrationInclusive: 100 }).pipe(Effect.provide(database));
      assert.deepStrictEqual(yield* backups, ["statev2.sqlite.pre-migration-v81"]);
      assert.strictEqual(
        yield* latestMigrationId.pipe(
          Effect.provide(
            NodeSqliteClient.layer({
              filename: path.join(userdata, "statev2.sqlite.pre-migration-v81"),
              readonly: true,
            }),
          ),
        ),
        81,
      );

      yield* runMigrations().pipe(Effect.provide(database));
      assert.deepStrictEqual(yield* backups, ["statev2.sqlite.pre-migration-v100"]);

      // Nothing pending: no copy is written.
      yield* fs.remove(path.join(userdata, "statev2.sqlite.pre-migration-v100"));
      yield* runMigrations().pipe(Effect.provide(database));
      assert.deepStrictEqual(yield* backups, []);
    }),
  );
});
