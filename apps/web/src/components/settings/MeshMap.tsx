import {
  type FleetView,
  type MeshPresence,
  type MeshStatus,
  resolveEnvironmentMachineKind,
} from "@noli/contracts";
import { useGT } from "gt-react";
import { useId, useState } from "react";

import { cn } from "~/lib/utils";
import { MeshDeviceIcon, type MeshDeviceKind, meshDeviceKind } from "~/mesh/MeshPresenceText";
import { useMeshServerEnvironments } from "~/mesh/presence";
import { usePrimaryEnvironment } from "~/state/environments";
import { Toggle, ToggleGroup } from "../ui/toggle-group";
import {
  MESH_MAP_LAYERS,
  type MeshMapEdgeState,
  type MeshMapLayer,
  type MeshMapNode,
  buildMeshMap,
} from "./MeshMap.logic";

/** Lit means live: only links that carry something both ways are lit. */
const EDGE_CLASS: Record<MeshMapEdgeState, string> = {
  uses_it: "text-(--instrument-lit)",
  uses_this: "text-(--instrument-lit)",
  uses_both: "text-(--instrument-lit)",
  both: "text-(--instrument-lit)",
  waiting_there: "text-(--instrument-warn)",
  off_here: "text-(--instrument-dim)",
  unknown: "text-(--instrument-dim)",
  relayed: "text-(--instrument-dim)",
};

const DASHED: ReadonlySet<MeshMapEdgeState> = new Set(["unknown", "relayed", "off_here"]);

const ICON_SIZE = 16;

/**
 * The mesh as the machine whose settings show sees it, one layer at a time: who can use whom, or
 * how one category of sharing flows. Static: it draws once per change and runs nothing between.
 */
export function MeshMap({
  status,
  view,
  presence,
}: {
  readonly status: MeshStatus;
  readonly view: FleetView | null;
  readonly presence: MeshPresence | null;
}) {
  const gt = useGT();
  const markerId = useId();
  const [layer, setLayer] = useState<MeshMapLayer>("control");
  const map = buildMeshMap(status, view, layer);
  const selfKind = resolveEnvironmentMachineKind(usePrimaryEnvironment()?.serverConfig ?? null);
  const serverEnvironments = useMeshServerEnvironments();
  const kindOf = (node: MeshMapNode): MeshDeviceKind => {
    if (node.kind === "self") return selfKind;
    // Reached through another machine: the icon its fleet statement named, if it named one yet.
    if (node.kind === "relayed") return node.machine ?? resolveEnvironmentMachineKind(null);
    const controller = presence?.controllers.find((entry) => entry.controllerId === node.id);
    return meshDeviceKind(status, serverEnvironments.get(node.id), node.id, controller);
  };
  const layerLabels: Record<MeshMapLayer, string> = {
    control: gt({ context: "mesh map layer: who can use which machine" })`Control`,
    "fleet.policy": gt({ context: "mesh map layer" })`Settings`,
    "fleet.accounts": gt({ context: "mesh map layer" })`Accounts`,
    "fleet.secrets": gt({ context: "mesh map layer" })`Sign-ins`,
    "fleet.usage": gt({ context: "mesh map layer" })`Usage`,
    "fleet.members": gt({ context: "mesh map layer" })`Members`,
    "fleet.skills": gt({ context: "mesh map layer" })`Skills`,
  };
  const stateLabels: Record<MeshMapEdgeState, string> = {
    uses_it: gt`this machine uses it`,
    uses_this: gt`it uses this machine`,
    uses_both: gt`they use each other`,
    both: gt`shared both ways`,
    waiting_there: gt`waiting for that machine to turn it on`,
    off_here: gt`off on this machine`,
    unknown: gt`not checked yet`,
    relayed: gt`reached through another machine`,
  };
  const selfY = map.nodes.find((node) => node.kind === "self")?.y ?? 0;
  const nameOf = (id: string) => map.nodes.find((node) => node.id === id)?.name ?? id;
  const description = map.edges
    .map((edge) => `${nameOf(edge.from)} – ${nameOf(edge.to)}: ${stateLabels[edge.state]}`)
    .join("; ");
  const legend = (
    [
      ["both", gt`both ways`],
      ["waiting_there", gt`waiting on them`],
      ["off_here", gt`off here`],
      ["unknown", gt`not checked yet`],
      ["relayed", gt`through another machine`],
    ] as const
  ).filter(([state]) => layer !== "control" && map.edges.some((edge) => edge.state === state));

  return (
    <div className="space-y-2">
      <ToggleGroup
        aria-label={gt`Mesh map layer`}
        variant="segmented"
        value={[layer]}
        onValueChange={(next) => {
          const value = MESH_MAP_LAYERS.find((candidate) => candidate === next[0]);
          if (value !== undefined) setLayer(value);
        }}
      >
        {MESH_MAP_LAYERS.map((candidate) => (
          <Toggle key={candidate} value={candidate}>
            {layerLabels[candidate]}
          </Toggle>
        ))}
      </ToggleGroup>
      <svg
        role="img"
        aria-label={gt`Mesh map as seen from ${{ machine: status.name }}, ${{ layer: layerLabels[layer] }}: ${{ links: description || gt`no links` }}`}
        viewBox={`0 0 ${map.width} ${map.height}`}
        // Drawn at its own size, so names keep one size as layers add machines.
        width={map.width}
        height={map.height}
        className="mx-auto block h-auto max-w-full text-muted-foreground"
      >
        <defs>
          <marker
            id={markerId}
            viewBox="0 0 6 6"
            refX="6"
            refY="3"
            markerWidth="6"
            markerHeight="6"
            orient="auto-start-reverse"
          >
            {/* Takes each line's own stroke, so a lit link has a lit head. */}
            <path d="M0,0 L6,3 L0,6 z" fill="context-stroke" />
          </marker>
        </defs>
        {map.edges.map((edge) => {
          const from = map.nodes.find((node) => node.id === edge.from);
          const to = map.nodes.find((node) => node.id === edge.to);
          if (from === undefined || to === undefined) return null;
          // Stop short of the node icons so arrowheads stay visible.
          const length = Math.hypot(to.x - from.x, to.y - from.y) || 1;
          const inset = (ICON_SIZE / 2 + 5) / length;
          const x1 = from.x + (to.x - from.x) * inset;
          const y1 = from.y + (to.y - from.y) * inset;
          const x2 = to.x - (to.x - from.x) * inset;
          const y2 = to.y - (to.y - from.y) * inset;
          const marker = `url(#${markerId})`;
          return (
            <line
              key={`${edge.from}-${edge.to}`}
              x1={x1}
              y1={y1}
              x2={x2}
              y2={y2}
              className={EDGE_CLASS[edge.state]}
              stroke="currentColor"
              strokeWidth={1.5}
              strokeDasharray={DASHED.has(edge.state) ? "3 3" : undefined}
              markerEnd={
                edge.state === "uses_it" || edge.state === "uses_both" ? marker : undefined
              }
              markerStart={
                edge.state === "uses_this" || edge.state === "uses_both" ? marker : undefined
              }
            />
          );
        })}
        {map.nodes.map((node) => (
          <g key={node.id}>
            <MeshDeviceIcon
              kind={kindOf(node)}
              aria-hidden
              x={node.x - ICON_SIZE / 2}
              y={node.y - ICON_SIZE / 2}
              width={ICON_SIZE}
              height={ICON_SIZE}
              className={cn(
                node.kind === "self"
                  ? "text-(--instrument-lit)"
                  : node.kind === "relayed"
                    ? "text-(--instrument-dim)"
                    : "text-foreground",
              )}
            />
            {/* Outside the ring, away from its links; the halo keeps a crossing link off the text. */}
            <text
              x={node.x}
              y={
                node.kind === "self" || node.y < selfY
                  ? node.y - ICON_SIZE / 2 - 7
                  : node.y + ICON_SIZE / 2 + 15
              }
              textAnchor="middle"
              strokeWidth={4}
              strokeLinejoin="round"
              className="fill-current stroke-background font-chrome text-3xs text-foreground [paint-order:stroke]"
            >
              {node.kind === "self" ? gt`${{ machine: node.name }} (this machine)` : node.name}
            </text>
          </g>
        ))}
      </svg>
      {legend.length === 0 ? null : (
        <p className="flex flex-wrap gap-x-4 gap-y-1 font-chrome text-3xs text-muted-foreground">
          {legend.map(([state, label]) => (
            <span key={state} className="inline-flex items-center gap-1.5">
              <svg aria-hidden viewBox="0 0 16 4" className="h-1 w-4">
                <line
                  x1="0"
                  y1="2"
                  x2="16"
                  y2="2"
                  className={EDGE_CLASS[state]}
                  stroke="currentColor"
                  strokeWidth={2}
                  strokeDasharray={DASHED.has(state) ? "3 3" : undefined}
                />
              </svg>
              {label}
            </span>
          ))}
        </p>
      )}
    </div>
  );
}
