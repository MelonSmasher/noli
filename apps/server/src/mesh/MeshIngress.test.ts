// oxlint-disable effecttsgo/node-builtin-import -- the tests drive the ingress socket with real node:net and node:http peers in a temp dir.
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import type { MeshStatus } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import { HttpServerRequest, HttpServerResponse } from "effect/http";

import * as MeshIngress from "./MeshIngress.ts";
import * as MeshPaths from "./MeshPaths.ts";
import * as MeshPresence from "./MeshPresence.ts";

const REVOKED = "a".repeat(64);
const KEPT = "b".repeat(64);

const layerPaths = Layer.effect(
  MeshPaths.MeshPaths,
  Effect.acquireRelease(
    Effect.sync(() => NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-ingress-"))),
    (directory) => Effect.sync(() => NodeFS.rmSync(directory, { recursive: true, force: true })),
  ).pipe(
    Effect.map((directory) =>
      MeshPaths.MeshPaths.of({
        stateDir: directory,
        controlPath: NodePath.join(directory, "mesh.sock"),
        ingressPath: NodePath.join(directory, "ingress.sock"),
      }),
    ),
  ),
);

const layerIngress = MeshIngress.layer.pipe(
  Layer.provideMerge(
    Layer.unwrap(
      Effect.map(MeshPaths.MeshPaths, (paths) =>
        MeshPresence.layerAt(NodePath.join(paths.stateDir, "mesh-presence.json")),
      ),
    ).pipe(Layer.provide(NodeServices.layer)),
  ),
  Layer.provideMerge(layerPaths),
);

const pairedStatus: MeshStatus = {
  available: true,
  enabled: true,
  state: "online",
  authUrl: null,
  error: null,
  instanceId: "this-machine",
  name: "this-machine",
  peers: [],
  servers: [],
  controllers: [REVOKED, KEPT].map((controllerId) => ({
    controllerId,
    name: "Same name",
    createdMs: 0,
    role: "control",
  })),
  pairings: [],
};

/** A connection the helper hands in for `controllerId`, after one request answered on it. */
const connectAs = (ingressPath: string, controllerId: string) =>
  Effect.callback<NodeNet.Socket>((resume) => {
    const socket = NodeNet.createConnection(ingressPath, () =>
      socket.write(
        `${JSON.stringify({ version: 1, controller_id: controllerId })}\nGET / HTTP/1.1\r\nhost: mesh.invalid\r\n\r\n`,
      ),
    );
    socket.once("data", () => resume(Effect.succeed(socket)));
  });

const closed = (socket: NodeNet.Socket) =>
  Effect.callback<void>((resume) => {
    if (socket.destroyed || socket.readableEnded) return resume(Effect.void);
    socket.once("close", () => resume(Effect.void));
  });

it.live("revoking a controller closes its live connections at once, and no one else's", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const ingress = yield* MeshIngress.MeshIngress;
      const paths = yield* MeshPaths.MeshPaths;
      // Keep-alive: the connection stays open after its request, as a client's sockets do.
      const server = NodeHttp.createServer({ keepAlive: true }, (_request, response) =>
        response.end("ok"),
      );
      yield* Effect.addFinalizer(() => Effect.sync(() => server.closeAllConnections()));
      ingress.attach(server);

      const revoked = yield* connectAs(paths.ingressPath, REVOKED);
      const kept = yield* connectAs(paths.ingressPath, KEPT);
      yield* Effect.addFinalizer(() => Effect.sync(() => kept.destroy()));

      yield* ingress.closeController(REVOKED);
      yield* closed(revoked);
      expect(revoked.destroyed || revoked.readableEnded).toBe(true);
      expect(kept.destroyed).toBe(false);
    }),
  ).pipe(Effect.provide(layerIngress)),
);

it.live("an ingress connection is presence until it closes, then last seen", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const ingress = yield* MeshIngress.MeshIngress;
      const paths = yield* MeshPaths.MeshPaths;
      const presence = yield* MeshPresence.MeshPresence;
      const server = NodeHttp.createServer({ keepAlive: true }, (_request, response) =>
        response.end("ok"),
      );
      yield* Effect.addFinalizer(() => Effect.sync(() => server.closeAllConnections()));
      ingress.attach(server);

      const leaving = yield* connectAs(paths.ingressPath, REVOKED);
      const staying = yield* connectAs(paths.ingressPath, KEPT);
      yield* Effect.addFinalizer(() => Effect.sync(() => staying.destroy()));
      const connected = (yield* presence.snapshot(pairedStatus)).controllers;
      expect(connected.map((controller) => controller.connected)).toEqual([true, true]);

      leaving.destroy();
      const [gone, kept] = yield* presence.changes.pipe(
        Stream.mapEffect(() => presence.snapshot(pairedStatus)),
        Stream.map((snapshot) => snapshot.controllers),
        Stream.filter((controllers) => controllers[0]?.connected === false),
        Stream.runHead,
        Effect.map((found) => (found._tag === "Some" ? found.value : [])),
      );
      expect(gone).toMatchObject({ connected: false, lastSeenMs: expect.any(Number) });
      expect(kept).toMatchObject({ connected: true, lastSeenMs: null });
    }),
  ).pipe(Effect.provide(layerIngress)),
);

it.live(
  "a forwarded connection keeps its mark for every request, and a malformed mark is refused",
  () =>
    Effect.scoped(
      Effect.gen(function* () {
        const ingress = yield* MeshIngress.MeshIngress;
        const paths = yield* MeshPaths.MeshPaths;
        const handler = yield* NodeHttpServer.makeHandler(
          Effect.map(HttpServerRequest.HttpServerRequest, (request) =>
            HttpServerResponse.text(
              Option.match(ingress.peerOf(request), {
                onNone: () => "local;",
                onSome: (peer) => (peer.forwarded === true ? "forwarded;" : "direct;"),
              }),
            ),
          ),
          { scope: yield* Scope.Scope },
        );
        const server = NodeHttp.createServer({ keepAlive: true }, handler);
        yield* Effect.addFinalizer(() => Effect.sync(() => server.closeAllConnections()));
        ingress.attach(server);
        // Two requests on one connection, the second closing it; answers are read to the close.
        const answers = (preface: object) =>
          Effect.callback<string>((resume) => {
            let received = "";
            const socket = NodeNet.createConnection(paths.ingressPath, () =>
              socket.write(
                `${JSON.stringify(preface)}\nGET / HTTP/1.1\r\nhost: mesh.invalid\r\n\r\nGET / HTTP/1.1\r\nhost: mesh.invalid\r\nconnection: close\r\n\r\n`,
              ),
            );
            socket.on("data", (chunk) => (received += chunk.toString("utf8")));
            socket.once("close", () => resume(Effect.succeed(received)));
          });
        const marks = (received: string) => received.match(/(forwarded|direct|local);/g) ?? [];

        const preface = { version: 1, controller_id: KEPT, role: "control" };
        expect(marks(yield* answers({ ...preface, forwarded: true }))).toEqual([
          "forwarded;",
          "forwarded;",
        ]);
        expect(marks(yield* answers(preface))).toEqual(["direct;", "direct;"]);
        // Only the helper writes the preface, and it never writes false: anything else is refused.
        expect(yield* answers({ ...preface, forwarded: false })).toBe("");
        expect(yield* answers({ ...preface, forwarded: "yes" })).toBe("");
      }),
    ).pipe(Effect.provide(layerIngress)),
);
