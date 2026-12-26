// oxlint-disable effecttsgo/node-builtin-import -- paths are computed synchronously from the home and a short socket hash.
import * as NodeCrypto from "node:crypto";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as HostProcess from "@noli/shared/HostProcess";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";

import * as ServerConfig from "../config.ts";
import { makeOwnerOnly } from "../ownerOnlyDirectory.ts";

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
>()("noli/mesh/MeshPaths") {}

/** Where the helper hands in scoped context requests: Mesh Core derives it from the ingress. */
export const contextIngressPath = (ingressPath: string) => `${ingressPath}.context`;

/**
 * Sockets live outside the home, whose path can exceed a socket address, in a folder named after it.
 * macOS's temporary directory is itself long, so `/tmp` is the last resort. Windows names pipes,
 * so there the endpoints stay in the home, where no temporary-file cleanup removes their keys.
 */
export function deriveMeshPaths(input: {
  readonly platform: NodeJS.Platform;
  readonly stateDir: string;
  readonly runtimeDir: string | undefined;
}): MeshPaths["Service"] {
  const at = (socketDir: string) => ({
    stateDir: NodePath.join(input.stateDir, "mesh"),
    controlPath: NodePath.join(socketDir, "mesh.sock"),
    ingressPath: NodePath.join(socketDir, "mesh-ingress.sock"),
  });
  if (input.platform === "win32") return at(NodePath.join(input.stateDir, "mesh-ipc"));
  const key = NodeCrypto.createHash("sha256").update(input.stateDir).digest("hex").slice(0, 16);
  const candidates = [input.runtimeDir, NodeOS.tmpdir(), "/tmp"]
    .filter((dir): dir is string => Boolean(dir))
    .map((dir) => NodePath.join(dir, `noli-mesh-${key}`));
  const socketDir =
    candidates.find(
      (dir) =>
        Buffer.byteLength(contextIngressPath(NodePath.join(dir, "mesh-ingress.sock"))) <=
        MAX_SOCKET_PATH_BYTES,
    ) ?? candidates.at(-1)!;
  return at(socketDir);
}

const make = Effect.gen(function* () {
  const config = yield* ServerConfig.ServerConfig;
  const fileSystem = yield* FileSystem.FileSystem;
  const paths = deriveMeshPaths({
    platform: yield* HostProcess.Platform,
    stateDir: config.stateDir,
    runtimeDir: (yield* HostProcess.Environment).XDG_RUNTIME_DIR,
  });
  // The helper refuses state and socket directories that are not owner-only.
  for (const directory of [paths.stateDir, NodePath.dirname(paths.controlPath)]) {
    yield* fileSystem.makeDirectory(directory, { recursive: true, mode: 0o700 });
    yield* makeOwnerOnly(directory);
  }
  return MeshPaths.of(paths);
});

export const layer = Layer.effect(MeshPaths, make);
