import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { ensureForgeShims, forgeShimDirectory } from "./forgeShims.ts";

const fakeClient = (version: string) => `#!/bin/sh\necho "${version} $*"\n`;

describe("forge shims", () => {
  it.effect("run the release `current` names, across an update and a rollback", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const base = yield* fs.makeTempDirectoryScoped({ prefix: "forge-shims" });
      const toolRoot = path.join(base, "managed", "gh");
      // As the store lays releases out: `current` links to `releases/<id>/files`.
      for (const [release, version] of [
        ["a", "2.106.0"],
        ["b", "2.107.0"],
      ] as const) {
        const bin = path.join(
          toolRoot,
          "releases",
          release,
          "files",
          `gh_${version}_linux_amd64`,
          "bin",
        );
        yield* fs.makeDirectory(bin, { recursive: true });
        yield* fs.writeFileString(path.join(bin, "gh"), fakeClient(version), { mode: 0o755 });
      }
      const current = path.join(toolRoot, "current");
      const activate = (release: string) =>
        fs
          .remove(current, { force: true })
          .pipe(Effect.andThen(fs.symlink(path.join("releases", release, "files"), current)));
      const directory = yield* ensureForgeShims(forgeShimDirectory(path, base), (tool) =>
        path.join(base, "managed", tool, "current"),
      );
      const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
      const run = spawner.string(ChildProcess.make(path.join(directory, "gh"), ["auth", "status"]));

      yield* activate("a");
      assert.strictEqual((yield* run).trim(), "2.106.0 auth status");
      yield* activate("b");
      assert.strictEqual((yield* run).trim(), "2.107.0 auth status");
      yield* activate("a");
      assert.strictEqual((yield* run).trim(), "2.106.0 auth status");

      // A second pass leaves the scripts alone.
      const before = yield* fs.stat(path.join(directory, "gh"));
      yield* ensureForgeShims(directory, (tool) => path.join(base, "managed", tool, "current"));
      const after = yield* fs.stat(path.join(directory, "gh"));
      assert.deepStrictEqual(after.mtime, before.mtime);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.effect("fail plainly when no release is installed", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const base = yield* fs.makeTempDirectoryScoped({ prefix: "forge-shims" });
      const directory = yield* ensureForgeShims(forgeShimDirectory(path, base), (tool) =>
        path.join(base, "managed", tool, "current"),
      );
      const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
      const exitCode = yield* spawner.exitCode(
        ChildProcess.make(path.join(directory, "glab"), ["--version"]),
      );
      assert.strictEqual(Number(exitCode), 127);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.effect("run the client on a dead D-Bus address with glab's keyring off", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const base = yield* fs.makeTempDirectoryScoped({ prefix: "forge-shims" });
      const bin = path.join(base, "managed", "glab", "releases", "a", "files", "bin");
      yield* fs.makeDirectory(bin, { recursive: true });
      yield* fs.writeFileString(
        path.join(bin, "glab"),
        '#!/bin/sh\necho "$DBUS_SESSION_BUS_ADDRESS|$GLAB_USE_KEYRING|$GLAB_NO_PROMPT"\n',
        { mode: 0o755 },
      );
      yield* fs.symlink(
        path.join("releases", "a", "files"),
        path.join(base, "managed", "glab", "current"),
      );
      const directory = yield* ensureForgeShims(forgeShimDirectory(path, base), (tool) =>
        path.join(base, "managed", tool, "current"),
      );
      const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
      // The agent's own session bus and keyring choice, which the client must not inherit.
      const output = yield* spawner.string(
        ChildProcess.make(path.join(directory, "glab"), ["api", "user"], {
          env: {
            DBUS_SESSION_BUS_ADDRESS: "unix:path=/run/user/1000/bus",
            GLAB_USE_KEYRING: "true",
          },
          extendEnv: true,
        }),
      );
      assert.strictEqual(output.trim(), `unix:path=${directory}/dead-bus|false|true`);
      assert.isFalse(yield* fs.exists(path.join(directory, "dead-bus")));
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );
});
