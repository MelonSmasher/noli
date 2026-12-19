import { DOCKER_STATS_ID_LENGTH, type DockerLaneId, type DockerStatsEvent } from "@noli/contracts";

/** One container's latest sample. */
export interface DockerContainerStats {
  /** 100 per core. */
  readonly cpuPercent: number;
  readonly memoryBytes: number;
  /** Null when no limit below the machine's is set. */
  readonly memoryLimitBytes: number | null;
  /** Of its limit, or of the machine's memory without one. */
  readonly memoryPercent: number;
  readonly receivedPerSecond: number;
  readonly sentPerSecond: number;
}

/** Sums of a set of samples; `sampled` says how many containers they cover. */
export interface DockerStatsTotals {
  readonly sampled: number;
  readonly cpuPercent: number;
  readonly memoryBytes: number;
}

export interface DockerLaneStats extends DockerStatsTotals {
  /** By short container ID: `dockerContainerStats` looks one up. */
  readonly containers: ReadonlyMap<string, DockerContainerStats>;
}

/** One machine's stats as a page or block shows them, summed in the client. */
export interface DockerStatsView extends DockerStatsTotals {
  readonly cpus: number;
  readonly machineMemoryBytes: number;
  /** Running Thread and Project containers in scope: what `sampled` is out of. */
  readonly running: number;
  readonly lanes: ReadonlyMap<DockerLaneId, DockerLaneStats>;
}

const KIB = 1024;
const percentOf = (value: number, of: number) => (of > 0 ? (value / of) * 100 : 0);

/** Reads a message against the lanes the subscription named, as its samples index them. */
export function dockerStatsView(
  event: DockerStatsEvent,
  lanes: ReadonlyArray<DockerLaneId>,
): DockerStatsView {
  const byLane = new Map<
    DockerLaneId,
    {
      sampled: number;
      cpuPercent: number;
      memoryBytes: number;
      containers: Map<string, DockerContainerStats>;
    }
  >();
  let cpuPercent = 0;
  let memoryBytes = 0;
  for (const [index, id, cpu, memoryKib, limitKib, receivedKib, sentKib] of event.samples) {
    const memory = memoryKib * KIB;
    const limit = limitKib * KIB;
    const laneId = lanes[index];
    if (laneId === undefined) continue;
    let lane = byLane.get(laneId);
    if (lane === undefined) {
      lane = { sampled: 0, cpuPercent: 0, memoryBytes: 0, containers: new Map() };
      byLane.set(laneId, lane);
    }
    lane.sampled += 1;
    lane.cpuPercent += cpu;
    lane.memoryBytes += memory;
    lane.containers.set(id, {
      cpuPercent: cpu,
      memoryBytes: memory,
      memoryLimitBytes: limit > 0 ? limit : null,
      memoryPercent: percentOf(memory, limit > 0 ? limit : event.memoryBytes),
      receivedPerSecond: receivedKib * KIB,
      sentPerSecond: sentKib * KIB,
    });
    cpuPercent += cpu;
    memoryBytes += memory;
  }
  return {
    cpus: event.cpus,
    machineMemoryBytes: event.memoryBytes,
    running: event.running,
    sampled: event.samples.length,
    cpuPercent,
    memoryBytes,
    lanes: byLane,
  };
}

export const dockerContainerStats = (
  lane: DockerLaneStats | null | undefined,
  containerId: string,
): DockerContainerStats | null =>
  lane?.containers.get(containerId.slice(0, DOCKER_STATS_ID_LENGTH)) ?? null;
