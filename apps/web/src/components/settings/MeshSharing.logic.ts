import {
  FLEET_ACTIVE_DOMAINS,
  FLEET_POLICY_DOMAIN,
  type FleetDomain,
  type FleetView,
  fleetPeerProblemExcludes,
} from "@noli/contracts";

export interface FleetDomainSharing {
  readonly domain: FleetDomain;
  readonly granted: boolean;
}

export interface FleetPeerSharing {
  readonly domains: ReadonlyArray<FleetDomainSharing>;
  /**
   * Why the switches cannot change now; null when they can. `not_allowed`: the paired server
   * approved this machine without sharing, which only pairing again can change.
   */
  readonly blocked: "not_allowed" | "not_in_fleet" | "no_access" | null;
}

/**
 * What this machine shares with one paired machine, one entry per active domain, or null when that
 * machine has no fleet sync. A domain with no grant row yet shows its default: only policy is
 * offered without an explicit grant.
 */
export function fleetPeerSharing(
  view: FleetView,
  transport: string,
  canManage: boolean,
): FleetPeerSharing | null {
  const peer = view.status.peers.find((candidate) => candidate.transport === transport);
  if (peer === undefined) return null;
  const domains = FLEET_ACTIVE_DOMAINS.map((domain) => ({
    domain,
    granted:
      view.grants.find((grant) => grant.transport === transport && grant.domain === domain)
        ?.granted ?? domain === FLEET_POLICY_DOMAIN,
  }));
  if (peer.direction === "server" && peer.problem === "not_allowed") {
    return { domains, blocked: "not_allowed" };
  }
  const member =
    view.status.group !== null &&
    peer.author !== null &&
    (peer.problem === null || !fleetPeerProblemExcludes(peer.problem));
  return { domains, blocked: !member ? "not_in_fleet" : !canManage ? "no_access" : null };
}
