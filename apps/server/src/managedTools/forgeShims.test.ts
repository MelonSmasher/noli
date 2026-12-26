import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { planForgeClient } from "./forgeClient.ts";
import { ensureForgeShims, forgeShimDirectory, windowsForgeShims } from "./forgeShims.ts";

const fakeClient = (version: string) => `#!/bin/sh\necho "${version} $*"\n`;

const LINK = "https://company.example.test/org/repo/pull/3";
/** Calls while `company.example.test` is blocked, and whether each may run. */
const GUARDED_CALLS: ReadonlyArray<{
  readonly args: ReadonlyArray<string>;
  readonly host?: string;
  readonly allowed: boolean;
}> = [
  { args: ["pr", "list"], allowed: true },
  { args: ["pr", "comment", "1", "--body", LINK], allowed: true },
  { args: ["pr", "comment", LINK, "--body", "Thanks"], allowed: false },
  { args: ["pr", "comment", "1", "-b", LINK, "-t", LINK, `--title=${LINK}`], allowed: true },
  { args: ["pr", "list", "--repo=git@company.example.test:org/repo"], allowed: false },
  { args: ["pr", "list", "-Rcompany.example.test/org/repo"], allowed: false },
  { args: ["pr", "list", "-R", "Company.example.test/org/repo"], allowed: false },
  { args: ["pr", "list", "-R", "org/repo"], allowed: true },
  { args: ["api", "--hostname=company.example.test", "user"], allowed: false },
  { args: ["api", "--hostname", "company.example.test.", "user"], allowed: false },
  { args: ["api", "https://me@company.example.test:443/user"], allowed: false },
  { args: ["api", "https://company.example.test.evil.test/user"], allowed: true },
  { args: ["pr", "view", LINK], allowed: false },
  { args: ["api", "user"], host: "company.example.test", allowed: false },
];
const guardedEnvironment = (host = "github.com") => ({
  GH_HOST: host,
  NOLI_GH_DENIED_HOSTS: "company.example.test",
});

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

      const machineBin = path.join(base, "machine bin");
      yield* fs.makeDirectory(machineBin);
      yield* fs.writeFileString(path.join(machineBin, "gh"), fakeClient("machine"), {
        mode: 0o755,
      });
      const machineRun = yield* spawner.string(
        ChildProcess.make(path.join(directory, "gh"), ["auth", "status"], {
          extendEnv: true,
          env: { NOLI_GH_MACHINE_PATH: machineBin },
        }),
      );
      assert.strictEqual(machineRun.trim(), "machine auth status");
      for (const { args, host, allowed } of GUARDED_CALLS) {
        const exitCode = yield* spawner.exitCode(
          ChildProcess.make(path.join(directory, "gh"), args, {
            extendEnv: true,
            env: { ...guardedEnvironment(host), NOLI_GH_MACHINE_PATH: machineBin },
          }),
        );
        assert.equal(Number(exitCode), allowed ? 0 : 1, args.join(" "));
      }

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

  it.effect("on Windows are a command and a script per client, which start Noli's own guard", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const base = yield* fs.makeTempDirectoryScoped({ prefix: "forge-shims" });
      const directory = yield* ensureForgeShims(
        forgeShimDirectory(path, base),
        (tool) => `C:\\Users\\50%\\managed\\${tool}\\current`,
      ).pipe(
        Effect.provideService(HostProcess.Platform, "win32"),
        Effect.provideService(HostProcess.IsExecutable, true),
        Effect.provideService(
          HostProcess.ExecutablePath,
          "C:\\Program Files (x86)\\Noli\\noli.exe",
        ),
      );
      // cmd.exe would expand a single `%`, even inside quotes.
      assert.include(
        yield* fs.readFileString(path.join(directory, "gh", "gh.cmd")),
        `\r\n"C:\\Program Files (x86)\\Noli\\noli.exe" "__forge-client" "gh" "C:\\Users\\50%%\\managed\\gh\\current" %*\r\n`,
      );
      assert.include(
        yield* fs.readFileString(path.join(directory, "glab", "glab")),
        `exec 'C:\\Program Files (x86)\\Noli\\noli.exe' '__forge-client' 'glab' 'C:\\Users\\50%\\managed\\glab\\current' "$@"\n`,
      );
      // cmd.exe reads the file in the console's code page.
      assert.notInclude(windowsForgeShims(["C:\\Users\\Zoe"]).cmd, "chcp");
      assert.include(windowsForgeShims(["C:\\Users\\Zoë"]).cmd, "chcp 65001");
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );
});

describe("planForgeClient", () => {
  const CURRENT = "C:\\noli\\managed\\gh\\current";
  const plan = (input: {
    readonly tool?: "gh" | "glab";
    readonly args?: ReadonlyArray<string>;
    readonly env?: NodeJS.ProcessEnv;
    readonly installed: ReadonlyArray<string>;
  }) =>
    planForgeClient({
      tool: input.tool ?? "gh",
      currentDirectory: CURRENT,
      args: input.args ?? [],
      env: { ELECTRON_RUN_AS_NODE: "1", ...input.env },
      exists: (file) => input.installed.includes(file),
    });
  const managed = `${CURRENT}\\bin\\gh.exe`;

  it("refuses exactly the calls the `sh` shim refuses", () => {
    for (const { args, host, allowed } of GUARDED_CALLS) {
      const planned = plan({ args, env: guardedEnvironment(host), installed: [managed] });
      assert.strictEqual("executable" in planned, allowed, args.join(" "));
      if ("refusal" in planned) assert.include(planned.refusal, "company.example.test");
    }
  });

  it("runs the machine's client as it is, else the managed one with its switches", () => {
    const machine = "C:\\Program Files\\GitHub CLI\\gh.exe";
    const env = { NOLI_GH_MACHINE_PATH: "C:\\Windows;C:\\Program Files\\GitHub CLI" };
    assert.deepStrictEqual(plan({ env, installed: [machine, managed] }), {
      executable: machine,
      env,
    });
    const fallback = plan({ env, installed: [managed] });
    assert.isTrue("executable" in fallback && fallback.executable === managed);
    assert.isTrue("env" in fallback && fallback.env.GH_PROMPT_DISABLED === "1");
    assert.deepInclude(plan({ tool: "glab", installed: [] }), { exitCode: 127 });
  });

  it("never starts a client whose host is blocked", () => {
    const env = {
      GH_CONFIG_DIR: "C:\\noli\\forge-clients\\no-login\\disabled",
      NOLI_GH_BLOCKED: "Paused.",
    };
    assert.deepStrictEqual(plan({ env, installed: [managed] }), {
      refusal: "Paused.",
      exitCode: 1,
    });
  });
});
