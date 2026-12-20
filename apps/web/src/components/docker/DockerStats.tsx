import type { DockerLaneStats, DockerStatsView } from "@noli/client-runtime/docker/stats";
import type { DockerLaneId } from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { createContext, use, useEffect, useState } from "react";

import { formatFixed } from "../../lib/formatBytes";
import { dockerEnvironment } from "../../state/docker";
import { useEnvironmentQuerySelector } from "../../state/query";
import type { MeterTone } from "../motion/BrailleMeter";
import { createDockerLaneTracker, type DockerLaneTracker } from "./dockerLaneTracker";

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

export const memoryTone = (percent: number): MeterTone =>
  percent >= 95 ? "error" : percent >= 80 ? "warning" : null;
