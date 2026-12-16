// oxlint-disable effecttsgo/node-builtin-import -- the context endpoint is a node:net Unix socket the helper dials.
import * as NodeFS from "node:fs";
import * as NodeNet from "node:net";

import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FiberSet from "effect/FiberSet";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import { MeshIngressBindError } from "./MeshIngress.ts";
import * as MeshPaths from "./MeshPaths.ts";

// Mesh Core's own bounds: its preface is far smaller, and it reads at most 128 KiB back.
export const MAX_CONTEXT_REQUEST_LINE_BYTES = 32 * 1024;
export const MAX_CONTEXT_RESPONSE_LINE_BYTES = 128 * 1024;
const MAX_ACTIVE_CONTEXT_REQUESTS = 64;
const REQUEST_TIMEOUT_MS = 3_000;
const HANDLER_TIMEOUT = Duration.seconds(12);

/** The four scoped operations Mesh Core relays; it refuses any other key. */
export const MeshContextRequest = Schema.Union([
  Schema.Struct({
    op: Schema.Literals(["inspect", "check", "confirm"]),
    reference_id: Schema.String,
  }),
  Schema.Struct({
    op: Schema.Literal("read"),
    reference_id: Schema.String,
    before: Schema.optionalKey(Schema.NullOr(Schema.String)),
    limit: Schema.optionalKey(Schema.NullOr(Schema.Number)),
  }),
]);
export type MeshContextRequest = typeof MeshContextRequest.Type;

const IngressLine = Schema.fromJsonString(
  Schema.Struct({
    /** The requesting server's instance id: the helper's TLS-pinned peer key, never a claim. */
    peer_id: Schema.String,
    payload: MeshContextRequest,
  }),
);
const decodeIngressLine = Schema.decodeUnknownOption(IngressLine, { onExcessProperty: "error" });

/** `unavailable` tells the requester that retrying may help; `denied` that it never will. */
export class MeshContextRefusal extends Schema.TaggedError<MeshContextRefusal>()(
  "MeshContextRefusal",
  { reason: Schema.Literals(["denied", "unavailable"]) },
) {}

/** Answers one scoped request. Interrupted when the requester goes away. */
export class MeshContextHandler extends Context.Service<
  MeshContextHandler,
  {
    readonly handle: (
      peerId: string,
      request: MeshContextRequest,
    ) => Effect.Effect<unknown, MeshContextRefusal>;
  }
>()("noli/mesh/MeshContextIngress/MeshContextHandler") {}

const DENIED = `${JSON.stringify({ ok: false, error: "context request denied" })}\n`;
const UNAVAILABLE = `${JSON.stringify({ ok: false, error: "context request unavailable" })}\n`;

const encodeContextAnswer = (exit: Exit.Exit<unknown, MeshContextRefusal>) => {
  if (Exit.isFailure(exit)) {
    const refusal = Option.getOrUndefined(Exit.findErrorOption(exit));
    return refusal?.reason === "denied" ? DENIED : UNAVAILABLE;
  }
  const line = `${JSON.stringify({ ok: true, value: exit.value })}\n`;
  return Buffer.byteLength(line) > MAX_CONTEXT_RESPONSE_LINE_BYTES ? DENIED : line;
};

/** The request line, or nothing when the connection is not a well-formed helper request. */
const readRequest = (socket: NodeNet.Socket) =>
  Effect.callback<Option.Option<{ readonly line: string; readonly rest: boolean }>>((resume) => {
    let received = Buffer.alloc(0);
    const finish = (result: Option.Option<{ readonly line: string; readonly rest: boolean }>) => {
      socket.off("data", onData);
      socket.off("end", onEnd);
      socket.setTimeout(0);
      socket.pause();
      resume(Effect.succeed(result));
    };
    const onEnd = () => finish(Option.none());
    const onData = (chunk: Buffer) => {
      received = Buffer.concat([received, chunk]);
      const newline = received.indexOf(0x0a);
      if (newline < 0) {
        if (received.length >= MAX_CONTEXT_REQUEST_LINE_BYTES) finish(Option.none());
        return;
      }
      if (newline + 1 > MAX_CONTEXT_REQUEST_LINE_BYTES) return finish(Option.none());
      finish(
        Option.some({
          line: received.subarray(0, newline).toString("utf8"),
          rest: received.length > newline + 1,
        }),
      );
    };
    socket.setTimeout(REQUEST_TIMEOUT_MS, () => finish(Option.none()));
    socket.on("data", onData);
    socket.once("end", onEnd);
    return Effect.sync(() => {
      socket.off("data", onData);
      socket.off("end", onEnd);
    });
  });

/** Any byte after the request, or the helper closing its end, cancels the request. */
const cancelled = (socket: NodeNet.Socket) =>
  Effect.callback<void>((resume) => {
    const done = () => resume(Effect.void);
    if (socket.readableEnded || socket.destroyed) return done();
    socket.once("data", done);
    socket.once("end", done);
    socket.once("close", done);
    socket.resume();
    return Effect.sync(() => {
      socket.off("data", done);
      socket.off("end", done);
      socket.off("close", done);
    });
  });

const make = Effect.gen(function* () {
  const paths = yield* MeshPaths.MeshPaths;
  const handler = yield* MeshContextHandler;
  const path = MeshPaths.contextIngressPath(paths.ingressPath);
  const connections = yield* FiberSet.make<void, never>();
  const runFork = yield* FiberSet.runtime(connections)<never>();
  let active = 0;

  const serve = Effect.fn("MeshContextIngress.serve")(
    function* (socket: NodeNet.Socket) {
      const request = yield* readRequest(socket);
      const decoded = Option.flatMap(request, ({ line }) => decodeIngressLine(line));
      if (Option.isNone(request) || Option.isNone(decoded) || request.value.rest) return;
      const { peer_id: peerId, payload } = decoded.value;
      const answer = yield* Effect.raceFirst(
        handler.handle(peerId, payload).pipe(
          Effect.timeoutOrElse({
            duration: HANDLER_TIMEOUT,
            orElse: () => Effect.fail(new MeshContextRefusal({ reason: "unavailable" })),
          }),
          Effect.exit,
          Effect.asSome,
        ),
        cancelled(socket).pipe(Effect.as(Option.none())),
      );
      if (Option.isNone(answer)) return;
      socket.end(encodeContextAnswer(answer.value));
    },
    (effect, socket) =>
      Effect.ensuring(
        effect,
        Effect.sync(() => socket.destroySoon()),
      ),
  );

  const accept = (socket: NodeNet.Socket) => {
    socket.once("error", () => socket.destroy());
    if (active >= MAX_ACTIVE_CONTEXT_REQUESTS) {
      socket.destroy();
      return;
    }
    active += 1;
    socket.once("close", () => {
      active -= 1;
    });
    runFork(serve(socket));
  };

  // The socket directory is owner-only, so only this user's helper reaches the endpoint.
  yield* Effect.acquireRelease(
    Effect.callback<NodeNet.Server, MeshIngressBindError>((resume) => {
      NodeFS.rmSync(path, { force: true });
      const listener = NodeNet.createServer(accept);
      listener.once("error", (cause) =>
        resume(Effect.fail(new MeshIngressBindError({ path, cause }))),
      );
      listener.listen(path, () => {
        NodeFS.chmodSync(path, 0o600);
        resume(Effect.succeed(listener));
      });
    }),
    (listener) =>
      Effect.sync(() => {
        listener.close();
        NodeFS.rmSync(path, { force: true });
      }),
  );
});

/** Serves the helper's scoped context requests on the ingress's `.context` sibling socket. */
export const layer = Layer.effectDiscard(make);
