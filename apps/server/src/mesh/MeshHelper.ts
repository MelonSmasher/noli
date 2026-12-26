// oxlint-disable effecttsgo/node-builtin-import -- resolves the bundled helper path synchronously, before any layer runs.
import * as NodePath from "node:path";

import { managedCapabilityDenial } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { compareSemverVersions } from "@noli/shared/semver";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import * as ServerConfig from "../config.ts";
import * as MeshPaths from "./MeshPaths.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";

const RESTART_DELAY = "5 seconds";
const STDERR_TAIL_BYTES = 2_000;
const VERSION_TIMEOUT = "5 seconds";

/**
 * Mesh Core 0.2.0-rc.8 is the first helper that carries a dial's forwarded mark to the host; an
 * older one drops it without saying so, and the host would then treat a stream from a phone's
 * loopback port as the phone itself.
 */
const FORWARDED_MARK_SINCE = "0.2.0-rc.8";

const PRERELEASE_IDENTIFIER = String.raw`(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)`;
// SemVer 2.0.0 exactly: the shared parser would also accept `0.2` or `0.2.0-` as a release.
const HELPER_VERSION = new RegExp(
  String.raw`^noli-mesh ((?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)` +
    String.raw`(?:-${PRERELEASE_IDENTIFIER}(?:\.${PRERELEASE_IDENTIFIER})*)?` +
    String.raw`(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?)$`,
);

/**
 * Whether `<helper> --version` output (`noli-mesh <version>`) names a helper that honours the
 * forwarded mark. A source build reports `0.1.0` and does not.
 */
export const reportsForwardedMark = (versionOutput: string): boolean => {
  const version = HELPER_VERSION.exec(versionOutput.trim())?.[1];
  return version !== undefined && compareSemverVersions(version, FORWARDED_MARK_SINCE) >= 0;
};

// Mesh Core's `errElevated`, told apart by its opening words.
const ELEVATED = "refusing to run elevated";

/**
 * Why a helper stopped, from what it wrote to stderr (`noli-mesh: <reason>`), and whether starting
 * it again could help. Null when it gave no reason, as when it was killed or crashed.
 */
const helperStopReason = (stderr: string) => {
  const reason = /^noli-mesh: (.+)$/m.exec(stderr.trim())?.[1];
  if (reason === undefined) return null;
  return reason.startsWith(ELEVATED)
    ? {
        text: "Noli Mesh does not run with administrator rights. Close Noli and start it without them.",
        permanent: true,
      }
    : { text: `The Noli Mesh helper stopped: ${reason}`, permanent: false };
};

/**
 * Why the helper last stopped, for the Mesh status to show while no helper answers. Kept apart
 * from `MeshHelper`, which starts after the services that read it.
 */
export class MeshHelperStopped extends Context.Service<MeshHelperStopped, Ref.Ref<string | null>>()(
  "noli/mesh/MeshHelper/MeshHelperStopped",
) {}

export const layerStopped = Layer.effect(MeshHelperStopped, Ref.make<string | null>(null));

export class MeshHelper extends Context.Service<
  MeshHelper,
  {
    /**
     * True while the running helper honours the forwarded mark, as its own `--version` reported
     * when it was started; false while none runs.
     */
    readonly honoursForwardedMark: Effect.Effect<boolean>;
  }
>()("noli/mesh/MeshHelper") {}

// Enrolment is interactive. The helper must never pick up provisioning keys, a control URL or
// force-login switches that belong to an unrelated system Tailscale setup.
const TAILSCALE_ENVIRONMENT = [
  "TS_AUTHKEY",
  "TS_AUTH_KEY",
  "TS_CLIENT_SECRET",
  "TS_CLIENT_ID",
  "TS_ID_TOKEN",
  "TS_AUDIENCE",
  "TSNET_FORCE_LOGIN",
  "TS_CONTROL_URL",
  "TS_EXTRA_ARGS",
];

/**
 * The pinned helper: the copy the desktop app ships, an explicit path, the copy beside the
 * packaged `noli` executable, or the copy `node mesh/stage-helper.ts` verified in a checkout.
 * Never a system `tailscale`.
 */
const resolveHelperBinary = Effect.fn("MeshHelper.resolveHelperBinary")(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const name = (yield* HostProcess.Platform) === "win32" ? "noli-mesh.exe" : "noli-mesh";
  const candidates = [
    (yield* ServerConfig.ServerConfig).meshHelperPath,
    (yield* HostProcess.Environment).NOLI_MESH_BINARY,
    (yield* HostProcess.IsExecutable)
      ? NodePath.join(NodePath.dirname(yield* HostProcess.ExecutablePath), name)
      : undefined,
    NodePath.resolve(import.meta.dirname, "../../../mesh/staged", name),
    NodePath.resolve(import.meta.dirname, "../../../../mesh/staged", name),
  ];
  for (const candidate of candidates) {
    if (
      candidate &&
      (yield* fileSystem.exists(candidate).pipe(Effect.orElseSucceed(() => false)))
    ) {
      return candidate;
    }
  }
  return undefined;
});

/**
 * Runs the unmodified helper as this server's own child with this home's private state, and
 * restarts it when it exits. It starts disabled unless the user enabled this identity before.
 * The helper watches its stdin, so it cannot outlive the server.
 */
const supervise = Effect.fnUntraced(function* (forwardedMark: Ref.Ref<boolean>) {
  const paths = yield* MeshPaths.MeshPaths;
  const stopped = yield* MeshHelperStopped;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const binary = yield* resolveHelperBinary();
  if (binary === undefined) {
    yield* Effect.logWarning(
      "The Noli Mesh helper is not packaged with this build. Other machines are unreachable; local work is unaffected.",
    );
    return;
  }
  // Mesh is the only way in from another machine, so the administrator's "no remote clients"
  // is honoured by never starting it.
  const denial = managedCapabilityDenial(
    (yield* ManagedPolicy.ManagedPolicy).summary,
    "remoteClients",
  );
  if (denial !== undefined) {
    yield* Effect.logInfo("Noli Mesh stays off", { reason: denial });
    return;
  }
  const environment = { ...(yield* HostProcess.Environment) };
  for (const key of TAILSCALE_ENVIRONMENT) delete environment[key];
  // Other devices see this environment under the name it already goes by in this app.
  const name = (yield* (yield* ServerEnvironment.ServerEnvironment).getDescriptor).label;

  // The binary that is about to run, which `NOLI_MESH_BINARY` may have replaced. Anything but a
  // clean exit with a qualifying version gives no guard.
  const honoursForwardedMark = Effect.gen(function* () {
    const probe = yield* spawner.spawn(
      ChildProcess.make(binary, ["--version"], {
        detached: false,
        shell: false,
        env: environment,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "ignore",
      }),
    );
    const [output, exitCode] = yield* Effect.all(
      [probe.stdout.pipe(Stream.decodeText(), Stream.mkString), probe.exitCode],
      { concurrency: "unbounded" },
    );
    return Number(exitCode) === 0 && reportsForwardedMark(output);
  }).pipe(
    Effect.scoped,
    Effect.timeoutOrElse({ duration: VERSION_TIMEOUT, orElse: () => Effect.succeed(false) }),
    Effect.orElseSucceed(() => false),
  );

  const runOnce = Effect.gen(function* () {
    const marks = yield* honoursForwardedMark;
    const child = yield* spawner.spawn(
      ChildProcess.make(
        binary,
        [
          "serve",
          "--state-dir",
          paths.stateDir,
          "--control",
          paths.controlPath,
          "--ingress",
          paths.ingressPath,
          "--name",
          name,
          "--owner-stdin",
        ],
        {
          detached: false,
          shell: false,
          env: environment,
          stdin: "pipe",
          stdout: "ignore",
          stderr: "pipe",
        },
      ),
    );
    yield* Ref.set(forwardedMark, marks);
    yield* Effect.logInfo("Noli Mesh helper started", {
      pid: Number(child.pid),
      honoursForwardedMark: marks,
    });
    const stderr = yield* child.stderr.pipe(Stream.decodeText(), Stream.mkString);
    const exitCode = yield* child.exitCode;
    const reason = helperStopReason(stderr);
    yield* Ref.set(stopped, reason?.text ?? null);
    const permanent = reason?.permanent === true;
    yield* Effect.logWarning(
      permanent ? "Noli Mesh stays off" : "Noli Mesh helper exited; restarting",
      { exitCode: Number(exitCode), stderr: stderr.slice(-STDERR_TAIL_BYTES).trim() },
    );
    return permanent;
  }).pipe(
    Effect.ensuring(Ref.set(forwardedMark, false)),
    Effect.scoped,
    Effect.catch((cause) =>
      Effect.logWarning("Could not start the Noli Mesh helper", { cause }).pipe(Effect.as(false)),
    ),
  );

  while (!(yield* runOnce)) yield* Effect.sleep(RESTART_DELAY);
});

export const layer = Layer.effect(
  MeshHelper,
  Effect.gen(function* () {
    const forwardedMark = yield* Ref.make(false);
    yield* Effect.forkScoped(supervise(forwardedMark));
    return MeshHelper.of({ honoursForwardedMark: Ref.get(forwardedMark) });
  }),
);
