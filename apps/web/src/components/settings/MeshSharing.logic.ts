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
  /** Whether the peer shares it back; null while unknown. Sharing needs both. */
  readonly offered: boolean | null;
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
      offered: peer.offers === undefined ? null : peer.offers.includes(domain),
    })),
    canChange: canManage,
  };
}

const SHARE_FLAGS: Partial<Record<FleetDomain, string>> = {
  "fleet.policy": "--settings on",
  "fleet.accounts": "--accounts on",
  "fleet.secrets": "--sign-ins on",
  "fleet.usage": "--usage on",
};

/**
 * The command that turns the waiting domains on, run on the other machine. It names this machine
 * by its Mesh id, which `mesh share` matches there whatever the machine is called, and which
 * needs no shell quoting.
 */
export const fleetShareCommand = (thisMachineId: string, waiting: ReadonlyArray<FleetDomain>) =>
  [
    "noli mesh share",
    // `mesh share` takes the one machine whose id starts with this; the full id only wraps.
    thisMachineId.slice(0, 12),
    ...waiting.flatMap((domain) => SHARE_FLAGS[domain] ?? []),
  ].join(" ");

/** Every domain is on here and shared back: everything syncs. */
export const fleetSharesEverything = (domains: ReadonlyArray<FleetDomainSharing>) =>
  domains.every(({ granted, offered }) => granted && offered === true);

/** Domains on here that the peer is known not to share back, so nothing flows yet. */
export const fleetDomainsWaiting = (
  domains: ReadonlyArray<FleetDomainSharing>,
): ReadonlyArray<FleetDomain> =>
  domains
    .filter(({ granted, offered }) => granted && offered === false)
    .map(({ domain }) => domain);
