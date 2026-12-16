// oxlint-disable effecttsgo/node-builtin-import -- the ingress is a node:net Unix socket handed to the node:http server.
import * as NodeFS from "node:fs";
import type * as NodeHttp from "node:http";
import * as NodeNet from "node:net";

import * as NodeHttpServerRequest from "@effect/platform-node/NodeHttpServerRequest";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import type { HttpServerRequest } from "effect/http";

import * as MeshPaths from "./MeshPaths.ts";
import * as MeshPresence from "./MeshPresence.ts";

const PREFACE_LIMIT_BYTES = 1024;
const PREFACE_TIMEOUT_MS = 3_000;

/** A paired controller, named by the helper after it verified the controller's pinned key. */
export interface MeshPeer {
  /** SHA-256 of the controller's public key: 64 lowercase hex characters. */
  readonly controllerId: string;
  /**
   * The grant's role when the helper registered this connection. Changing the role closes the
   * connection, so it is current. Absent from a helper older than Mesh Core 0.2.0-rc.2.
   */
  readonly role?: string;
  /**
   * The grant's persisted generation. Pairing again changes it and closes the connection, so it
   * is current. Absent from a helper older than Mesh Core 0.2.0-rc.7.
   */
  readonly generation?: string;
  /**
   * The controller bridged this connection to something other than itself (its loopback forward
   * port, which any local program can open). Such a connection is still this controller's, but
   * nothing is granted on its identity alone: only bearer-authenticated traffic. Fixed for the
   * socket. Absent from a controller older than Mesh Core 0.2.0-rc.8.
   */
  readonly forwarded?: true;
}

/** Whether a grant's role lets its controller link an environment here: full control only. */
export const meshRoleMayLink = (role: string | undefined) =>
  role === "control" || role === "control_fleet_sync";

const MESH_SESSION_SUBJECT_PREFIX = "mesh:";

/** The subject of the one session a server keeps for a paired controller. */
export const meshSessionSubject = (peer: MeshPeer) =>
  `${MESH_SESSION_SUBJECT_PREFIX}${peer.controllerId}`;

/**
 * Whether a session may be used on a connection. An ingress connection carries only the session
 * issued to its own controller; that session is worthless anywhere else, loopback included.
 */
export const sessionAdmitted = (peer: Option.Option<MeshPeer>, subject: string) =>
  Option.match(peer, {
    onNone: () => !subject.startsWith(MESH_SESSION_SUBJECT_PREFIX),
    onSome: (controller) => subject === meshSessionSubject(controller),
  });

/**
 * Whether an MCP client session may be used on a connection. A link approved by a Mesh grant is
 * accepted only through the ingress, from that controller, while its grant keeps the generation
 * it was issued under and full control; any other MCP session only off the ingress.
 */
export const mcpSessionAdmitted = (
  peer: Option.Option<MeshPeer>,
  session: {
    readonly subject: string;
    readonly peerLink?: true;
    readonly meshControllerId?: string;
    readonly meshGeneration?: string;
  },
) =>
  Option.match(peer, {
    onNone: () => session.meshControllerId === undefined && sessionAdmitted(peer, session.subject),
    onSome: (controller) =>
      session.peerLink === true &&
      session.meshControllerId === controller.controllerId &&
      session.meshGeneration !== undefined &&
      session.meshGeneration.length > 0 &&
      session.meshGeneration === controller.generation &&
      meshRoleMayLink(controller.role),
  });

const Preface = Schema.fromJsonString(
  Schema.Struct({
    version: Schema.Literal(1),
    controller_id: Schema.String.check(Schema.isPattern(/^[0-9a-f]{64}$/)),
    role: Schema.optionalKey(Schema.String),
    generation: Schema.optionalKey(Schema.String),
    // Only `true`: the helper omits the key otherwise, so any other value is not the helper.
    forwarded: Schema.optionalKey(Schema.Literal(true)),
  }),
);
const decodePreface = Schema.decodeUnknownOption(Preface);

export class MeshIngressBindError extends Schema.TaggedError<MeshIngressBindError>()(
  "MeshIngressBindError",
  { path: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return "Could not open the Noli Mesh ingress socket.";
  }
}

export class MeshIngress extends Context.Service<
  MeshIngress,
  {
    /**
     * The controller behind `request`, when its connection came through the helper's ingress.
     * Nothing a client sends can set this: only the helper's preface on that socket does.
     */
    readonly peerOf: (request: HttpServerRequest.HttpServerRequest) => Option.Option<MeshPeer>;
    /** Serves ingress connections with the server's own HTTP stack. Call once, before listening. */
    readonly attach: (server: NodeHttp.Server) => void;
    /** A controller's ingress connection closed: the helper ends them all when a grant is revoked. */
    readonly disconnects: Stream.Stream<MeshPeer>;
    /** Closes every live ingress connection of a controller now, as when its grant goes. */
    readonly closeController: (controllerId: string) => Effect.Effect<void>;
  }
>()("noli/mesh/MeshIngress") {}

const make = Effect.gen(function* () {
  const paths = yield* MeshPaths.MeshPaths;
  const presence = yield* MeshPresence.MeshPresence;
  const peers = new WeakMap<NodeNet.Socket, MeshPeer>();
  const live = new Map<string, Set<NodeNet.Socket>>();
  const disconnects = yield* PubSub.sliding<MeshPeer>(64);
  const publish = Effect.runForkWith(yield* Effect.context<never>());
  let httpServer: NodeHttp.Server | undefined;

  const accept = (socket: NodeNet.Socket) => {
    let received = Buffer.alloc(0);
    // A connection that never sends its preface is not the helper.
    socket.setTimeout(PREFACE_TIMEOUT_MS, () => socket.destroy());
    const onData = (chunk: Buffer) => {
      received = Buffer.concat([received, chunk]);
      const newline = received.indexOf(0x0a);
      if (newline < 0) {
        if (received.length > PREFACE_LIMIT_BYTES) socket.destroy();
        return;
      }
      socket.setTimeout(0);
      socket.off("data", onData);
      const preface = decodePreface(received.subarray(0, newline).toString("utf8"));
      if (Option.isNone(preface) || newline > PREFACE_LIMIT_BYTES || httpServer === undefined) {
        socket.destroy();
        return;
      }
      const { controller_id: controllerId, role, generation, forwarded } = preface.value;
      const peer: MeshPeer = {
        controllerId,
        ...(role === undefined ? {} : { role }),
        ...(generation === undefined ? {} : { generation }),
        ...(forwarded === undefined ? {} : { forwarded }),
      };
      peers.set(socket, peer);
      const sockets = live.get(peer.controllerId) ?? new Set();
      live.set(peer.controllerId, sockets.add(socket));
      publish(presence.connected(peer.controllerId));
      socket.once("close", () => {
        sockets.delete(socket);
        if (sockets.size === 0 && live.get(peer.controllerId) === sockets) {
          live.delete(peer.controllerId);
        }
        publish(PubSub.publish(disconnects, peer));
        publish(presence.disconnected(peer.controllerId));
      });
      // Only the preface is consumed here: the bytes after it are already the controller's
      // HTTP request and go back in front of the stream for the HTTP parser.
      const rest = received.subarray(newline + 1);
      if (rest.length > 0) socket.unshift(rest);
      httpServer.emit("connection", socket);
    };
    socket.on("data", onData);
    socket.once("error", () => socket.destroy());
  };

  yield* Effect.acquireRelease(
    Effect.callback<NodeNet.Server, MeshIngressBindError>((resume) => {
      // A socket file left by an unclean exit would make the bind fail.
      NodeFS.rmSync(paths.ingressPath, { force: true });
      const listener = NodeNet.createServer(accept);
      listener.once("error", (cause) =>
        resume(Effect.fail(new MeshIngressBindError({ path: paths.ingressPath, cause }))),
      );
      listener.listen(paths.ingressPath, () => {
        // The directory is already owner-only; this keeps the socket itself owner-only too.
        NodeFS.chmodSync(paths.ingressPath, 0o600);
        resume(Effect.succeed(listener));
      });
    }),
    (listener) =>
      Effect.sync(() => {
        listener.close();
        NodeFS.rmSync(paths.ingressPath, { force: true });
      }),
  );

  return MeshIngress.of({
    peerOf: (request) =>
      Option.fromNullishOr(peers.get(NodeHttpServerRequest.toIncomingMessage(request).socket)),
    attach: (server) => {
      httpServer = server;
    },
    disconnects: Stream.fromPubSub(disconnects),
    closeController: Effect.fn("MeshIngress.closeController")((controllerId: string) =>
      Effect.sync(() => {
        for (const socket of live.get(controllerId) ?? []) socket.destroy();
      }),
    ),
  });
});

export const layer = Layer.effect(MeshIngress, make);

/** For a process that is not the server: no connection of its own comes through the ingress. */
export const layerNone = Layer.succeed(
  MeshIngress,
  MeshIngress.of({
    peerOf: () => Option.none(),
    attach: () => {},
    disconnects: Stream.never,
    closeController: Effect.fn("MeshIngress.closeController")(function* () {}),
  }),
);
