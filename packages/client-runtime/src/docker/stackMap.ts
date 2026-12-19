import { dockerLaneId, type DockerLane, type DockerResource } from "@noli/contracts";

/** A volume a module mounts; `resource` is null when the lane did not send its row. */
export interface DockerSchematicVolume {
  readonly name: string;
  readonly resource: DockerResource | null;
}

export interface DockerSchematicModule {
  readonly container: DockerResource;
  readonly volumes: ReadonlyArray<DockerSchematicVolume>;
  /** The other networks it is on: a container is drawn once, on one rail. */
  readonly alsoOn: ReadonlyArray<string>;
}

export interface DockerSchematicRail {
  /** The network's ID; empty for containers on no network. */
  readonly id: string;
  readonly name: string;
  /** Not the lane's own network, such as Docker's default `bridge`. */
  readonly shared: boolean;
  /** Something on it runs. */
  readonly lit: boolean;
  readonly modules: ReadonlyArray<DockerSchematicModule>;
}

/** One lane drawn as a schematic: a rail per network with its modules, then loose volumes. */
export interface DockerSchematic {
  readonly rails: ReadonlyArray<DockerSchematicRail>;
  /** The lane's own volumes that no drawn module mounts (a deleted thread's, a project's). */
  readonly looseVolumes: ReadonlyArray<DockerResource>;
  /** Containers in the lane not drawn: the "+N" after its beads. */
  readonly hiddenContainers: number;
  readonly live: boolean;
}

const shortId = (id: string) => id.replace(/^sha256:/, "").slice(0, 12);

/** A container's name, or its short ID when it has none. */
export const dockerResourceName = (resource: Pick<DockerResource, "name" | "id">) =>
  resource.name === "" ? shortId(resource.id) : resource.name;

/** Compose puts a service on `<project>_default` unless told otherwise; that is its home rail. */
function homeNetwork(
  container: DockerResource,
  networks: ReadonlyMap<string, DockerResource>,
): string {
  const ids = container.networks ?? [];
  if (container.compose !== undefined) {
    const defaultName = `${container.compose.project}_default`;
    const found = ids.find((id) => networks.get(id)?.name === defaultName);
    if (found !== undefined) return found;
  }
  return ids[0] ?? "";
}

/**
 * Lays a lane out as the map draws it. `containers` replaces the lane's own drawn containers when
 * the client paged more in; the lane's rows still name their networks and volumes.
 */
export function dockerLaneSchematic(
  lane: DockerLane,
  containers?: ReadonlyArray<DockerResource>,
): DockerSchematic {
  const networks = new Map<string, DockerResource>();
  const volumes = new Map<string, DockerResource>();
  for (const row of lane.rows) {
    if (row.kind === "network") networks.set(row.id, row);
    else if (row.kind === "volume") volumes.set(row.id, row);
  }
  const drawn = containers ?? lane.rows.filter((row) => row.kind === "container");
  const rails = new Map<
    string,
    Omit<DockerSchematicRail, "lit" | "modules"> & {
      lit: boolean;
      modules: Array<DockerSchematicModule>;
    }
  >();
  const mounted = new Set<string>();
  for (const container of drawn) {
    const home = homeNetwork(container, networks);
    let rail = rails.get(home);
    if (rail === undefined) {
      const network = networks.get(home);
      rail = {
        id: home,
        name: network === undefined ? shortId(home) : network.name,
        shared:
          home !== "" &&
          (network === undefined ||
            dockerLaneId(network.owner, network.inferredThreadId) !== lane.id),
        lit: false,
        modules: [],
      };
      rails.set(home, rail);
    }
    if (container.state === "running") rail.lit = true;
    for (const name of container.mounts ?? []) mounted.add(name);
    rail.modules.push({
      container,
      volumes: (container.mounts ?? []).map((name) => ({
        name,
        resource: volumes.get(name) ?? null,
      })),
      alsoOn: (container.networks ?? [])
        .filter((id) => id !== home)
        .map((id) => networks.get(id)?.name ?? shortId(id)),
    });
  }
  const ordered = [...rails.values()].sort(
    (left, right) => Number(left.shared) - Number(right.shared),
  );
  return {
    rails: ordered,
    looseVolumes: [...volumes.values()].filter(
      (volume) =>
        !mounted.has(volume.id) && dockerLaneId(volume.owner, volume.inferredThreadId) === lane.id,
    ),
    hiddenContainers: Math.max(0, lane.counts.containers - drawn.length),
    live: lane.counts.running > 0,
  };
}
