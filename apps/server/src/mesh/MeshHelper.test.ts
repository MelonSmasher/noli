import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Sink from "effect/Sink";
import * as Stream from "effect/Stream";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import * as TestClock from "effect/testing/TestClock";

import * as ServerConfig from "../config.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as MeshHelper from "./MeshHelper.ts";
import { reportsForwardedMark } from "./MeshHelper.ts";
import * as MeshPaths from "./MeshPaths.ts";

describe("reportsForwardedMark", () => {
  it.each([
    ["noli-mesh 0.2.0-rc.8\n", true],
    // Pre-releases compare by number, and a release outranks its candidates.
    ["noli-mesh 0.2.0-rc.10", true],
    ["noli-mesh 0.2.0", true],
    ["noli-mesh 0.3.1", true],
    ["noli-mesh 0.2.0-rc.7", false],
    // A source build is never stamped.
    ["noli-mesh 0.1.0", false],
    ["", false],
    ["noli-mesh", false],
    ["noli-mesh dev", false],
    ["tailscale 1.80.0", false],
    ["noli-mesh 0.2.0-rc.9 extra", false],
    // Malformed versions fail closed rather than read as a release.
    ["noli-mesh 0.2", false],
    ["noli-mesh 0.2.0-", false],
    ["noli-mesh v0.2.0", false],
    ["noli-mesh 0.2.0-rc.08", false],
    // Build metadata is valid SemVer and does not change precedence.
    ["noli-mesh 0.2.0-rc.9+build.42", true],
  ])("%j → %s", (output, expected) => {
    expect(reportsForwardedMark(output)).toBe(expected);
  });
});

/** Runs `use` over a helper that writes `stderr` and exits as soon as it is started. */
const withHelperThatWrites = <A>(
  stderr: string,
  use: (helper: {
    /** One entry per start. */
    readonly starts: Queue.Queue<void>;
    /** One entry per run the supervisor has finished with. */
    readonly ended: Queue.Queue<void>;
    readonly reason: Effect.Effect<string | null>;
  }) => Effect.Effect<A>,
) =>
  Effect.gen(function* () {
    const starts = yield* Queue.unbounded<void>();
    const ended = yield* Queue.unbounded<void>();
    const spawner = ChildProcessSpawner.make((command) =>
      Effect.gen(function* () {
        const serves = (command as { readonly args: ReadonlyArray<string> }).args[0] === "serve";
        if (serves) {
          yield* Queue.offer(starts, undefined);
          yield* Effect.addFinalizer(() => Queue.offer(ended, undefined));
        }
        const exitCode = Effect.succeed(ChildProcessSpawner.ExitCode(1));
        return ChildProcessSpawner.makeHandle({
          pid: ChildProcessSpawner.ProcessId(1),
          exitCode,
          exitStatus: Effect.map(exitCode, (code) => ({ _tag: "Exited", code })),
          isRunning: Effect.succeed(false),
          kill: () => Effect.void,
          unref: Effect.succeed(Effect.void),
          stdin: Sink.drain,
          stdout: Stream.empty,
          stderr: Stream.encodeText(Stream.make(serves ? stderr : "")),
          all: Stream.empty,
          getInputFd: () => Sink.drain,
          getOutputFd: () => Stream.empty,
        });
      }),
    );
    return yield* Effect.gen(function* () {
      const stopped = yield* MeshHelper.MeshHelperStopped;
      return yield* use({ starts, ended, reason: Ref.get(stopped) });
    }).pipe(
      Effect.provide(
        MeshHelper.layer.pipe(
          Layer.provideMerge(MeshHelper.layerStopped),
          Layer.provide(
            Layer.mergeAll(
              Layer.succeed(HostProcess.Environment, { NOLI_MESH_BINARY: process.execPath }),
              Layer.succeed(ChildProcessSpawner.ChildProcessSpawner, spawner),
              Layer.succeed(MeshPaths.MeshPaths, {
                stateDir: "/state/mesh",
                controlPath: "/state/mesh.sock",
                ingressPath: "/state/mesh-ingress.sock",
              }),
              Layer.succeed(ServerEnvironment.ServerEnvironment, {
                getEnvironmentId: Effect.die("unused"),
                getDescriptor: Effect.succeed({ label: "box" } as never),
              }),
              ManagedPolicy.layerTest(),
              ServerConfig.layerTest(process.cwd(), { prefix: "noli-mesh-helper-" }),
            ).pipe(Layer.provideMerge(NodeServices.layer)),
          ),
        ),
      ),
    );
  });

describe("a helper that stops", () => {
  it.effect("is not started again when it refuses administrator rights, and says so", () =>
    withHelperThatWrites(
      // Mesh Core's own words (`internal/desktop/local_windows.go`).
      "noli-mesh: refusing to run elevated (as administrator). An elevated helper would make its files and pipes administrator objects; start Noli from a normal, non-elevated session\r\n",
      ({ starts, ended, reason }) =>
        Effect.gen(function* () {
          yield* Queue.take(ended);
          expect(yield* reason).toContain("administrator rights");
          yield* TestClock.adjust("1 minute");
          expect(yield* Queue.size(starts)).toBe(1);
        }),
    ),
  );

  it.effect.each([
    [
      "noli-mesh: directory must be a real directory owned by and private to this user\n",
      "The Noli Mesh helper stopped: directory must be a real directory owned by and private to this user",
    ],
    // A crash prints a trace, which is for the log.
    ["panic: oops\n\ngoroutine 1 [running]:\n", null],
  ])("is started again after %j", ([stderr, expected]) =>
    withHelperThatWrites(stderr!, ({ starts, ended, reason }) =>
      Effect.gen(function* () {
        yield* Queue.take(starts);
        yield* Queue.take(ended);
        expect(yield* reason).toBe(expected);
        // The clock moves on until the restart delay, whenever it began, has passed.
        yield* Effect.raceFirst(
          Queue.take(starts),
          Effect.forever(TestClock.adjust("5 seconds").pipe(Effect.andThen(Effect.yieldNow))),
        );
      }),
    ),
  );
});
