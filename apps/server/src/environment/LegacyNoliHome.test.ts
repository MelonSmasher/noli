import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { ensureNotLegacyNoliHome, LegacyNoliHomeError } from "./LegacyNoliHome.ts";

it.effect("refuses a Noli 0.1.x home without creating anything, and allows any other", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const root = yield* fs.makeTempDirectoryScoped({ prefix: "noli-legacy-home-" });

    const refusedMarker = Effect.fn(function* (home: string) {
      const before = (yield* fs.readDirectory(home, { recursive: true })).toSorted();
      const error = yield* Effect.flip(ensureNotLegacyNoliHome(home));
      assert.deepStrictEqual(
        (yield* fs.readDirectory(home, { recursive: true })).toSorted(),
        before,
      );
      assert.instanceOf(error, LegacyNoliHomeError);
      assert.include(error.message, "This folder belongs to Noli 0.1 (");
      return error.marker;
    });

    const lockHome = path.join(root, "lock");
    yield* fs.makeDirectory(path.join(lockHome, "server"), { recursive: true });
    yield* fs.writeFileString(path.join(lockHome, "server", "server.lock"), "");
    assert.equal(yield* refusedMarker(lockHome), "server/server.lock");

    const databaseHome = path.join(root, "database");
    yield* fs.makeDirectory(path.join(databaseHome, "server"), { recursive: true });
    yield* fs.writeFileString(path.join(databaseHome, "server", "noli.db"), "");
    assert.equal(yield* refusedMarker(databaseHome), "server/noli.db");

    const appServerHome = path.join(root, "app-server-home");
    yield* fs.makeDirectory(path.join(appServerHome, "app-server"), { recursive: true });
    assert.equal(yield* refusedMarker(appServerHome), "app-server/");

    const managedOmpHome = path.join(root, "managed-omp-home");
    yield* fs.makeDirectory(path.join(managedOmpHome, "managed-omp"), { recursive: true });
    assert.equal(yield* refusedMarker(managedOmpHome), "managed-omp/");

    const emptyHome = path.join(root, "empty");
    yield* fs.makeDirectory(path.join(emptyHome, "server"), { recursive: true });
    assert.equal(yield* ensureNotLegacyNoliHome(emptyHome), emptyHome);

    const freshHome = path.join(root, "fresh");
    assert.equal(yield* ensureNotLegacyNoliHome(freshHome), freshHome);
    assert.isFalse(yield* fs.exists(freshHome));
  }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
);
