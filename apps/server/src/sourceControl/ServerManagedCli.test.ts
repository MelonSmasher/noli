import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import { AccountId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import type * as SourceControlHost from "@noli/source-control-core/server/SourceControlHost";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import { ChildProcessSpawner } from "effect/process";

import * as ForgeProfiles from "../forge/ForgeProfiles.ts";
import { layerManagedToolsTest } from "../managedTools/managedExecutable.testkit.ts";
import * as ServerManagedCli from "./ServerManagedCli.ts";

const ACCOUNT = AccountId.make("2b7e1c4d-5a6f-4e8b-9c0d-1e2f3a4b5c6d");

const spawned = (profile: ForgeProfiles.ForgeProfile | null) =>
  Effect.gen(function* () {
    const runs: Array<SourceControlHost.SourceControlProcessInput> = [];
    const process = ManagedCli.managedProcess(yield* ServerManagedCli.make, "gh", {
      run: (input) =>
        Effect.sync(() => {
          runs.push(input);
          return {
            exitCode: ChildProcessSpawner.ExitCode(0),
            stdout: "",
            stderr: "",
            stdoutTruncated: false,
            stderrTruncated: false,
          };
        }),
    });
    yield* process.run({
      operation: "test",
      command: "gh",
      args: ["api", "user"],
      cwd: "/repo",
      env: { GH_DEBUG: "" },
    });
    return runs[0]!;
  }).pipe(
    Effect.provide(
      Layer.mergeAll(
        layerManagedToolsTest(),
        Layer.succeed(ForgeProfiles.ForgeProfiles, { select: () => Effect.succeed(profile) }),
        NodeServices.layer,
      ),
    ),
    Effect.provideService(HostProcess.Platform, "linux"),
    Effect.provideService(HostProcess.Environment, {
      PATH: "/usr/bin:/bin",
      HOME: "/home/owner",
      GH_TOKEN: "server-token",
      DBUS_SESSION_BUS_ADDRESS: "unix:path=/run/user/1000/bus",
    }),
  );

it.effect("runs on this machine's own login, as before, when no forge account is bound", () =>
  Effect.gen(function* () {
    const run = yield* spawned(null);
    assert.strictEqual(run.command, "/managed/gh/current/gh");
    // Only the client switches are added: the server's home, bus and token reach gh as before.
    assert.deepStrictEqual(run.env, {
      GH_NO_UPDATE_NOTIFIER: "1",
      GH_NO_EXTENSION_UPDATE_NOTIFIER: "1",
      GH_TELEMETRY: "0",
      GH_PROMPT_DISABLED: "1",
      GH_DEBUG: "",
    });
  }),
);

it.effect("runs in the bound account's profile", () =>
  Effect.gen(function* () {
    const path = yield* Path.Path;
    const profile = ForgeProfiles.forgeProfile(path, "/state", ACCOUNT);
    const run = yield* spawned(profile);
    const env = run.env ?? {};
    assert.strictEqual(run.command, "/managed/gh/current/gh");
    assert.strictEqual(env.GH_CONFIG_DIR, profile.gh);
    assert.strictEqual(env.HOME, profile.home);
    assert.strictEqual(
      env.DBUS_SESSION_BUS_ADDRESS,
      `unix:path=${path.join(profile.runtime, "dead-bus")}`,
    );
    assert.isTrue("GH_TOKEN" in env && env.GH_TOKEN === undefined);
    assert.strictEqual(env.PATH, "/usr/bin:/bin");
    assert.strictEqual(env.GH_DEBUG, "");
  }).pipe(Effect.provide(NodeServices.layer)),
);
