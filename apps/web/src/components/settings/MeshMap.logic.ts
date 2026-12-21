import {
  type EnvironmentMachineKind,
  FLEET_ACTIVE_DOMAINS,
  type FleetDomain,
  type FleetView,
  type MeshStatus,
  fleetPeerProblemExcludes,
} from "@noli/contracts";

/** What the map draws: who can use whom, or how one category of sharing flows. */
export type MeshMapLayer = "control" | FleetDomain;

export const MESH_MAP_LAYERS: ReadonlyArray<MeshMapLayer> = ["control", ...FLEET_ACTIVE_DOMAINS];

export interface MeshMapNode {
  readonly id: string;
  readonly name: string;
  readonly kind: "self" | "paired" | "relayed";
  /** A relayed machine's icon, as its own statement named it. */
  readonly machine?: EnvironmentMachineKind;
  readonly x: number;
  readonly y: number;
}

/**
 * One link as this machine knows it. `uses` names who controls whom; the sharing states come
 * from this machine's switch and what the other machine offered at its last exchange, never a
 * guess: `unknown` before any exchange, `relayed` for a machine reached through another.
 */
export type MeshMapEdgeState =
  | "uses_it"
  | "uses_this"
  | "uses_both"
  | "both"
  | "waiting_there"
  | "off_here"
  | "unknown"
  | "relayed";

export interface MeshMapEdge {
  readonly from: string;
  readonly to: string;
  readonly state: MeshMapEdgeState;
}

export interface MeshMap {
  readonly nodes: ReadonlyArray<MeshMapNode>;
  readonly edges: ReadonlyArray<MeshMapEdge>;
  readonly width: number;
  readonly height: number;
}

const SELF = "self";
// Wide enough that names around the ring do not overlap as machines are added.
const ringFor = (count: number) => Math.max(128, count * 20);
const RELAY_STEP = 64;
// Room for a centered name on each side, a label above this machine and names below the rest.
const MARGIN_X = 104;
const MARGIN_TOP = 40;
const MARGIN_BOTTOM = 40;

interface Machine {
  readonly id: string;
  readonly name: string;
  readonly usesIt: boolean;
  readonly usesThis: boolean;
}

const machinesOf = (status: MeshStatus): ReadonlyArray<Machine> => {
  const byId = new Map<string, Machine>();
  for (const server of status.servers) {
    byId.set(server.instanceId, {
      id: server.instanceId,
      name: server.name,
      usesIt: true,
      usesThis: false,
    });
  }
  for (const controller of status.controllers) {
    const known = byId.get(controller.controllerId);
    byId.set(controller.controllerId, {
      id: controller.controllerId,
      name: known?.name ?? controller.name,
      usesIt: known?.usesIt ?? false,
      usesThis: true,
    });
  }
  return [...byId.values()].sort(
    (a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id),
  );
};

const sharingState = (
  view: FleetView,
  machineId: string,
  domain: FleetDomain,
): MeshMapEdgeState | undefined => {
  const transports = [`server.${machineId}`, `controller.${machineId}`];
  // Only a transport that syncs counts: a refused key or a peer that left shares nothing.
  const peers = view.status.peers.filter(
    (peer) =>
      transports.includes(peer.transport) &&
      peer.author !== null &&
      (peer.problem === null || !fleetPeerProblemExcludes(peer.problem)),
  );
  // Not a fleet peer: it controls or is controlled, but nothing is shared with it.
  if (peers.length === 0) return undefined;
  const syncing = peers.map((peer) => peer.transport);
  const granted = view.grants.some(
    (grant) => syncing.includes(grant.transport) && grant.domain === domain && grant.granted,
  );
  if (!granted) return "off_here";
  const known = peers.flatMap((peer) => (peer.offers === undefined ? [] : [peer.offers]));
  if (known.length === 0) return "unknown";
  return known.some((offers) => offers.includes(domain)) ? "both" : "waiting_there";
};

/**
 * The mesh as this machine sees it: itself in the middle, the machines it pairs with around it,
 * and the machines reached through one of them beyond it. The layout is fixed for the same
 * machines, so nothing moves while the page is open.
 */
export function buildMeshMap(
  status: MeshStatus,
  view: FleetView | null,
  layer: MeshMapLayer,
): MeshMap {
  const machines = machinesOf(status);
  const ring = ringFor(machines.length);
  const center = { x: 0, y: 0 };
  const nodes: Array<MeshMapNode> = [
    { id: SELF, name: status.name, kind: "self", x: center.x, y: center.y },
  ];
  const edges: Array<MeshMapEdge> = [];
  // Half a step off north, so no link runs straight up through this machine's label above it.
  const angleOf = (index: number, count: number) =>
    -Math.PI / 2 + (Math.PI * (2 * index + 1)) / Math.max(count, 1);
  machines.forEach((machine, index) => {
    const angle = angleOf(index, machines.length);
    nodes.push({
      id: machine.id,
      name: machine.name,
      kind: "paired",
      x: Math.round(ring * Math.cos(angle)),
      y: Math.round(ring * Math.sin(angle)),
    });
    if (layer === "control") {
      edges.push({
        from: SELF,
        to: machine.id,
        state:
          machine.usesIt && machine.usesThis
            ? "uses_both"
            : machine.usesIt
              ? "uses_it"
              : "uses_this",
      });
      return;
    }
    if (view === null) return;
    const state = sharingState(view, machine.id, layer);
    if (state !== undefined) edges.push({ from: SELF, to: machine.id, state });
  });

  if (layer !== "control" && view !== null) {
    const placed = new Map<string, number>();
    const paired = new Set(machines.map((machine) => machine.id));
    for (const relayed of [...(view.status.relayed ?? [])].sort((a, b) =>
      a.name.localeCompare(b.name),
    )) {
      if (!relayed.domains.includes(layer)) continue;
      const via = relayed.via.slice(relayed.via.indexOf(".") + 1);
      const anchor = nodes.find((node) => node.id === via);
      if (anchor === undefined || !paired.has(via)) continue;
      const count = placed.get(via) ?? 0;
      placed.set(via, count + 1);
      const angle = Math.atan2(anchor.y, anchor.x) + (count - 0.5) * 0.5;
      const distance = ring + RELAY_STEP * (1 + Math.floor(count / 3));
      const id = `relayed:${relayed.author}`;
      nodes.push({
        id,
        name: relayed.name,
        kind: "relayed",
        ...(relayed.machine === undefined ? {} : { machine: relayed.machine }),
        x: Math.round(distance * Math.cos(angle)),
        y: Math.round(distance * Math.sin(angle)),
      });
      edges.push({ from: via, to: id, state: "relayed" });
    }
  }

  const xs = nodes.map((node) => node.x);
  const ys = nodes.map((node) => node.y);
  const minX = Math.min(...xs) - MARGIN_X;
  const minY = Math.min(...ys) - MARGIN_TOP;
  return {
    nodes: nodes.map((node) => ({ ...node, x: node.x - minX, y: node.y - minY })),
    edges,
    width: Math.max(...xs) - minX + MARGIN_X,
    height: Math.max(...ys) - minY + MARGIN_BOTTOM,
  };
}
