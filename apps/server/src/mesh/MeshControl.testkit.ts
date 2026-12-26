import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as MeshControl from "./MeshControl.ts";
import * as MeshForward from "./MeshForward.ts";

type Shape = MeshControl.MeshControl["Service"];

const unavailable = () => Effect.fail(new MeshControl.MeshHelperUnavailableError({}));

/**
 * A helper that reports `status` and reaches no server: it accepts every request, its status
 * never changes, and pairing or dialing fails as if the helper were down. `overrides` replace any
 * of these.
 */
export const layer = (
  status: Effect.Effect<MeshControl.HelperStatus, MeshControl.MeshControlError>,
  overrides: Partial<Shape> = {},
) =>
  Layer.succeed(
    MeshControl.MeshControl,
    MeshControl.MeshControl.of({
      request: () => Effect.succeed(null),
      status,
      statusAfter: () => status,
      startPairing: unavailable,
      dial: unavailable,
      sshInfo: unavailable,
      sshDial: unavailable,
      contextRequest: unavailable,
      statusWait: (afterSeq) =>
        afterSeq === 0
          ? Effect.map(status, (current) => ({ seq: 1, status: current }))
          : Effect.never,
      ...overrides,
    }),
  );

/** No helper and no forward ports: for tests whose links never go over Mesh. */
export const layerNoMesh = Layer.merge(
  layer(unavailable()),
  Layer.mock(MeshForward.MeshForward)({}),
);
