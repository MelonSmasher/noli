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
  /** Whether this session may change what is shared. */
  readonly canChange: boolean;
}

/**
 * What this machine shares with one paired machine, per active domain. Null while nothing can be
 * shared with it, so no switch shows that could not take effect; its sync line says why.
 * A domain with no grant row shows its default: only policy is offered without one.
 */
export function fleetPeerSharing(
  view: FleetView,
  transport: string,
  canManage: boolean,
): FleetPeerSharing | null {
  const peer = view.status.peers.find((candidate) => candidate.transport === transport);
  if (
    peer === undefined ||
    view.status.group === null ||
    peer.author === null ||
    (peer.problem !== null && fleetPeerProblemExcludes(peer.problem))
  ) {
    return null;
  }
  return {
    domains: FLEET_ACTIVE_DOMAINS.map((domain) => ({
      domain,
      granted:
        view.grants.find((grant) => grant.transport === transport && grant.domain === domain)
          ?.granted ?? domain === FLEET_POLICY_DOMAIN,
    })),
    canChange: canManage,
  };
}
