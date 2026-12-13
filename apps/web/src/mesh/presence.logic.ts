import type { EnvironmentConnectionPhase } from "@noli/client-runtime/connection";
import {
  type MeshControllerPresence,
  type MeshPresence,
  type MeshStatus,
  meshControllerRole,
  meshServerReach,
} from "@noli/contracts";

/**
 * What this machine saw of a controller. Without its server's presence (still loading, or an
 * older server) the role falls back to the same ingress evidence the server uses: never
 * client-only on a guess.
 */
export function meshControllerPresence(
  status: MeshStatus,
  presence: MeshPresence | null,
  controllerId: string,
): MeshControllerPresence {
  return (
    presence?.controllers.find((controller) => controller.controllerId === controllerId) ?? {
      controllerId,
      role: meshControllerRole(status, controllerId, null),
      kind: null,
      app: null,
      connected: false,
      lastSeenMs: null,
    }
  );
}

export type MeshLastSeen =
  | { readonly _tag: "connected" }
  | { readonly _tag: "never" }
  | { readonly _tag: "seen"; readonly atMs: number };

/** "Connected now", "Last seen 5m ago", or that it has not connected since pairing. */
export function meshLastSeen(
  device: Pick<MeshControllerPresence, "connected" | "lastSeenMs">,
): MeshLastSeen {
  if (device.connected) return { _tag: "connected" };
  if (device.lastSeenMs === null) return { _tag: "never" };
  return { _tag: "seen", atMs: device.lastSeenMs };
}

/**
 * Whether a fleet peer is reachable now: a server this machine dials answered the latest
 * discovery, a controller that dials in has a connection open here.
 */
export function meshTransportOnline(
  status: MeshStatus | null,
  presence: MeshPresence | null,
  transport: string,
): boolean {
  if (transport.startsWith("server.")) {
    return (
      status !== null && meshServerReach(status, transport.slice("server.".length)) === "online"
    );
  }
  const controllerId = transport.slice("controller.".length);
  return (
    presence?.controllers.some(
      (controller) => controller.controllerId === controllerId && controller.connected,
    ) ?? false
  );
}

/**
 * The one state a paired server row shows. "Offline" always comes with why: this machine's
 * Mesh is off, the server did not answer the latest discovery, or the two builds need an update.
 * A server no discovery pass has found yet is not called offline.
 */
export type MeshServerState =
  | "online"
  | "mesh_off"
  | "not_answering"
  | "needs_update"
  | "not_discovered"
  | "connecting";

export function meshServerState(
  status: MeshStatus,
  instanceId: string,
  phase: EnvironmentConnectionPhase | null,
): MeshServerState {
  if (phase === "connected") return "online";
  const reach = meshServerReach(status, instanceId);
  if (reach === "helper_offline") return "mesh_off";
  if (reach === "offline") return "not_answering";
  if (phase === "unsupported") return "needs_update";
  if (reach === "unknown") return "not_discovered";
  return "connecting";
}
