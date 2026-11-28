import type { ClientKind, Controller, MeshControllerView, MeshPeerRole, MeshStatus } from "@melonsmasher/noli-contracts";
import type { IconName } from "@melonsmasher/noli-presentation/brand";

/**
 * Noli Mesh devices as Settings → Noli Mesh lists them (noli#325), on T3
 * Connect's model: this device, then servers this one can control or pair
 * with, then the devices that control this one.
 *
 * Discovery lists only peers that answered Noli's discovery endpoint, and a
 * controller-only Noli Mobile device never listens, so every discovered or
 * paired server is server-capable by construction. Controllers come with the
 * local server's fail-closed role (`mesh.controllers`).
 */

/** A device this one can pair with or controls. */
export interface MeshServerDevice {
  instanceId: string;
  /** The Tailscale node to pair through, while discovery lists it. */
  peerId: string | null;
  name: string;
  /** `null`: paired, but not in the latest discovery. */
  online: boolean | null;
  paired: boolean;
  /** An outgoing pairing with it is waiting on either side. */
  pairing: boolean;
  /** It is also one of this device's controllers. */
  controlsThis: boolean;
}

/** A device allowed to control this one. */
export interface MeshClientDevice {
  controllerId: string;
  name: string;
  createdMs: number;
  role: MeshPeerRole;
  kind: ClientKind | null;
  client: string | null;
  connected: boolean;
  lastSeenMs: number | null;
}

/**
 * Discovered and paired servers, once per application identity, discovered
 * first. Mesh Core keeps a discovery record per Tailscale node, so one
 * identity can appear under an old offline node and its current one: the
 * online record is kept (it is the one pairing goes through), and a pairing
 * in flight through any of them counts.
 */
export function meshServers(status: MeshStatus, now: number): MeshServerDevice[] {
  const controllers = new Set(status.controllers.map(controller => controller.controller_id));
  const paired = new Set(status.servers.map(server => server.instance_id));
  const byIdentity = new Map<string, MeshServerDevice>();
  for (const peer of status.peers) {
    const pairing = status.pairings.some(p => p.peer_id === peer.peer_id && p.direction === "outgoing" && (p.state === "pending" || p.state === "approved") && p.expires_ms > now);
    const known = byIdentity.get(peer.instance_id);
    if (known && (known.online || !peer.online)) {
      known.pairing ||= pairing;
      known.paired ||= peer.paired;
      continue;
    }
    byIdentity.set(peer.instance_id, {
      instanceId: peer.instance_id, peerId: peer.peer_id, name: peer.name, online: peer.online,
      paired: peer.paired || paired.has(peer.instance_id) || !!known?.paired,
      pairing: pairing || !!known?.pairing,
      controlsThis: controllers.has(peer.instance_id),
    });
  }
  const devices = [...byIdentity.values()];
  for (const server of status.servers) {
    if (byIdentity.has(server.instance_id)) continue;
    devices.push({ instanceId: server.instance_id, peerId: null, name: server.name, online: null, paired: true, pairing: false, controlsThis: controllers.has(server.instance_id) });
  }
  return devices;
}

/**
 * Only an online, discovered, unpaired server with no pairing in flight can
 * be paired with. Nothing else, a controller-only phone least of all, is
 * ever offered pairing.
 */
export function canPair(device: MeshServerDevice): boolean {
  return device.peerId !== null && device.online === true && !device.paired && !device.pairing;
}

/**
 * Controllers in Mesh order with the server's role. Without the server's
 * views (an older or unavailable local server), the role falls back to the
 * same observed evidence the server uses, server ingress, and is otherwise
 * unknown: never client-only on a guess.
 */
export function meshClients(status: MeshStatus, views: MeshControllerView[] | null): MeshClientDevice[] {
  const byId = new Map((views ?? []).map(view => [view.controller_id, view]));
  const serves = new Set([...status.peers.map(peer => peer.instance_id), ...status.servers.map(server => server.instance_id)]);
  return status.controllers.map((controller: Controller) => {
    const view = byId.get(controller.controller_id);
    return {
      controllerId: controller.controller_id, name: controller.name, createdMs: controller.created_ms,
      role: view?.role ?? (serves.has(controller.controller_id) ? "server_capable" : "unknown"),
      kind: view?.kind ?? null, client: view?.client ?? null,
      connected: view?.connected ?? false, lastSeenMs: view?.last_seen_ms ?? null,
    };
  });
}

export const ROLE_ICON: Record<MeshPeerRole, IconName> = { server_capable: "server", client_only: "phone", unknown: "remote" };
/** The role chip: what the device can do in Noli Mesh. */
export const ROLE_LABEL: Record<MeshPeerRole, string> = { server_capable: "Server", client_only: "Controller only", unknown: "Client" };
export const ROLE_DETAIL: Record<MeshPeerRole, string> = {
  server_capable: "Runs a Noli server: you can also pair with it and control it.",
  client_only: "Noli Mobile: it controls servers and runs no server, so there is nothing on it to pair with.",
  unknown: "Noli identifies this device the next time it connects here.",
};

/** "Connected now", "Last seen 5m ago", or that it hasn't connected since pairing. */
export function lastSeenText(device: Pick<MeshClientDevice, "connected" | "lastSeenMs">, relative: (ms: number) => string): string {
  if (device.connected) return "Connected now";
  if (device.lastSeenMs === null) return "Not connected since pairing";
  const ago = relative(device.lastSeenMs);
  return ago === "now" ? "Last seen just now" : `Last seen ${ago} ago`;
}
