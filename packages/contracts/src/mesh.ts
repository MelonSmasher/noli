import * as Schema from "effect/Schema";

/** A Noli application the Mesh helper found on the tailnet. */
export const MeshPeer = Schema.Struct({
  peerId: Schema.String,
  instanceId: Schema.String,
  name: Schema.String,
  online: Schema.Boolean,
  paired: Schema.Boolean,
});
export type MeshPeer = typeof MeshPeer.Type;

/** A server this device may control: an outgoing grant pinned to the server's key. */
export const MeshPairedServer = Schema.Struct({
  instanceId: Schema.String,
  peerId: Schema.String,
  name: Schema.String,
});
export type MeshPairedServer = typeof MeshPairedServer.Type;

/** A device that may control this server: an incoming grant. */
export const MeshController = Schema.Struct({
  controllerId: Schema.String,
  name: Schema.String,
  createdMs: Schema.Number,
});
export type MeshController = typeof MeshController.Type;

export const MeshPairing = Schema.Struct({
  requestId: Schema.String,
  peerId: Schema.String,
  instanceId: Schema.String,
  name: Schema.String,
  direction: Schema.Literals(["incoming", "outgoing"]),
  /** `xxxx-xxxx-xxxx-xxxx`, computed on each device and never sent. Empty once decided. */
  code: Schema.String,
  state: Schema.String,
  expiresMs: Schema.Number,
  error: Schema.NullOr(Schema.String),
});
export type MeshPairing = typeof MeshPairing.Type;

export const MeshStatus = Schema.Struct({
  /** False while the helper process is missing or not answering; every list is then empty. */
  available: Schema.Boolean,
  enabled: Schema.Boolean,
  /** The helper's own state: disabled, starting, needs_login, online, error, policy_requires_logs. */
  state: Schema.String,
  authUrl: Schema.NullOr(Schema.String),
  error: Schema.NullOr(Schema.String),
  instanceId: Schema.String,
  name: Schema.String,
  peers: Schema.Array(MeshPeer),
  servers: Schema.Array(MeshPairedServer),
  controllers: Schema.Array(MeshController),
  pairings: Schema.Array(MeshPairing),
});
export type MeshStatus = typeof MeshStatus.Type;

export const MeshCommand = Schema.Union([
  Schema.TaggedStruct("connect", {}),
  Schema.TaggedStruct("disconnect", {}),
  Schema.TaggedStruct("discover", {}),
  Schema.TaggedStruct("startPairing", { peerId: Schema.String }),
  Schema.TaggedStruct("confirmPairing", { requestId: Schema.String }),
  Schema.TaggedStruct("approvePairing", { requestId: Schema.String }),
  Schema.TaggedStruct("rejectPairing", { requestId: Schema.String }),
  Schema.TaggedStruct("revokeController", { controllerId: Schema.String }),
  Schema.TaggedStruct("forgetServer", { instanceId: Schema.String }),
]);
export type MeshCommand = typeof MeshCommand.Type;

export const MeshOpenRouteInput = Schema.Struct({ instanceId: Schema.String });
export type MeshOpenRouteInput = typeof MeshOpenRouteInput.Type;

/**
 * How a client on this machine reaches a paired server: a loopback listener bridged through the
 * helper, and the session the server keeps for this device's Mesh identity.
 */
export const MeshRoute = Schema.Struct({
  instanceId: Schema.String,
  httpBaseUrl: Schema.String,
  wsBaseUrl: Schema.String,
  bearerToken: Schema.String,
});
export type MeshRoute = typeof MeshRoute.Type;

/** What a server answers a paired controller on `POST /api/mesh/session`. */
export const MeshSessionGrant = Schema.Struct({ bearerToken: Schema.String });
export type MeshSessionGrant = typeof MeshSessionGrant.Type;

export class MeshError extends Schema.TaggedError<MeshError>()("MeshError", {
  reason: Schema.Literals(["unavailable", "rejected", "protocol", "not_local"]),
  /** For `rejected`, the helper's own static application text; safe to show. */
  detail: Schema.String,
}) {
  override get message(): string {
    return this.detail;
  }
}
