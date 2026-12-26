import {
  FLEET_REPLICA_MAX_BODY_BYTES,
  FLEET_REPLICA_PATH,
  decodeFleetReplicaRequestJson,
} from "@noli/contracts";
import * as ByteSize from "effect/ByteSize";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http";

import * as MeshControl from "../mesh/MeshControl.ts";
import * as MeshIngress from "../mesh/MeshIngress.ts";
import * as FleetSync from "./FleetSync.ts";

const NO_STORE = { "cache-control": "no-store" };

/**
 * `POST /api/mesh/replica`: one replication frame from a paired controller. Reached only through
 * the Mesh ingress, by a controller this server granted `control_fleet_sync`: the ingress gate
 * requires it, and so does this route. The body is bounded before it is decoded, and decoded
 * strictly.
 */
export const layerReplicaRoute = HttpRouter.add(
  "POST",
  FLEET_REPLICA_PATH,
  Effect.gen(function* () {
    const request = yield* HttpServerRequest.HttpServerRequest;
    const peer = (yield* MeshIngress.MeshIngress).peerOf(request);
    if (
      Option.isNone(peer) ||
      peer.value.forwarded === true ||
      !(yield* MeshControl.fleetSyncGranted(peer.value.controllerId))
    ) {
      return HttpServerResponse.empty({ status: 404 });
    }
    const tooLarge = HttpServerResponse.empty({ status: 413 });
    if (Number(request.headers["content-length"]) > FLEET_REPLICA_MAX_BODY_BYTES) return tooLarge;
    const body = yield* request.text.pipe(
      Effect.provideService(
        HttpServerRequest.MaxBodySize,
        ByteSize.bytes(FLEET_REPLICA_MAX_BODY_BYTES),
      ),
      Effect.option,
    );
    if (Option.isNone(body)) return tooLarge;
    const frame = decodeFleetReplicaRequestJson(body.value);
    if (Exit.isFailure(frame)) return HttpServerResponse.empty({ status: 400 });
    const answer = yield* (yield* FleetSync.FleetSync).serve(
      FleetSync.controllerTransport(peer.value.controllerId),
      frame.value,
    );
    return HttpServerResponse.jsonUnsafe(answer, { headers: NO_STORE });
  }),
);

/** The route with the worker behind it; the fleet journal itself comes with server settings. */
export const layer = layerReplicaRoute.pipe(Layer.provide(FleetSync.layer));
