import { dockerLaneId, type DockerLane, type DockerResource } from "@noli/contracts";

/** A container as a thread's details panel lists it: one row, its volumes beneath. */
export interface DockerThreadBlockRow {
  readonly container: DockerResource;
  /** Its first published port on this machine (`:5433`), and how many it publishes. */
  readonly port: string | null;
  readonly ports: number;
  /** The network it is on when that isn't its own stack's, such as Docker's `bridge`. */
  readonly network: string | null;
  /** Named volumes it mounts; `resource` is null when the lane did not send the volume's row. */
  readonly volumes: ReadonlyArray<{
    readonly name: string;
    readonly resource: DockerResource | null;
  }>;
  /** Volumes Docker named with a hash, counted on one line; bytes null before a disk count. */
  readonly anonymous: { readonly count: number; readonly bytes: number | null };
}

export interface DockerThreadBlockView {
  readonly rows: ReadonlyArray<DockerThreadBlockRow>;
  /** The lane's own volumes no listed container mounts (a stopped stack's, a deleted one's). */
  readonly looseVolumes: ReadonlyArray<DockerResource>;
  /** Containers in the lane not listed. */
  readonly hiddenContainers: number;
}

const ANONYMOUS_VOLUME = /^[0-9a-f]{64}$/;

/** `127.0.0.1:5433->5432/tcp` reads as `:5433`, the port on this machine. */
export function dockerHostPortOf(port: string): string {
  const host = port.split("->")[0] ?? port;
  const colon = host.lastIndexOf(":");
  return colon === -1 ? host : `:${host.slice(colon + 1)}`;
}

/** Compose puts a service on `<project>_default`; a lane's own network is its stack's too. */
function foreignNetwork(
  container: DockerResource,
  networks: ReadonlyMap<string, DockerResource>,
  laneId: string,
): string | null {
  const ids = container.networks ?? [];
  if (ids.length === 0) return null;
  const own = ids.some((id) => {
    const network = networks.get(id);
    if (network === undefined) return false;
    if (container.compose !== undefined && network.name === `${container.compose.project}_default`)
      return true;
    return dockerLaneId(network.owner, network.inferredThreadId) === laneId;
  });
  if (own) return null;
  const [first = ""] = ids;
  return networks.get(first)?.name ?? first.slice(0, 12);
}

/** Lays a thread's lane out as its details panel lists it, in the lane's order. */
export function dockerThreadBlockView(lane: DockerLane): DockerThreadBlockView {
  const networks = new Map<string, DockerResource>();
  const volumes = new Map<string, DockerResource>();
  const containers: Array<DockerResource> = [];
  for (const row of lane.rows) {
    if (row.kind === "network") networks.set(row.id, row);
    else if (row.kind === "volume") volumes.set(row.id, row);
    else if (row.kind === "container") containers.push(row);
  }
  const mounted = new Set<string>();
  const rows = containers.map((container): DockerThreadBlockRow => {
    const named: Array<DockerThreadBlockRow["volumes"][number]> = [];
    let anonymousCount = 0;
    let anonymousBytes: number | null = 0;
    for (const name of container.mounts ?? []) {
      mounted.add(name);
      const resource = volumes.get(name) ?? null;
      if (!ANONYMOUS_VOLUME.test(name)) {
        named.push({ name, resource });
        continue;
      }
      anonymousCount += 1;
      anonymousBytes =
        anonymousBytes === null || resource?.sizeBytes === undefined
          ? null
          : anonymousBytes + resource.sizeBytes;
    }
    const ports = container.ports ?? [];
    return {
      container,
      port: ports[0] === undefined ? null : dockerHostPortOf(ports[0]),
      ports: ports.length,
      network: foreignNetwork(container, networks, lane.id),
      volumes: named,
      anonymous: { count: anonymousCount, bytes: anonymousCount === 0 ? null : anonymousBytes },
    };
  });
  return {
    rows,
    looseVolumes: [...volumes.values()].filter(
      (volume) =>
        !mounted.has(volume.id) && dockerLaneId(volume.owner, volume.inferredThreadId) === lane.id,
    ),
    hiddenContainers: Math.max(0, lane.counts.containers - containers.length),
  };
}
