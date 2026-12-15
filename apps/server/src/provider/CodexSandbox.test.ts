import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Sink from "effect/Sink";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { ChildProcessSpawner } from "effect/process";

import * as CodexSandbox from "./CodexSandbox.ts";

const USERNS_RESTRICTION = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";
const CODEX = "/home/me/.noli/managed/codex/releases/1/files/bin/codex";
const BLOCKED = "bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted\n";

/**
 * A Linux host whose `codex sandbox -- true` answers each run with the next of `runs`, after
 * `gate` opens. `bwraps` are the paths on PATH that hold a bwrap.
 */
const makeHost = (input: {
  readonly restricted: boolean;
  readonly runs: Array<{ readonly exitCode: number; readonly output: string }>;
  readonly bwraps?: ReadonlyArray<string>;
}) =>
  Effect.gen(function* () {
    const gate = yield* Deferred.make<void>();
    const spawned = yield* Deferred.make<void>();
    let spawns = 0;
    const commands: Array<ReadonlyArray<unknown>> = [];
    const files = new Set([USERNS_RESTRICTION, ...(input.bwraps ?? [])]);
    const fileSystem = FileSystem.makeNoop({
      exists: (path) => Effect.succeed(files.has(path)),
      readFileString: () => Effect.succeed(input.restricted ? "1\n" : "0\n"),
      realPath: (path) => Effect.succeed(path),
    });
    const spawner = ChildProcessSpawner.make((command) =>
      Effect.sync(() => {
        if (command._tag === "StandardCommand") commands.push([command.command, ...command.args]);
        const run = input.runs[spawns++] ?? { exitCode: 0, output: "" };
        Deferred.doneUnsafe(spawned, Effect.void);
        return ChildProcessSpawner.makeHandle({
          pid: ChildProcessSpawner.ProcessId(1),
          exitCode: Deferred.await(gate).pipe(
            Effect.as(ChildProcessSpawner.ExitCode(run.exitCode)),
          ),
          exitStatus: Effect.succeed({
            _tag: "Exited",
            code: ChildProcessSpawner.ExitCode(run.exitCode),
          }),
          isRunning: Effect.succeed(false),
          kill: () => Effect.void,
          unref: Effect.succeed(Effect.void),
          stdin: Sink.drain,
          stdout: Stream.empty,
          stderr: Stream.empty,
          all: Stream.make(new TextEncoder().encode(run.output)),
          getInputFd: () => Sink.drain,
          getOutputFd: () => Stream.empty,
        });
      }),
    );
    const probe = yield* CodexSandbox.makeSandboxProbe.pipe(
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
      Effect.provideService(FileSystem.FileSystem, fileSystem),
    );
    const ask = (path = "/usr/local/bin:/usr/bin") =>
      probe({ binaryPath: CODEX, environment: { PATH: path } }).pipe(
        Effect.provideService(HostProcess.Platform, "linux"),
      );
    return { ask, gate, spawned, commands, spawns: () => spawns };
  }).pipe(Effect.provide(NodeServices.layer));

it.effect("a blocked sandbox names setup, and setup counts on the next ask without a restart", () =>
  Effect.gen(function* () {
    const host = yield* makeHost({
      restricted: true,
      runs: [
        { exitCode: 1, output: BLOCKED },
        { exitCode: 0, output: "" },
      ],
      bwraps: [CodexSandbox.SYSTEM_BWRAP],
    });
    yield* Deferred.succeed(host.gate, undefined);
    const first = yield* host.ask();
    expect(first?.reason).toBe("restricted");
    expect(first?.message).toContain("sandbox setup");
    expect(yield* host.ask()).toBeUndefined();
    // A pass is kept: no third run.
    expect(yield* host.ask()).toBeUndefined();
    expect(host.spawns()).toBe(2);
    // Codex's built-in read-only profile, so a full-access default cannot skip bwrap.
    expect(host.commands[0]).toEqual([CODEX, ...CodexSandbox.PROBE_ARGS]);
    expect(CodexSandbox.PROBE_ARGS).toEqual(["sandbox", "-P", ":read-only", "--", "true"]);
  }),
);

it.effect("a pass under one PATH does not answer for another", () =>
  Effect.gen(function* () {
    const host = yield* makeHost({
      restricted: true,
      runs: [
        { exitCode: 0, output: "" },
        { exitCode: 1, output: BLOCKED },
      ],
      bwraps: [CodexSandbox.SYSTEM_BWRAP],
    });
    yield* Deferred.succeed(host.gate, undefined);
    expect(yield* host.ask("/usr/bin")).toBeUndefined();
    expect((yield* host.ask("/usr/local/bin:/usr/bin"))?.reason).toBe("restricted");
  }),
);

it.effect("concurrent asks share one run", () =>
  Effect.gen(function* () {
    const host = yield* makeHost({ restricted: true, runs: [{ exitCode: 0, output: "" }] });
    const both = yield* Effect.forkChild(
      Effect.all([host.ask(), host.ask()], { concurrency: "unbounded" }),
    );
    yield* Deferred.await(host.spawned);
    yield* Deferred.succeed(host.gate, undefined);
    expect(yield* Fiber.join(both)).toEqual([undefined, undefined]);
    expect(host.spawns()).toBe(1);
  }),
);

it.effect("a bwrap ahead of /usr/bin/bwrap on PATH is named, since setup cannot fix it", () =>
  Effect.gen(function* () {
    const host = yield* makeHost({
      restricted: true,
      runs: [{ exitCode: 1, output: BLOCKED }],
      bwraps: ["/opt/tools/bin/bwrap", CodexSandbox.SYSTEM_BWRAP],
    });
    yield* Deferred.succeed(host.gate, undefined);
    const blocked = yield* host.ask("/opt/tools/bin:/usr/bin");
    expect(blocked?.reason).toBe("shadowed");
    expect(blocked?.bwrapPath).toBe("/opt/tools/bin/bwrap");
  }),
);

it.effect("a failure other than a denied namespace lets the turn run and is asked again", () =>
  Effect.gen(function* () {
    const host = yield* makeHost({
      restricted: true,
      runs: [
        // A Codex that does not know the probe's flags, as a renamed option would make it.
        { exitCode: 2, output: "error: unexpected argument '-P' found\n" },
        // A bwrap error that is not about the namespace.
        { exitCode: 1, output: "bwrap: execvp true: Permission denied\n" },
      ],
    });
    yield* Deferred.succeed(host.gate, undefined);
    expect(yield* host.ask()).toBeUndefined();
    expect(yield* host.ask()).toBeUndefined();
    expect(host.spawns()).toBe(2);
  }),
);

it.effect("a probe that never answers lets the turn run and is asked again next time", () =>
  Effect.gen(function* () {
    const host = yield* makeHost({ restricted: true, runs: [] });
    // The gate never opens: the run times out.
    const first = yield* Effect.forkChild(host.ask());
    yield* Deferred.await(host.spawned);
    yield* TestClock.adjust("16 seconds");
    expect(yield* Fiber.join(first)).toBeUndefined();
    yield* Deferred.succeed(host.gate, undefined);
    expect(yield* host.ask()).toBeUndefined();
    expect(host.spawns()).toBe(2);
  }),
);

it.effect("a host that does not restrict user namespaces is never probed", () =>
  Effect.gen(function* () {
    const host = yield* makeHost({ restricted: false, runs: [] });
    expect(yield* host.ask()).toBeUndefined();
    expect(host.spawns()).toBe(0);
  }),
);
