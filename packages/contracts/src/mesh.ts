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

/** Names one paired server, as this device knows it. */
export const MeshServerInput = Schema.Struct({ instanceId: Schema.String });
export type MeshServerInput = typeof MeshServerInput.Type;

/**
 * What a server answers a paired controller on `/api/mesh/update`. The route is unversioned so an
 * older server can still be told to update: keep this tiny, add only optional fields, and never
 * reference another contract from it.
 */
export const MeshUpdateStatus = Schema.Struct({
  v: Schema.Number,
  version: Schema.String,
  canUpdate: Schema.Boolean,
  /** Why it cannot: `desktop`, `not_installed`, `no_service`, `unsupported_platform`, `unresolved`. */
  reason: Schema.optionalKey(Schema.String),
  /** A newer release this server can install. */
  offer: Schema.optionalKey(Schema.Struct({ version: Schema.String })),
  /**
   * The update running or last left over: `starting`, `downloading`, `swapping`, `restarting`,
   * `health_check`; or the final `failed` (ended before switching, so updating again is fine),
   * `health_failed` and `interrupted` (both resolved on that machine).
   */
  attempt: Schema.optionalKey(Schema.Struct({ phase: Schema.String, to: Schema.String })),
});
export type MeshUpdateStatus = typeof MeshUpdateStatus.Type;

const FINAL_UPDATE_PHASES: Record<string, true> = {
  failed: true,
  health_failed: true,
  interrupted: true,
};

/** An update is running on that server: worth asking again until it ends. */
export const meshUpdateRunning = (status: MeshUpdateStatus) =>
  status.attempt !== undefined && !Object.hasOwn(FINAL_UPDATE_PHASES, status.attempt.phase);

export class MeshError extends Schema.TaggedError<MeshError>()("MeshError", {
  reason: Schema.Literals(["unavailable", "rejected", "protocol", "not_local"]),
  /** For `rejected`, the helper's own static application text; safe to show. */
  detail: Schema.String,
}) {
  override get message(): string {
    return this.detail;
  }
}
