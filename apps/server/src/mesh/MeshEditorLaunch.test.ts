import { type EditorId, MESH_SSH_EDITOR_IDS } from "@noli/contracts";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import { SpawnExecutableResolution } from "@noli/shared/shell";
import * as Effect from "effect/Effect";
import * as Sink from "effect/Sink";
import * as Stream from "effect/Stream";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { launchOnDesktop, remoteEditorArgs } from "./MeshEditorLaunch.ts";

it("opens a paired machine's folder over its SSH alias in each remote-SSH editor", () => {
  const remote = (editor: EditorId) =>
    remoteEditorArgs({ editor, host: "noli-build-box", path: "/home/me/my project#1" });
  for (const editor of ["vscode", "vscode-insiders", "cursor"] as const) {
    assert.deepEqual(remote(editor), [
      "--new-window",
      "--remote",
      "ssh-remote+noli-build-box",
      "/home/me/my project#1",
    ]);
  }
  assert.deepEqual(remote("zed"), ["ssh://noli-build-box/home/me/my%20project%231"]);
  // Every editor offered for a remote workspace can open one; any other is never offered.
  for (const editor of MESH_SSH_EDITOR_IDS) assert.isDefined(remote(editor));
  assert.isUndefined(remote("idea"));
});

it("names a Windows machine's folder as each editor reads it", () => {
  const remote = (editor: EditorId, line?: number) =>
    remoteEditorArgs({
      editor,
      host: "noli-pc",
      path: String.raw`C:\Users\me\my project#1`,
      ...(line === undefined ? {} : { position: { line } }),
    });
  assert.deepEqual(remote("vscode"), [
    "--new-window",
    "--remote",
    "ssh-remote+noli-pc",
    "/C:/Users/me/my project#1",
  ]);
  assert.deepEqual(remote("cursor", 7)?.slice(-2), ["--goto", "/C:/Users/me/my project#1:7"]);
  assert.deepEqual(remote("zed"), ["ssh://noli-pc/C:/Users/me/my%20project%231"]);
});

it("opens a paired machine's file at a line, unless its path holds a numeric segment", () => {
  const remote = (path: string) =>
    remoteEditorArgs({
      editor: "cursor",
      host: "noli-build-box",
      path,
      position: { line: 12, column: 3 },
    });
  assert.deepEqual(remote("/srv/app/main.ts"), [
    "--new-window",
    "--remote",
    "ssh-remote+noli-build-box",
    "--goto",
    "/srv/app/main.ts:12:3",
  ]);
  assert.deepEqual(remote("/srv/logs/run:2026"), [
    "--new-window",
    "--remote",
    "ssh-remote+noli-build-box",
    "/srv/logs/run:2026",
  ]);
  assert.deepEqual(
    remoteEditorArgs({
      editor: "zed",
      host: "noli-build-box",
      path: "/srv/app/main.ts",
      position: { line: 12 },
    }),
    ["ssh://noli-build-box/srv/app/main.ts"],
  );
});

it.effect(
  "starts a Windows editor's .cmd launcher through cmd.exe, and no path that would break it",
  () =>
    Effect.gen(function* () {
      const started: Array<ChildProcess.StandardCommand> = [];
      const spawner = ChildProcessSpawner.make((command) =>
        Effect.sync(() => {
          if (ChildProcess.isStandardCommand(command)) started.push(command);
          return ChildProcessSpawner.makeHandle({
            pid: ChildProcessSpawner.ProcessId(1),
            exitCode: Effect.succeed(ChildProcessSpawner.ExitCode(0)),
            exitStatus: Effect.succeed({ _tag: "Exited", code: ChildProcessSpawner.ExitCode(0) }),
            isRunning: Effect.succeed(false),
            kill: () => Effect.void,
            unref: Effect.succeed(Effect.void),
            stdin: Sink.drain,
            stdout: Stream.empty,
            stderr: Stream.empty,
            all: Stream.empty,
            getInputFd: () => Sink.drain,
            getOutputFd: () => Stream.empty,
          });
        }),
      );
      const launch = (path: string) =>
        launchOnDesktop({
          command: "code",
          args: ["--remote", "ssh-remote+noli-pc", path],
          waitForExit: false,
          failure: "Could not start VS Code.",
        }).pipe(
          Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
          Effect.provideService(HostProcess.Platform, "win32"),
          Effect.provideService(SpawnExecutableResolution, () => "C:\\VS Code\\bin\\code.cmd"),
        );
      yield* launch("/srv/R&D 100%");
      assert.strictEqual(started[0]?.options.shell, true);
      assert.include(started[0]?.command, '^"/srv/R^&D^ 100^%^"');
      const refused = yield* launch('/srv/" & calc & "').pipe(Effect.flip);
      assert.strictEqual(refused.detail, "Could not start VS Code.");
      assert.lengthOf(started, 1);
    }).pipe(Effect.provide(NodeServices.layer)),
);
