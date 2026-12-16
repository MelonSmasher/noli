import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";

import * as MeshIngress from "./MeshIngress.ts";

/**
 * An ingress that names a request's controller from the `header` request header, its grant's
 * role from `<header>-role` and a forwarded connection from `<header>-forwarded` when present,
 * standing in for the helper's preface on the ingress socket. Nothing disconnects.
 */
export const layerHeader = (header: string) =>
  Layer.succeed(
    MeshIngress.MeshIngress,
    MeshIngress.MeshIngress.of({
      peerOf: (request) =>
        Option.map(
          Option.fromNullishOr(request.headers[header]),
          (controllerId): MeshIngress.MeshPeer => {
            const role = request.headers[`${header}-role`];
            const forwarded = request.headers[`${header}-forwarded`] !== undefined;
            return {
              controllerId,
              ...(role === undefined ? {} : { role }),
              ...(forwarded ? { forwarded: true as const } : {}),
            };
          },
        ),
      attach: () => {},
      disconnects: Stream.never,
      closeController: () => Effect.void,
    }),
  );
