import * as Schema from "effect/Schema";

import { ForwardCompatibleOptional } from "./baseSchemas.ts";
import { EnvironmentMachineKind } from "./environment.ts";

/** What app a controller says it is. Self-declared: it only labels the device, never grants. */
export const MeshClientKind = Schema.Literals(["desktop", "mobile"]);
export type MeshClientKind = typeof MeshClientKind.Type;

/**
 * What a controller can do in Noli Mesh, from what this machine can prove. `client_only` needs
 * both a phone's own word and no sign of a server behind the same key.
 */
export const MeshDeviceRole = Schema.Literals(["server_capable", "client_only", "unknown"]);
export type MeshDeviceRole = typeof MeshDeviceRole.Type;

/** A paired controller as this machine observed it at its ingress. */
export const MeshControllerPresence = Schema.Struct({
  controllerId: Schema.String,
  role: MeshDeviceRole,
  kind: Schema.NullOr(MeshClientKind),
  /** The icon it shows for itself, from its latest session request that named one. */
  machine: ForwardCompatibleOptional(EnvironmentMachineKind),
  /** The app and version its latest session request named, e.g. `Noli 0.2.0`. */
  app: Schema.NullOr(Schema.String),
  /** At least one connection from it is open now. */
  connected: Schema.Boolean,
  lastSeenMs: Schema.NullOr(Schema.Number),
});
export type MeshControllerPresence = typeof MeshControllerPresence.Type;

/**
 * Whether a paired server answered the helper's latest discovery: `unknown` until a pass found
 * it, `helper_offline` while this machine's own Mesh is not online.
 */
export const MeshServerReach = Schema.Literals(["online", "offline", "unknown", "helper_offline"]);
export type MeshServerReach = typeof MeshServerReach.Type;

export const MeshServerPresence = Schema.Struct({
  instanceId: Schema.String,
  reachable: MeshServerReach,
  /** The last time a request to it got an answer. */
  lastReachedMs: Schema.NullOr(Schema.Number),
});
export type MeshServerPresence = typeof MeshServerPresence.Type;

/** What this machine sees of its paired devices. Host-local: never sent to another machine. */
export const MeshPresence = Schema.Struct({
  controllers: Schema.Array(MeshControllerPresence),
  servers: Schema.Array(MeshServerPresence),
});
export type MeshPresence = typeof MeshPresence.Type;

/**
 * A controller's role. Server ingress is observed, not claimed: the helper lists a peer only
 * after its discovery endpoint answered over TLS bound to that key, and a phone never listens.
 * So ingress wins over anything the client says; without it only a self-declared phone is
 * client-only. Names never decide: two devices can share one.
 */
export const meshControllerRole = (
  status: {
    readonly peers: ReadonlyArray<{ readonly instanceId: string }>;
    readonly servers: ReadonlyArray<{ readonly instanceId: string }>;
  },
  controllerId: string,
  kind: MeshClientKind | null,
): MeshDeviceRole => {
  const serves =
    status.peers.some((peer) => peer.instanceId === controllerId) ||
    status.servers.some((server) => server.instanceId === controllerId);
  if (serves) return "server_capable";
  return kind === "mobile" ? "client_only" : "unknown";
};

/** Whether a paired server answered the helper's latest discovery, from this machine's status. */
export const meshServerReach = (
  status: {
    readonly available: boolean;
    readonly state: string;
    readonly peers: ReadonlyArray<{ readonly instanceId: string; readonly online: boolean }>;
  },
  instanceId: string,
): MeshServerReach => {
  if (!status.available || status.state !== "online") return "helper_offline";
  const peer = status.peers.find((candidate) => candidate.instanceId === instanceId);
  if (peer === undefined) return "unknown";
  return peer.online ? "online" : "offline";
};
