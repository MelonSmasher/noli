// oxlint-disable effecttsgo/node-builtin-import -- the tests drive the ingress socket with real node:net and node:http peers in a temp dir.
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as MeshIngress from "./MeshIngress.ts";
import * as MeshPaths from "./MeshPaths.ts";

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
  ).pipe(Effect.provide(MeshIngress.layer.pipe(Layer.provideMerge(layerPaths)))),
);
