// @effect-diagnostics nodeBuiltinImport:off
import * as NodeNet from "node:net";

import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";

import * as MeshControl from "./MeshControl.ts";

export class MeshForwardBindError extends Schema.TaggedError<MeshForwardBindError>()(
  "MeshForwardBindError",
  { cause: Schema.Defect() },
) {
  override get message(): string {
    return "Could not open a local port for the paired server.";
  }
}

/**
 * Carries this machine's ordinary HTTP and WebSocket traffic to a paired server. Each paired
 * server gets a loopback port; every connection to it becomes one stream the helper dials to
 * that server. The port is not a credential: the server still demands the session it issued
 * for this device's Mesh identity, so another local program reaching the port gets nothing.
 */
export class MeshForward extends Context.Service<
  MeshForward,
  {
    readonly portFor: (instanceId: string) => Effect.Effect<number, MeshForwardBindError>;
    readonly close: (instanceId: string) => Effect.Effect<void>;
  }
>()("noli/mesh/MeshForward") {}

const make = Effect.gen(function* () {
  const control = yield* MeshControl.MeshControl;
  const runFork = Effect.runForkWith(yield* Effect.context<never>());
  const listeners = new Map<string, NodeNet.Server>();
  const lock = yield* Semaphore.make(1);

  const bridge = (instanceId: string) => (client: NodeNet.Socket) => {
    client.once("error", () => client.destroy());
    runFork(
      control.dial(instanceId).pipe(
        Effect.match({
          // Said in HTTP, so whoever opened the port reads why instead of a reset connection.
          onFailure: (error) =>
            error._tag === "MeshHelperDeniedError"
              ? void client.end(
                  `HTTP/1.1 403 Forbidden\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: ${Buffer.byteLength(error.message)}\r\nconnection: close\r\n\r\n${error.message}`,
                )
              : void client.destroy(),
          onSuccess: (upstream) => {
            upstream.once("error", () => upstream.destroy());
            upstream.once("close", () => client.destroy());
            client.once("close", () => upstream.destroy());
            upstream.pipe(client);
            client.pipe(upstream);
          },
        }),
      ),
    );
  };

  const listen = (instanceId: string) =>
    Effect.callback<NodeNet.Server, MeshForwardBindError>((resume) => {
      // Paused until the stream is dialled, so nothing is read before there is somewhere to send it.
      const listener = NodeNet.createServer({ pauseOnConnect: true }, bridge(instanceId));
      listener.once("error", (cause) => resume(Effect.fail(new MeshForwardBindError({ cause }))));
      listener.listen(0, "127.0.0.1", () => resume(Effect.succeed(listener)));
    });

  yield* Effect.addFinalizer(() =>
    Effect.sync(() => {
      for (const listener of listeners.values()) listener.close();
      listeners.clear();
    }),
  );

  return MeshForward.of({
    portFor: Effect.fn("MeshForward.portFor")(
      function* (instanceId) {
        const listener = listeners.get(instanceId) ?? (yield* listen(instanceId));
        listeners.set(instanceId, listener);
        return (listener.address() as NodeNet.AddressInfo).port;
      },
      (effect) => lock.withPermits(1)(effect),
    ),
    close: Effect.fn("MeshForward.close")(function (instanceId) {
      return Effect.sync(() => {
        listeners.get(instanceId)?.close();
        listeners.delete(instanceId);
      });
    }),
  });
});

export const layer = Layer.effect(MeshForward, make);
