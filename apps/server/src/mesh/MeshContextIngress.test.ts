// oxlint-disable effecttsgo/node-builtin-import -- the tests drive the context socket with a real node:net client in a temp dir.
import * as NodeFS from "node:fs";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { expect, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as MeshContextIngress from "./MeshContextIngress.ts";
import * as MeshPaths from "./MeshPaths.ts";

const PEER = "p".repeat(64);
const interrupted = Deferred.makeUnsafe<void>();
const started = Deferred.makeUnsafe<void>();

const layerPaths = Layer.effect(
  MeshPaths.MeshPaths,
  Effect.acquireRelease(
    Effect.sync(() => NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-context-"))),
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

const layerHandler = Layer.succeed(
  MeshContextIngress.MeshContextHandler,
  MeshContextIngress.MeshContextHandler.of({
    handle: (peerId, request) => {
      switch (request.reference_id) {
        case "deny":
          return Effect.fail(new MeshContextIngress.MeshContextRefusal({ reason: "denied" }));
        case "down":
          return Effect.fail(new MeshContextIngress.MeshContextRefusal({ reason: "unavailable" }));
        case "hold":
          return Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Effect.never),
            Effect.onInterrupt(() => Deferred.succeed(interrupted, undefined)),
          );
        default:
          return Effect.succeed({ peerId, op: request.op });
      }
    },
  }),
);

/**
 * Everything the endpoint writes back before it closes the connection. With `cancelOnceStarted`,
 * the helper sends one more byte once the handler has started.
 */
const exchange = (request: string, cancelOnceStarted = false) =>
  Effect.gen(function* () {
    const paths = yield* MeshPaths.MeshPaths;
    let received = "";
    const socket = NodeNet.createConnection(MeshPaths.contextIngressPath(paths.ingressPath), () =>
      socket.write(request),
    );
    socket.on("data", (chunk) => {
      received += chunk.toString("utf8");
    });
    socket.once("error", () => socket.destroy());
    const closed = Promise.withResolvers<string>();
    socket.once("close", () => closed.resolve(received));
    if (cancelOnceStarted) {
      yield* Deferred.await(started);
      socket.write("x");
    }
    return yield* Effect.promise(() => closed.promise);
  });

const requestLine = (referenceId: string, extra: Record<string, unknown> = {}) =>
  `${JSON.stringify({ peer_id: PEER, payload: { op: "check", reference_id: referenceId, ...extra } })}\n`;

const layer = MeshContextIngress.layer.pipe(
  Layer.provideMerge(layerPaths),
  Layer.provide(layerHandler),
);

it.layer(layer)("the helper's context socket", (it) => {
  it.effect("answers with the value, or one of the two refusals Mesh Core relays", () =>
    Effect.gen(function* () {
      const answered = yield* exchange(requestLine("a"));
      expect(JSON.parse(answered)).toEqual({ ok: true, value: { peerId: PEER, op: "check" } });
      expect(yield* exchange(requestLine("deny"))).toBe(
        '{"ok":false,"error":"context request denied"}\n',
      );
      expect(yield* exchange(requestLine("down"))).toBe(
        '{"ok":false,"error":"context request unavailable"}\n',
      );
    }),
  );

  it.effect("closes without an answer on a request line over 32 KiB or an unknown field", () =>
    Effect.gen(function* () {
      const long = requestLine("a", { before: "x".repeat(33 * 1024) });
      expect(yield* exchange(long)).toBe("");
      expect(yield* exchange(requestLine("a", { path: "/" }))).toBe("");
    }),
  );

  it.effect("stops the request when the helper sends a byte after it", () =>
    Effect.gen(function* () {
      const answer = yield* exchange(requestLine("hold"), true);
      yield* Deferred.await(interrupted);
      expect(answer).toBe("");
    }),
  );
});
