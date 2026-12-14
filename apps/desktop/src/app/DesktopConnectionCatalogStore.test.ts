import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Ref from "effect/Ref";

import * as ElectronSafeStorage from "../electron/ElectronSafeStorage.ts";
import * as DesktopConfig from "./DesktopConfig.ts";
import * as DesktopConnectionCatalogStore from "./DesktopConnectionCatalogStore.ts";
import * as DesktopEnvironment from "./DesktopEnvironment.ts";

const textDecoder = new TextDecoder();
const textEncoder = new TextEncoder();
type Keyring = "available" | "unavailable" | "basic_text";

// `key` models Electron's os_crypt key: replacing it orphans everything encrypted before.
function layerSafeStorageFor(keyring: Keyring, key: Ref.Ref<string> | null = null) {
  const prefix = Effect.gen(function* () {
    return key === null ? "encrypted:" : `encrypted:${yield* Ref.get(key)}:`;
  });
  return Layer.succeed(ElectronSafeStorage.ElectronSafeStorage, {
    isEncryptionAvailable: Effect.succeed(keyring !== "unavailable"),
    encryptString: (value) =>
      prefix.pipe(Effect.map((current) => textEncoder.encode(`${current}${value}`))),
    decryptString: (value) => {
      return Effect.gen(function* () {
        const decoded = textDecoder.decode(value);
        const current = yield* prefix;
        if (!decoded.startsWith(current)) {
          return yield* new ElectronSafeStorage.ElectronSafeStorageDecryptError({
            cause: new Error("invalid encrypted catalog"),
          });
        }
        return decoded.slice(current.length);
      });
    },
    selectedStorageBackend:
      keyring === "basic_text" ? Effect.succeedSome("basic_text") : Effect.succeedNone,
  } satisfies ElectronSafeStorage.ElectronSafeStorage["Service"]);
}

function layerFor(
  baseDir: string,
  keyring: Keyring = "available",
  key: Ref.Ref<string> | null = null,
  fileSystemLayer: Layer.Layer<FileSystem.FileSystem> = NodeServices.layer,
) {
  const layerEnvironment = DesktopEnvironment.layer({
    dirname: "/repo/apps/desktop/src",
    homeDirectory: baseDir,
    platform: "darwin",
    processArch: "arm64",
    appVersion: "1.2.3",
    appPath: "/repo",
    isPackaged: true,
    resourcesPath: "/missing/resources",
    runningUnderArm64Translation: false,
  }).pipe(
    Layer.provide(
      Layer.mergeAll(NodeServices.layer, DesktopConfig.layerTest({ NOLI_HOME: baseDir })),
    ),
  );
  const layerSafeStorage = layerSafeStorageFor(keyring, key);
  const layerDependencies = Layer.mergeAll(
    layerEnvironment,
    layerSafeStorage,
    NodeServices.layer,
    NodeCrypto.layer,
    fileSystemLayer,
  );
  return DesktopConnectionCatalogStore.layer.pipe(Layer.provideMerge(layerDependencies));
}

const withStore = <A, E, R>(
  effect: Effect.Effect<A, E, R | DesktopConnectionCatalogStore.DesktopConnectionCatalogStore>,
  keyring: Keyring = "available",
) =>
  Effect.gen(function* () {
    const fileSystem = yield* FileSystem.FileSystem;
    const baseDir = yield* fileSystem.makeTempDirectoryScoped({
      prefix: "noli-desktop-connection-catalog-test-",
    });
    return yield* effect.pipe(Effect.provide(layerFor(baseDir, keyring)));
  }).pipe(Effect.provide(NodeServices.layer));

describe("DesktopConnectionCatalogStore", () => {
  const emptyCatalog =
    '{"schemaVersion":1,"targets":[],"profiles":[],"credentials":[],"disabledEnvironmentIds":[]}';

  it.effect("persists and reads an encrypted connection catalog", () =>
    withStore(
      Effect.gen(function* () {
        const store = yield* DesktopConnectionCatalogStore.DesktopConnectionCatalogStore;
        const catalog = '{"schemaVersion":1,"targets":[]}';

        yield* store.set(catalog);
        assert.deepStrictEqual(yield* store.get, Option.some(catalog));
      }),
    ),
  );

  const refusesToWriteWithoutKeyring = (
    keyring: Exclude<Keyring, "available">,
    reason: DesktopConnectionCatalogStore.DesktopConnectionCatalogStoreKeyringUnavailableError["reason"],
  ) =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const fileSystem = yield* FileSystem.FileSystem;
      const baseDir = yield* fileSystem.makeTempDirectoryScoped({
        prefix: "noli-desktop-connection-catalog-test-",
      });
      const catalogPath = path.join(baseDir, "userdata", "connection-catalog.json");
      const saved = '{"schemaVersion":1,"targets":[]}';
      yield* DesktopConnectionCatalogStore.DesktopConnectionCatalogStore.pipe(
        Effect.flatMap((store) => store.set(saved)),
        Effect.provide(layerFor(baseDir)),
      );
      const original = yield* fileSystem.readFileString(catalogPath);
      const store = yield* DesktopConnectionCatalogStore.DesktopConnectionCatalogStore.pipe(
        Effect.provide(layerFor(baseDir, keyring)),
      );

      const error = yield* Effect.flip(store.set(emptyCatalog));

      assert.deepStrictEqual(
        error,
        new DesktopConnectionCatalogStore.DesktopConnectionCatalogStoreKeyringUnavailableError({
          reason,
          catalogPath,
        }),
      );
      assert.equal(
        error.message,
        `No OS keyring is available to encrypt the desktop connection catalog at ${catalogPath} (${reason}).`,
      );
      assert.equal(yield* fileSystem.readFileString(catalogPath), original);
      return { store, saved };
    }).pipe(Effect.provide(NodeServices.layer));

  it.effect("keeps the saved catalog and refuses to write when safe storage is unavailable", () =>
    Effect.gen(function* () {
      const { store } = yield* refusesToWriteWithoutKeyring(
        "unavailable",
        "encryption-unavailable",
      );
      assert.deepStrictEqual(yield* store.get, Option.none());
    }),
  );

  it.effect("refuses to write credentials with the basic_text backend's hardcoded key", () =>
    Effect.gen(function* () {
      const { store, saved } = yield* refusesToWriteWithoutKeyring("basic_text", "basic-text");
      assert.deepStrictEqual(yield* store.get, Option.some(saved));
    }),
  );

  it.effect("preserves a catalog encrypted with a lost key and starts a fresh one", () =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const fileSystem = yield* FileSystem.FileSystem;
      const baseDir = yield* fileSystem.makeTempDirectoryScoped({
        prefix: "noli-desktop-connection-catalog-test-",
      });
      const key = yield* Ref.make("original-key");
      const store = yield* DesktopConnectionCatalogStore.DesktopConnectionCatalogStore.pipe(
        Effect.provide(layerFor(baseDir, "available", key)),
      );
      const stateDir = path.join(baseDir, "userdata");
      const catalogPath = path.join(stateDir, "connection-catalog.json");
      yield* store.set('{"schemaVersion":1,"targets":[]}');
      const original = yield* fileSystem.readFileString(catalogPath);
      yield* Ref.set(key, "regenerated-key");

      const results = yield* Effect.all([store.get, store.get], { concurrency: "unbounded" });
      assert.deepStrictEqual(results, [Option.none(), Option.none()]);
      const findBackups = Effect.gen(function* () {
        const backups: Array<string> = [];
        for (const name of yield* fileSystem.readDirectory(stateDir)) {
          const entryPath = path.join(stateDir, name);
          if (
            entryPath !== catalogPath &&
            (yield* fileSystem.readFileString(entryPath)) === original
          ) {
            backups.push(entryPath);
          }
        }
        return backups;
      });
      assert.equal((yield* findBackups).length, 1);

      const fresh = '{"schemaVersion":1,"targets":[],"profiles":[]}';
      yield* store.set(fresh);
      assert.deepStrictEqual(yield* store.get, Option.some(fresh));
      assert.equal((yield* findBackups).length, 1);
    }).pipe(Effect.provide(NodeServices.layer)),
  );

  const savedFilesHolding = Effect.fn(function* (stateDir: string, contents: string) {
    const fileSystem = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const kept: string[] = [];
    for (const name of yield* fileSystem.readDirectory(stateDir)) {
      const file = path.join(stateDir, name);
      if ((yield* fileSystem.stat(file)).type !== "File") continue;
      if ((yield* fileSystem.readFileString(file)) === contents) kept.push(name);
    }
    return kept;
  });

  it.effect("keeps a catalog this build cannot decode when the next save replaces it", () =>
    withStore(
      Effect.gen(function* () {
        const path = yield* Path.Path;
        const environment = yield* DesktopEnvironment.DesktopEnvironment;
        const fileSystem = yield* FileSystem.FileSystem;
        const store = yield* DesktopConnectionCatalogStore.DesktopConnectionCatalogStore;
        const catalogPath = path.join(environment.stateDir, "connection-catalog.json");
        // Unknown targets decode as skipped entries, so only a newer schema version is unreadable.
        yield* store.set(
          '{"schemaVersion":2,"targets":[],"profiles":[],"credentials":[],"disabledEnvironmentIds":[]}',
        );
        const original = yield* fileSystem.readFileString(catalogPath);

        yield* store.get;
        yield* store.set(emptyCatalog);

        assert.isNotEmpty(yield* savedFilesHolding(environment.stateDir, original));
      }),
    ),
  );
});
