// oxlint-disable effecttsgo/node-builtin-import -- the endpoints are node:net and node:tls listeners and the files beside them.
import * as Clock from "effect/Clock";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import * as NodeFSP from "node:fs/promises";
import * as NodeNet from "node:net";
import * as NodePath from "node:path";
import * as NodeTls from "node:tls";

import { claimWindowsDirectory } from "../ownerOnlyDirectory.ts";
import { mintDockerCertificates } from "./dockerCertificates.ts";

/**
 * Where a thread's Docker clients reach its proxy: a socket only this user can open, or on Windows
 * a loopback port that lets in only the holder of a key made for the thread. A pipe Node listens
 * on can't be closed to other accounts, nor carry the end of a client's input (`docker run -i`).
 */
export interface ThreadEndpoint {
  /** The socket's path; on Windows the address as `DOCKER_HOST` has it. */
  readonly address: string;
  /** What a client needs beside `DOCKER_HOST` to be let in. */
  readonly credentials: Readonly<Record<string, string>>;
  /** Stops listening and removes its files; open connections are the caller's to end. */
  readonly close: Effect.Effect<void>;
}

class DockerEndpointError extends Schema.TaggedError<DockerEndpointError>()("DockerEndpointError", {
  cause: Schema.Defect(),
}) {
  override get message(): string {
    return "Could not open a thread's Docker endpoint.";
  }
}

const attempt = <A>(run: () => Promise<A>) =>
  Effect.tryPromise({ try: run, catch: (cause) => new DockerEndpointError({ cause }) });

/** An unauthenticated peer may hold a connection only this long. */
const HANDSHAKE_TIMEOUT_MS = 10_000;

type Accept = (socket: NodeNet.Socket) => void;

const started = (server: NodeNet.Server, listen: () => void) =>
  new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.once("listening", () => {
      server.off("error", reject);
      server.on("error", () => undefined);
      resolve();
    });
    listen();
  });

const removeQuietly = (path: string) =>
  Effect.promise(() => NodeFSP.rm(path, { recursive: true, force: true }).catch(() => undefined));

/** The socket and the two folders above it, all this user's alone. */
export const openUnixEndpoint = (path: string, accept: Accept) =>
  attempt(async (): Promise<ThreadEndpoint> => {
    await NodeFSP.mkdir(NodePath.dirname(path), { recursive: true, mode: 0o700 });
    await NodeFSP.chmod(NodePath.dirname(NodePath.dirname(path)), 0o700);
    await NodeFSP.chmod(NodePath.dirname(path), 0o700);
    await NodeFSP.rm(path, { force: true });
    const server = NodeNet.createServer({ allowHalfOpen: true });
    server.on("connection", accept);
    await started(server, () => server.listen(path));
    await NodeFSP.chmod(path, 0o600);
    return {
      address: path,
      credentials: {},
      close: Effect.sync(() => server.close()).pipe(Effect.andThen(removeQuietly(path))),
    };
  });

/** Makes the folder the threads' keys go in this user's alone, or fails: nothing else guards them. */
export const claimEndpointFolder = Effect.fn("DockerThreadEndpoint.claimFolder")(function* (
  folder: string,
) {
  yield* attempt(() => NodeFSP.mkdir(folder, { recursive: true }));
  yield* claimWindowsDirectory(folder);
});

/** `folder` is the thread's own, made here inside a claimed one, whose access list it inherits. */
export const openLoopbackEndpoint = Effect.fn("DockerThreadEndpoint.openLoopback")(function* (
  folder: string,
  accept: Accept,
) {
  const now = yield* Clock.currentTimeMillis;
  return yield* attempt(async (): Promise<ThreadEndpoint> => {
    const { ca, server: own, client } = await mintDockerCertificates(now);
    await NodeFSP.rm(folder, { recursive: true, force: true });
    await NodeFSP.mkdir(folder);
    const options: NodeTls.TlsOptions & NodeNet.ServerOpts = {
      ...own,
      ca: [ca],
      requestCert: true,
      rejectUnauthorized: true,
      handshakeTimeout: HANDSHAKE_TIMEOUT_MS,
      allowHalfOpen: true,
    };
    // Called only for a client whose certificate this thread's authority signed. A handshake that
    // was under way when the endpoint closed still finishes, and must not be served.
    let open = true;
    const server = NodeTls.createServer(options, (socket) => {
      if (open) accept(socket);
      else socket.destroy();
    });
    const stop = () => {
      open = false;
      server.close();
    };
    try {
      await Promise.all([
        NodeFSP.writeFile(NodePath.join(folder, "ca.pem"), ca),
        NodeFSP.writeFile(NodePath.join(folder, "cert.pem"), client.cert),
        NodeFSP.writeFile(NodePath.join(folder, "key.pem"), client.key, { mode: 0o600 }),
      ]);
      await started(server, () => server.listen(0, "127.0.0.1"));
    } catch (error) {
      stop();
      await NodeFSP.rm(folder, { recursive: true, force: true }).catch(() => undefined);
      throw error;
    }
    const { port } = server.address() as NodeNet.AddressInfo;
    return {
      address: `tcp://127.0.0.1:${port}`,
      credentials: { DOCKER_TLS_VERIFY: "1", DOCKER_CERT_PATH: folder },
      close: Effect.sync(stop).pipe(Effect.andThen(removeQuietly(folder))),
    };
  });
});
