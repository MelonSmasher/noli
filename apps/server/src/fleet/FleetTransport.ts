import {
  FLEET_REPLICA_MAX_BODY_BYTES,
  FLEET_REPLICA_PATH,
  FleetReplicaRequest,
  type FleetReplicaResponse,
  type MeshStatus,
  decodeFleetReplicaResponseJson,
} from "@noli/contracts";
import * as Context from "effect/Context";
import type * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as Mesh from "../mesh/Mesh.ts";
import * as MeshPresence from "../mesh/MeshPresence.ts";

export interface FleetTransportPeers {
  /**
   * Servers this machine paired with and dials. `pairedBy` changes when it pairs with one again:
   * the server may allow fleet sync only since then.
   */
  readonly servers: ReadonlyArray<{
    readonly instanceId: string;
    readonly name: string;
    readonly pairedBy?: string;
  }>;
  /** Controllers that dial this machine and hold `control_fleet_sync` here. */
  readonly controllers: ReadonlyArray<{ readonly controllerId: string; readonly name: string }>;
  /**
   * Whether the lists are Mesh's complete pairings: the helper answered, is on and online. A
   * helper that is off, starting, signed out or unavailable lists nothing, which says nothing
   * about what is paired. Absent means complete.
   */
  readonly available?: boolean;
  /** Every controller paired here, whatever its access: one lowered to control is not forgotten. */
  readonly pairedControllers?: ReadonlyArray<string>;
}

export class FleetTransportError extends Schema.TaggedError<FleetTransportError>()(
  "FleetTransportError",
  {
    reason: Schema.Literals(["not_allowed", "unreachable", "invalid"]),
    cause: Schema.optionalKey(Schema.Defect()),
  },
) {
  override get message(): string {
    return this.reason === "not_allowed"
      ? "The paired server does not sync its fleet with this machine."
      : this.reason === "unreachable"
        ? "The paired server could not be reached."
        : "The paired server answered with an invalid replication frame.";
  }
}

/** Where fleet replication meets Mesh: who the peers are, and one request to a server. */
export class FleetTransport extends Context.Service<
  FleetTransport,
  {
    readonly peers: Effect.Effect<FleetTransportPeers>;
    readonly peerChanges: Stream.Stream<FleetTransportPeers>;
    /** Each server another request from this machine reached (not fleet sync's own), as it is reached. */
    readonly reached: Stream.Stream<string>;
    readonly post: (
      instanceId: string,
      frame: FleetReplicaRequest,
      timeout: Duration.Input,
    ) => Effect.Effect<FleetReplicaResponse, FleetTransportError>;
  }
>()("noli/fleet/FleetTransport") {}

export const peersOf = (status: MeshStatus): FleetTransportPeers => ({
  servers: status.servers.map((server) => ({
    instanceId: server.instanceId,
    name: server.name,
    pairedBy: status.pairings
      .filter(
        (pairing) =>
          pairing.direction === "outgoing" &&
          pairing.state === "complete" &&
          pairing.instanceId === server.instanceId,
      )
      .map((pairing) => pairing.requestId)
      .join(","),
  })),
  controllers: status.controllers
    .filter((controller) => controller.role === "control_fleet_sync")
    .map((controller) => ({ controllerId: controller.controllerId, name: controller.name })),
  available: status.available && status.enabled && status.state === "online",
  pairedControllers: status.controllers.map((controller) => controller.controllerId),
});

export const samePeers = (a: FleetTransportPeers, b: FleetTransportPeers) =>
  (a.available ?? true) === (b.available ?? true) &&
  a.servers.length === b.servers.length &&
  a.controllers.length === b.controllers.length &&
  a.servers.every(
    (server, index) =>
      server.instanceId === b.servers[index]?.instanceId &&
      server.pairedBy === b.servers[index]?.pairedBy,
  ) &&
  a.controllers.every(
    (controller, index) => controller.controllerId === b.controllers[index]?.controllerId,
  ) &&
  (a.pairedControllers ?? []).join("\u0000") === (b.pairedControllers ?? []).join("\u0000");

const encodeRequest = Schema.encodeSync(Schema.fromJsonString(FleetReplicaRequest));

export const layerMesh = Layer.effect(
  FleetTransport,
  Effect.gen(function* () {
    const mesh = yield* Mesh.Mesh;
    const presence = yield* MeshPresence.MeshPresence;
    return FleetTransport.of({
      peers: mesh.status.pipe(Effect.map(peersOf)),
      peerChanges: mesh.statusChanges.pipe(Stream.map(peersOf), Stream.changesWith(samePeers)),
      reached: presence.reached,
      post: Effect.fn("FleetTransport.post")(function* (instanceId, frame, timeout) {
        const response = yield* mesh
          .post(instanceId, FLEET_REPLICA_PATH, encodeRequest(frame), {
            responseBytes: FLEET_REPLICA_MAX_BODY_BYTES,
            timeout,
          })
          .pipe(
            Effect.mapError((cause) => new FleetTransportError({ reason: "unreachable", cause })),
          );
        // The ingress gate answers 404 to a controller without `control_fleet_sync`.
        if (response.status === 404 || response.status === 403) {
          return yield* new FleetTransportError({ reason: "not_allowed" });
        }
        // A server that is still starting answers 503 until it serves; it is retried like one
        // that did not answer.
        if (response.status === 502 || response.status === 503 || response.status === 504) {
          return yield* new FleetTransportError({ reason: "unreachable" });
        }
        const decoded =
          response.status === 200 ? decodeFleetReplicaResponseJson(response.body) : undefined;
        if (decoded === undefined || Exit.isFailure(decoded)) {
          return yield* new FleetTransportError({ reason: "invalid" });
        }
        return decoded.value;
      }),
    });
  }),
);
