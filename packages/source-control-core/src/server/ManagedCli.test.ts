import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import { ChildProcessSpawner } from "effect/process";

import { isMissingExecutable } from "./discovery.ts";
import * as ManagedCli from "./ManagedCli.ts";
import type * as SourceControlHost from "./SourceControlHost.ts";

const recordingProcess = (commands: Array<string>) =>
  ({
    run: (input) =>
      Effect.sync(() => {
        commands.push(input.command);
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

it.effect("runs the tool from its managed release and leaves other commands alone", () =>
  Effect.gen(function* () {
    const commands: Array<string> = [];
    const asked: Array<string> = [];
    const process = ManagedCli.managedProcess(
      {
        resolve: (tool) =>
          Effect.sync(() => {
            asked.push(tool);
            return `/managed/${tool}`;
          }),
      },
      "glab",
      recordingProcess(commands),
    );
    yield* process.run(runInput("glab"));
    yield* process.run(runInput("git"));
    assert.deepStrictEqual(asked, ["glab"]);
    assert.deepStrictEqual(commands, ["/managed/glab", "git"]);
  }),
);

it.effect("fails as a missing executable without spawning when no release is installed", () =>
  Effect.gen(function* () {
    const commands: Array<string> = [];
    const process = ManagedCli.managedProcess(
      { resolve: () => Effect.succeed(null) },
      "gh",
      recordingProcess(commands),
    );
    const error = yield* Effect.flip(process.run(runInput("gh")));
    assert.isTrue(isMissingExecutable(error));
    assert.strictEqual(error._tag === "VcsProcessSpawnError" ? error.command : null, "gh");
    assert.deepStrictEqual(commands, []);
  }),
);
