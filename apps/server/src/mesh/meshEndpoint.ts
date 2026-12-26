// oxlint-disable effecttsgo/node-builtin-import -- the helper's local IPC is node:net sockets, named pipes and the key files that name them.
/**
 * Where Noli and the Mesh helper meet on this machine. Every endpoint is named by a path. On Unix
 * that is the socket itself. On Windows the listener writes a random key to a file at that path and
 * listens on a named pipe called after the path and the key, so another account can neither predict
 * nor take the name. This is Mesh Core's contract (`internal/desktop/pipe_name.go`).
 */
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodeNet from "node:net";

import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

const PIPE_KEY = /^[0-9a-f]{32}$/;

export class MeshIngressBindError extends Schema.TaggedError<MeshIngressBindError>()(
  "MeshIngressBindError",
  { path: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return "Could not open the Noli Mesh ingress socket.";
  }
}

/** The endpoint's key file is missing, still empty, or not a key: nothing listens there. */
export class MeshEndpointClosedError extends Schema.TaggedError<MeshEndpointClosedError>()(
  "MeshEndpointClosedError",
  { path: Schema.String, cause: Schema.optional(Schema.Defect()) },
) {
  override get message(): string {
    return "The Noli Mesh helper is not listening.";
  }
}

/** `endpoint` exactly as the helper is given it: the digest covers its bytes. */
export const meshPipeName = (endpoint: string, key: string) =>
  `\\\\.\\pipe\\noli-${NodeCrypto.createHash("sha256").update(endpoint, "utf8").digest("hex")}-${key}`;

/** What `node:net` connects to for the listener at `endpoint`. */
export const meshEndpointAddress = Effect.fnUntraced(function* (endpoint: string) {
  if (!(yield* HostProcess.isWindows)) return endpoint;
  const key = (yield* Effect.tryPromise({
    try: () => NodeFSP.readFile(endpoint, "utf8"),
    catch: (cause) => new MeshEndpointClosedError({ path: endpoint, cause }),
  })).trim();
  if (!PIPE_KEY.test(key)) return yield* new MeshEndpointClosedError({ path: endpoint });
  return meshPipeName(endpoint, key);
});

/** The address to listen on, and the steps that publish `endpoint` once something does. */
export const claimMeshEndpoint = (platform: NodeJS.Platform, endpoint: string) => {
  const key = NodeCrypto.randomBytes(16).toString("hex");
  // Left by an unclean exit: a socket file would make the bind fail, a key file name a dead pipe.
  const withdraw = () => NodeFS.rmSync(endpoint, { force: true });
  return platform === "win32"
    ? {
        address: meshPipeName(endpoint, key),
        publish: () => NodeFS.writeFileSync(endpoint, key, { flag: "wx" }),
        withdraw,
      }
    : {
        address: endpoint,
        // The directory is already owner-only; this keeps the socket itself owner-only too.
        publish: () => NodeFS.chmodSync(endpoint, 0o600),
        withdraw,
      };
};

/** Listens at `endpoint` for the helper until the scope closes. */
export const listenAtMeshEndpoint = Effect.fn("meshEndpoint.listen")(function* (
  endpoint: string,
  accept: (socket: NodeNet.Socket) => void,
) {
  const { address, publish, withdraw } = claimMeshEndpoint(yield* HostProcess.Platform, endpoint);
  yield* Effect.acquireRelease(
    Effect.callback<NodeNet.Server, MeshIngressBindError>((resume) => {
      const failed = (cause: unknown) =>
        resume(Effect.fail(new MeshIngressBindError({ path: endpoint, cause })));
      withdraw();
      const listener = NodeNet.createServer(accept);
      listener.once("error", failed);
      listener.listen(address, () => {
        try {
          publish();
        } catch (cause) {
          listener.close();
          return failed(cause);
        }
        resume(Effect.succeed(listener));
      });
    }),
    (listener) =>
      Effect.sync(() => {
        listener.close();
        withdraw();
      }),
  );
});
