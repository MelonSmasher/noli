import { SourceControlProviderKind, VcsProcessExitError } from "@noli/contracts";
import { SpawnExecutableResolution } from "@noli/shared/shell";
import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import { ChildProcessSpawner } from "effect/process";

import { providerAuth, isMissingExecutable } from "./discovery.ts";
import * as ManagedCli from "./ManagedCli.ts";
import type * as SourceControlHost from "./SourceControlHost.ts";

const recordingProcess = (
  commands: Array<string>,
  envs: Array<NodeJS.ProcessEnv | undefined> = [],
) =>
  ({
    run: (input) =>
      Effect.sync(() => {
        commands.push(input.command);
        envs.push(input.env);
        return {
          exitCode: ChildProcessSpawner.ExitCode(0),
          stdout: "",
          stderr: "",
          stdoutTruncated: false,
          stderrTruncated: false,
        };
      }),
  }) satisfies SourceControlHost.SourceControlHost["Service"]["process"];

const runInput = (command: string) => ({
  operation: "test",
  command,
  args: ["--version"],
  cwd: "/repo",
});

it.effect(
  "runs the tool from its managed release in the environment built for it and leaves other commands alone",
  () =>
    Effect.gen(function* () {
      const commands: Array<string> = [];
      const envs: Array<NodeJS.ProcessEnv | undefined> = [];
      const asked: Array<string> = [];
      const process = ManagedCli.managedProcess(
        {
          resolve: (tool) =>
            Effect.sync(() => {
              asked.push(tool);
              return `/managed/${tool}`;
            }),
          environment: (tool, input) => Effect.succeed({ ...input.env, BUILT_FOR: tool }),
          login: () => Effect.die("unused"),
          boundHosts: () => Effect.succeed([]),
        },
        "glab",
        recordingProcess(commands, envs),
      );
      yield* process.run({ ...runInput("glab"), env: { GITLAB_HOST: "gitlab.example.com" } });
      yield* process.run(runInput("git"));
      assert.deepStrictEqual(asked, ["glab"]);
      assert.deepStrictEqual(commands, ["/managed/glab", "git"]);
      assert.deepStrictEqual(envs, [
        { GITLAB_HOST: "gitlab.example.com", BUILT_FOR: "glab" },
        undefined,
      ]);
    }),
);

it.effect("fails as a missing executable without spawning when no release is installed", () =>
  Effect.gen(function* () {
    const commands: Array<string> = [];
    const process = ManagedCli.managedProcess(
      {
        resolve: () => Effect.succeed(null),
        environment: () => Effect.die("no environment for a tool that is not installed"),
        login: () => Effect.die("unused"),
        boundHosts: () => Effect.succeed([]),
      },
      "gh",
      recordingProcess(commands),
    );
    const error = yield* Effect.flip(process.run(runInput("gh")));
    assert.isTrue(isMissingExecutable(error));
    assert.strictEqual(error._tag === "VcsProcessSpawnError" ? error.command : null, "gh");
    assert.deepStrictEqual(commands, []);
  }),
);

it.effect("a paused public host still permits probing an assigned GitLab host by name", () =>
  Effect.gen(function* () {
    const commands: string[] = [];
    const item = yield* ManagedCli.probeManagedCli({
      cli: {
        resolve: () => Effect.succeed("/managed/glab"),
        boundHosts: () => Effect.succeed(["gitlab.example.test"]),
        login: () => Effect.die("unused"),
        environment: (_, run) =>
          run.args[0] === "auth" && !run.args.includes("--hostname")
            ? Effect.fail(
                new VcsProcessExitError({
                  operation: run.operation,
                  command: "glab",
                  cwd: run.cwd,
                  failureKind: "authentication",
                  exitCode: 1,
                  detail: "paused",
                }),
              )
            : Effect.succeed({}),
      },
      tool: "glab",
      cwd: "/repo",
      process: recordingProcess(commands),
      spec: {
        type: "cli",
        kind: SourceControlProviderKind.make("gitlab"),
        label: "GitLab",
        executable: "glab",
        installHint: "Install glab",
        versionArgs: ["--version"],
        authArgs: ["auth", "status"],
        parseAuth: () =>
          providerAuth({ status: "authenticated", account: "work", host: "gitlab.example.test" }),
      },
    });
    assert.deepStrictEqual(
      item.auth,
      providerAuth({ status: "authenticated", account: "work", host: "gitlab.example.test" }),
    );
    assert.deepStrictEqual(commands, ["/managed/glab", "/managed/glab"]);
  }).pipe(Effect.provideService(SpawnExecutableResolution, (command: string) => command)),
);
