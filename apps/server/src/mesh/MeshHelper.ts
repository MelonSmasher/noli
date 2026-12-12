// oxlint-disable effecttsgo/node-builtin-import -- resolves the bundled helper path synchronously, before any layer runs.
import * as NodePath from "node:path";

import { managedCapabilityDenial } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import * as ServerConfig from "../config.ts";
import * as MeshPaths from "./MeshPaths.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";

const RESTART_DELAY = "5 seconds";
const STDERR_TAIL_BYTES = 2_000;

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
const supervise = Effect.gen(function* () {
  const paths = yield* MeshPaths.MeshPaths;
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

  const runOnce = Effect.gen(function* () {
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
    yield* Effect.logInfo("Noli Mesh helper started", { pid: Number(child.pid) });
    const stderr = yield* child.stderr.pipe(Stream.decodeText(), Stream.mkString);
    const exitCode = yield* child.exitCode;
    yield* Effect.logWarning("Noli Mesh helper exited; restarting", {
      exitCode: Number(exitCode),
      stderr: stderr.slice(-STDERR_TAIL_BYTES).trim(),
    });
  }).pipe(
    Effect.scoped,
    Effect.catch((cause) => Effect.logWarning("Could not start the Noli Mesh helper", { cause })),
  );

  return yield* runOnce.pipe(Effect.andThen(Effect.sleep(RESTART_DELAY)), Effect.forever);
});

export const layer = Layer.effectDiscard(Effect.forkScoped(supervise));
