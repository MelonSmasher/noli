import type {
  DockerContainerStats,
  DockerLaneStats,
  DockerStatsView,
} from "@noli/client-runtime/docker/stats";
import type { DockerLaneId } from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { part, plural, useGT } from "gt-react";
import { createContext, use, useEffect, useState } from "react";

import { formatBytes, formatFixed } from "../../lib/formatBytes";
import { cn } from "../../lib/utils";
import { dockerEnvironment } from "../../state/docker";
import { useEnvironmentQuerySelector } from "../../state/query";
import { BrailleMeter, type MeterTone } from "../motion/BrailleMeter";
import { createDockerLaneTracker, type DockerLaneTracker } from "./dockerLaneTracker";
import { Mono } from "./DockerSchematic";

type StatsAtom = ReturnType<typeof dockerEnvironment.stats>;
type StatsResult = AsyncResult.AsyncResult<DockerStatsView, unknown>;

/** The stats a map or thread block shows: null while hidden or not served by the machine. */
export interface DockerStatsSurface {
  readonly atom: StatsAtom | null;
  /** A ref for a lane's element, so stats follow the lanes on screen. */
  readonly observe: DockerLaneTracker["observe"] | null;
}

export const DockerStatsContext = createContext<DockerStatsSurface>({ atom: null, observe: null });

/** The lanes on screen, sorted, once scrolling settles. */
export function useVisibleDockerLanes() {
  const [lanes, setLanes] = useState<ReadonlyArray<DockerLaneId>>([]);
  const [tracker] = useState(() => createDockerLaneTracker(setLanes));
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- holds the IntersectionObserver that watches the lanes while mounted
  useEffect(() => {
    tracker.start();
    return tracker.dispose;
  }, [tracker]);
  return { lanes, observe: tracker.observe };
}

const selectView = (result: StatsResult) => AsyncResult.getOrElse(result, () => null);
// One selector per lane, so a lane renders again only when its own stats change.
const laneSelectors = new Map<DockerLaneId, (result: StatsResult) => DockerLaneStats | null>();
const laneSelector = (laneId: DockerLaneId) => {
  let select = laneSelectors.get(laneId);
  if (select === undefined) {
    select = (result) => AsyncResult.getOrElse(result, () => null)?.lanes.get(laneId) ?? null;
    laneSelectors.set(laneId, select);
  }
  return select;
};

/** A lane's summed samples; `active` is false while stats are off for this surface. */
export function useDockerLaneStats(laneId: DockerLaneId) {
  const { atom } = use(DockerStatsContext);
  const stats = useEnvironmentQuerySelector(atom, laneSelector(laneId));
  return { active: atom !== null, stats };
}

export function useDockerStatsView(): DockerStatsView | null {
  const { atom } = use(DockerStatsContext);
  return useEnvironmentQuerySelector(atom, selectView);
}

/** `6.2%` below ten, `37%` above. */
export const formatCpuPercent = (percent: number) =>
  `${percent < 10 ? formatFixed(percent, 1) : formatFixed(Math.round(percent), 0)}%`;
const formatRate = (bytesPerSecond: number) => `${formatBytes(bytesPerSecond)}/s`;

export const memoryTone = (percent: number): MeterTone =>
  percent >= 95 ? "error" : percent >= 80 ? "warning" : null;

const MODULE_METER_CELLS = 6;
const PANEL_METER_CELLS = 3;
const READOUT_METER_CELLS = 12;
const NO_READING = "–";

/** "3 of 5 sampled · cpu 37% · 707 MB": a lane's totals and what they cover. */
export function dockerLaneStatsParts(
  stats: DockerLaneStats | null,
  running: number,
  gt: ReturnType<typeof useGT>,
): ReadonlyArray<string> {
  const sampled = stats?.sampled ?? 0;
  return [
    gt`${{ sampled }} of ${{ running }} sampled`,
    ...(stats === null
      ? []
      : [
          gt({
            context: "Docker stats, CPU use",
          })`cpu ${{ percent: formatCpuPercent(stats.cpuPercent) }}`,
          formatBytes(stats.memoryBytes),
        ]),
  ];
}

function Reading({
  label,
  value,
  cells,
  tone = null,
  text,
}: {
  readonly label: string;
  readonly value: number;
  readonly cells: number;
  readonly tone?: MeterTone;
  readonly text: string;
}) {
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <Mono className="shrink-0 text-muted-foreground">{label}</Mono>
      <BrailleMeter value={value} cells={cells} tone={tone} className="text-xs" />
      <Mono className="ms-auto shrink-0 tabular-nums text-foreground/85">{text}</Mono>
    </span>
  );
}

/**
 * A running module's live CPU and memory as small braille meters, and its network rates as text
 * on the map. CPU fills at one core; memory against its limit, or the machine without one.
 */
export function DockerModuleStats({
  stats,
  layout,
}: {
  readonly stats: DockerContainerStats | null;
  readonly layout: "map" | "panel";
}) {
  const gt = useGT();
  const cpuLabel = gt({ context: "Docker stats label, CPU" })`cpu`;
  const memoryLabel = gt({ context: "Docker stats label, memory" })`mem`;
  const cpu = stats === null ? NO_READING : formatCpuPercent(stats.cpuPercent);
  const memory = stats === null ? NO_READING : formatBytes(stats.memoryBytes);
  const memoryPercent = stats?.memoryPercent ?? 0;
  if (layout === "panel") {
    return (
      <div className="mt-1 flex min-w-0 flex-wrap items-center gap-x-4 gap-y-0.5">
        <Reading
          label={cpuLabel}
          value={Math.min(100, stats?.cpuPercent ?? 0)}
          cells={PANEL_METER_CELLS}
          text={cpu}
        />
        <Reading
          label={memoryLabel}
          value={memoryPercent}
          cells={PANEL_METER_CELLS}
          tone={memoryTone(memoryPercent)}
          text={memory}
        />
      </div>
    );
  }
  const idle = stats !== null && stats.receivedPerSecond === 0 && stats.sentPerSecond === 0;
  return (
    <div className="mt-1.5 flex flex-col gap-0.5">
      <Reading
        label={cpuLabel}
        value={Math.min(100, stats?.cpuPercent ?? 0)}
        cells={MODULE_METER_CELLS}
        text={cpu}
      />
      <Reading
        label={memoryLabel}
        value={memoryPercent}
        cells={MODULE_METER_CELLS}
        tone={memoryTone(memoryPercent)}
        text={memory}
      />
      <span className="flex min-w-0 items-center gap-1.5">
        <Mono className="shrink-0 text-muted-foreground">
          {gt({ context: "Docker stats label, network" })`net`}
        </Mono>
        <Mono className="min-w-0 truncate tabular-nums text-foreground/85">
          {stats === null
            ? NO_READING
            : idle
              ? gt({ context: "Docker network, no traffic" })`idle`
              : gt`↓ ${{ received: formatRate(stats.receivedPerSecond) }} ↑ ${{ sent: formatRate(stats.sentPerSecond) }}`}
        </Mono>
      </span>
    </div>
  );
}

/**
 * The readout's live line: the sampled CPU and memory of agents' containers against the
 * machine's, and what the sums cover.
 */
export function DockerLiveLine() {
  const gt = useGT();
  const view = useDockerStatsView();
  if (view === null) return null;
  if (view.running === 0) {
    return (
      <div className="border-t border-border/70 pt-2.5">
        <Mono className="text-muted-foreground">{gt`No agent containers running`}</Mono>
      </div>
    );
  }
  const cpuShare = view.cpus > 0 ? view.cpuPercent / view.cpus : 0;
  const memoryShare =
    view.machineMemoryBytes > 0 ? (view.memoryBytes / view.machineMemoryBytes) * 100 : 0;
  const partial = view.sampled < view.running;
  return (
    <div className="flex flex-wrap items-center gap-x-6 gap-y-1.5 border-t border-border/70 pt-2.5">
      <span className="flex items-center gap-2">
        <Mono className="text-muted-foreground">{gt`agents’ cpu`}</Mono>
        <BrailleMeter value={cpuShare} cells={READOUT_METER_CELLS} className="text-xs" />
        <Mono className="tabular-nums text-foreground/85">
          {gt`${{ percent: formatCpuPercent(view.cpuPercent) }} of ${plural({ count: view.cpus }, { one: part`${{ count: view.cpus }} core`, other: part`${{ count: view.cpus }} cores` })}`}
        </Mono>
      </span>
      <span className="flex items-center gap-2">
        <Mono className="text-muted-foreground">{gt`memory`}</Mono>
        <BrailleMeter
          value={memoryShare}
          cells={READOUT_METER_CELLS}
          tone={memoryTone(memoryShare)}
          className="text-xs"
        />
        <Mono className="tabular-nums text-foreground/85">
          {gt`${{ used: formatBytes(view.memoryBytes) }} of ${{ total: formatBytes(view.machineMemoryBytes) }}`}
        </Mono>
      </span>
      <span aria-hidden className="flex-1" />
      <Mono
        className={cn(
          "tabular-nums",
          partial ? "text-muted-foreground" : "text-(--instrument-lit-ink)",
        )}
      >
        {gt`sampled: ${{ sampled: view.sampled }} of ${{ running: view.running }} running`}
      </Mono>
    </div>
  );
}
