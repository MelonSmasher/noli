import * as NodeNet from "node:net";

import { expect, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as MeshControl from "./MeshControl.ts";
import * as MeshControlTestkit from "./MeshControl.testkit.ts";
import * as MeshForward from "./MeshForward.ts";

it.live("marks every stream it bridges from its loopback port as forwarded", () =>
  Effect.gen(function* () {
    const dialled = yield* Deferred.make<MeshControl.DialOptions>();
    // The dial is refused once seen, so the bridge closes the client and nothing is left open.
    const layer = MeshForward.layer.pipe(
      Layer.provide(
        MeshControlTestkit.layer(Effect.die("status is not reached"), {
          dial: (_instanceId, options) =>
            Deferred.succeed(dialled, options).pipe(
              Effect.andThen(Effect.fail(new MeshControl.MeshHelperUnavailableError({}))),
            ),
        }),
      ),
    );
    yield* Effect.gen(function* () {
      const forward = yield* MeshForward.MeshForward;
      const port = yield* forward.portFor("server");
      const client = NodeNet.connect(port, "127.0.0.1");
      yield* Effect.addFinalizer(() => Effect.sync(() => client.destroy()));
      expect(yield* Deferred.await(dialled)).toEqual({ forwarded: true });
    }).pipe(Effect.provide(layer));
  }).pipe(Effect.scoped),
);
