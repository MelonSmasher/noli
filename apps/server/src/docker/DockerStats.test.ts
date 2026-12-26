import { describe, expect, it } from "@effect/vitest";
import {
  DOCKER_STATS_BUDGET_BYTES,
  DOCKER_STATS_LANES_MAX,
  DOCKER_STATS_STALE_MS,
  DOCKER_STATS_STREAMS_MAX,
  DockerStatsEvent,
  ThreadId,
} from "@noli/contracts";
import * as Schema from "effect/Schema";

import {
  allotDockerStats,
  dockerStatsEvent,
  dockerStatsReading,
  dockerStatsValue,
  type DockerStatsLatest,
} from "./DockerStats.ts";

const encodeEvent = Schema.encodeSync(Schema.toCodecJson(DockerStatsEvent));

/** A line of `/containers/{id}/stats` as Docker 29 sends it on cgroup v2, trimmed. */
const line = (input: {
  readonly read: string;
  readonly cpuNs: number;
  readonly systemNs: number;
  readonly rx: number;
  readonly tx: number;
}) => ({
  read: input.read,
  cpu_stats: {
    cpu_usage: { total_usage: input.cpuNs },
    system_cpu_usage: input.systemNs,
    online_cpus: 32,
  },
  memory_stats: {
    usage: 300 * 1024 * 1024,
    stats: { inactive_file: 100 * 1024 * 1024 },
    limit: 512 * 1024 * 1024,
  },
  networks: {
    eth0: { rx_bytes: input.rx, tx_bytes: input.tx },
    eth1: { rx_bytes: 1000, tx_bytes: 0 },
  },
});

describe("Docker stats", () => {
  it("reads CPU per core, memory without page cache and network rates from two readings", () => {
    const from = dockerStatsReading(
      line({ read: "2026-12-19T16:56:36.000000000Z", cpuNs: 1e9, systemNs: 1e12, rx: 0, tx: 0 }),
    );
    // Two seconds later: half a core of 32 busy, 2 MB in and 1 MB out.
    const to = dockerStatsReading(
      line({
        read: "2026-12-19T16:56:38.000000000Z",
        cpuNs: 2e9,
        systemNs: 1e12 + 64e9,
        rx: 2_000_000,
        tx: 1_000_000,
      }),
    );
    expect(from).not.toBeNull();
    expect(to).not.toBeNull();
    const value = dockerStatsValue(from!, to!);
    expect(value?.cpuPercent).toBeCloseTo(50);
    expect(value?.memoryBytes).toBe(200 * 1024 * 1024);
    expect(value?.memoryLimitBytes).toBe(512 * 1024 * 1024);
    expect(value?.receivedPerSecond).toBe(1_000_000);
    expect(value?.sentPerSecond).toBe(500_000);
    // A stopped container keeps streaming zeroed readings; they say nothing.
    expect(
      dockerStatsReading({
        read: "2026-12-19T16:56:40Z",
        cpu_stats: { cpu_usage: { total_usage: 0 } },
        memory_stats: {},
      }),
    ).toBeNull();
  });

  it("reads Windows containers, whose engine counts in 100 ns and has no system time", () => {
    const windows = (read: string, usage: number) =>
      dockerStatsReading({
        read,
        num_procs: 8,
        cpu_stats: { cpu_usage: { total_usage: usage } },
        memory_stats: { commitbytes: 90 * 1024 * 1024, privateworkingset: 40 * 1024 * 1024 },
        networks: { nat: { rx_bytes: 0, tx_bytes: 0 } },
      })!;
    // One core and a half busy for two seconds.
    const value = dockerStatsValue(
      windows("2026-12-19T16:56:36Z", 5e7),
      windows("2026-12-19T16:56:38Z", 5e7 + 3e7),
    );
    expect(value?.cpuPercent).toBeCloseTo(150);
    expect(value?.memoryBytes).toBe(40 * 1024 * 1024);
  });

  it("keeps a subscriber's window within the wire budget at the stream cap, framing included", () => {
    const lanes = new Map(
      Array.from({ length: DOCKER_STATS_LANES_MAX }, (_, index) => [`thread:${index}`, index]),
    );
    const latest: Array<readonly [string, DockerStatsLatest]> = Array.from(
      { length: DOCKER_STATS_STREAMS_MAX },
      (_, index) => [
        `${index.toString(16).padStart(12, "f")}${"0".repeat(52)}`,
        {
          // Past anything real: 64 cores busy, a terabyte of memory under a limit, 10 GB/s.
          laneId: `thread:${DOCKER_STATS_LANES_MAX - 1 - index}`,
          value: {
            cpuPercent: 6399.94,
            memoryBytes: 1024 ** 4 - 1,
            memoryLimitBytes: 1024 ** 4,
            receivedPerSecond: 10 * 1024 ** 3,
            sentPerSecond: 10 * 1024 ** 3,
          },
          atMs: 10_000,
        },
      ],
    );
    const stale: readonly [string, DockerStatsLatest] = [
      "stale",
      { laneId: "thread:0", value: latest[0]![1].value, atMs: 0 },
    ];
    const event = dockerStatsEvent({
      lanes,
      latest: [...latest, stale],
      nowMs: 10_000 + DOCKER_STATS_STALE_MS - 1,
      running: 99_999,
      machine: { cpus: 256, memoryBytes: 2 * 1024 ** 4 },
    });
    expect(event.samples).toHaveLength(DOCKER_STATS_STREAMS_MAX);
    const requestId = String(Number.MAX_SAFE_INTEGER);
    const chunk = JSON.stringify({ _tag: "Chunk", requestId, values: [encodeEvent(event)] });
    const ack = JSON.stringify({ _tag: "Ack", requestId });
    expect(chunk.length + ack.length).toBeLessThan(DOCKER_STATS_BUDGET_BYTES);
  });

  it("gives the streams to the most recently active threads, projects last", () => {
    const candidate = (id: string, thread: string | null, createdAtMs = 0) => ({
      id,
      laneId: thread === null ? "project:p" : `thread:${thread}`,
      threadId: thread === null ? null : ThreadId.make(thread),
      createdAtMs,
    });
    const activity = { idle: 1, busy: 9, working: Number.MAX_SAFE_INTEGER } as Record<
      string,
      number
    >;
    const chosen = allotDockerStats(
      [
        candidate("kept", null),
        candidate("idle", "idle"),
        candidate("busy-old", "busy", 1),
        candidate("busy-new", "busy", 2),
        candidate("working", "working"),
      ],
      (threadId) => activity[threadId] ?? 0,
      3,
    );
    expect(chosen.map(({ id }) => id)).toEqual(["working", "busy-new", "busy-old"]);
  });
});
