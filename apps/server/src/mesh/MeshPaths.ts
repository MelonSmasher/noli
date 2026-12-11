// @effect-diagnostics nodeBuiltinImport:off
import * as NodeCrypto from "node:crypto";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as HostProcess from "@t3tools/shared/HostProcess";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";

import * as ServerConfig from "../config.ts";

// sockaddr_un holds 108 bytes on Linux and 104 on macOS, terminator included.
const MAX_SOCKET_PATH_BYTES = 100;

export class MeshPaths extends Context.Service<
  MeshPaths,
  {
    /** The helper's identity, grants and embedded Tailscale state. Never shared between homes. */
    readonly stateDir: string;
    /** Private control IPC: status, pairing, grants and dialling a paired server. */
    readonly controlPath: string;
    /** Where the helper hands in streams from controllers it authenticated. */
    readonly ingressPath: string;
  }
>()("t3/mesh/MeshPaths") {}

/**
 * Sockets live outside the home because a home path can exceed what a socket address holds.
 * The directory name is derived from the home, so two homes never share a helper.
 */
export function deriveMeshPaths(input: {
  readonly stateDir: string;
  readonly runtimeDir: string | undefined;
}): MeshPaths["Service"] {
  const key = NodeCrypto.createHash("sha256").update(input.stateDir).digest("hex").slice(0, 16);
  const preferred = NodePath.join(input.runtimeDir || NodeOS.tmpdir(), `noli-mesh-${key}`);
  const socketDir =
    Buffer.byteLength(NodePath.join(preferred, "mesh-ingress.sock")) <= MAX_SOCKET_PATH_BYTES
      ? preferred
      : NodePath.join(NodeOS.tmpdir(), `noli-mesh-${key}`);
  return {
    stateDir: NodePath.join(input.stateDir, "mesh"),
    controlPath: NodePath.join(socketDir, "mesh.sock"),
    ingressPath: NodePath.join(socketDir, "mesh-ingress.sock"),
  };
}

const make = Effect.gen(function* () {
  const config = yield* ServerConfig.ServerConfig;
  const fileSystem = yield* FileSystem.FileSystem;
  const paths = deriveMeshPaths({
    stateDir: config.stateDir,
    runtimeDir: (yield* HostProcess.Environment).XDG_RUNTIME_DIR,
  });
  // The helper refuses state and socket directories that are not owner-only.
  for (const directory of [paths.stateDir, NodePath.dirname(paths.controlPath)]) {
    yield* fileSystem.makeDirectory(directory, { recursive: true, mode: 0o700 });
    yield* fileSystem.chmod(directory, 0o700);
  }
  return MeshPaths.of(paths);
});

export const layer = Layer.effect(MeshPaths, make);
