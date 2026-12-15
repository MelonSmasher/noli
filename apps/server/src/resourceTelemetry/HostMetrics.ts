import {
  HOST_METRICS_BATTERY_CADENCE_MS,
  HOST_METRICS_CADENCE_MS,
  type HostMetricsSample,
  type ResourceMonitorHostCountersPayload,
} from "@noli/contracts";
import * as AgentScope from "@noli/shared/AgentScope";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";

import * as HostPowerMonitor from "../background/HostPowerMonitor.ts";
import {
  type CpuLoadReading,
  cgroupNumber,
  clampMemoryToCgroup,
  cpuLoadBetween,
  parseCpuList,
  pinnedCpu,
} from "./HostResources.ts";
import {
  type CounterPair,
  makeDeviceClassifier,
  parseDiskstats,
  parseMeminfo,
  parseProcNetDev,
  selectDevices,
  sumCounterDeltas,
} from "./linuxHostCounters.ts";
import * as NativeTelemetryClient from "./NativeTelemetryClient.ts";

/**
 * Load on this machine for the status bar. One sampler serves every subscriber and runs only
 * while someone subscribes; nothing in it starts a process.
 */
export class HostMetrics extends Context.Service<
  HostMetrics,
  { readonly samples: Stream.Stream<HostMetricsSample> }
>()("noli/resourceTelemetry/HostMetrics") {}

/** A delta over a longer gap is an average over idle time; the sampler primes again instead. */
export const MAX_DELTA_AGE_MS = 30_000;
/** After priming, the first value comes this soon rather than a whole cadence later. */
export const PRIME_DELAY_MS = 1_000;
/** Consecutive failed sidecar requests that clear the held values. */
export const SIDECAR_FAILURES_BEFORE_CLEAR = 2;
const CGROUP_LIMITS_TTL_MS = 60_000;
const CGROUP_ROOT = "/sys/fs/cgroup";

export interface LinuxReading {
  /** Monotonic milliseconds. */
  readonly at: number;
  readonly cpu: CpuLoadReading | null;
  readonly memory: { readonly totalBytes: number; readonly availableBytes: number } | null;
  readonly network: ReadonlyMap<string, CounterPair> | null;
  readonly disks: ReadonlyMap<string, CounterPair> | null;
}

const perSecond = (bytes: number, elapsedMs: number) => Math.round((bytes * 1000) / elapsedMs);
const roundShare = (share: number) => Math.round(share * 1000) / 1000;

const memoryOf = (memory: LinuxReading["memory"]): HostMetricsSample["memory"] =>
  memory === null || memory.totalBytes <= 0
    ? null
    : {
        usedBytes: Math.max(0, Math.round(memory.totalBytes - memory.availableBytes)),
        totalBytes: Math.round(memory.totalBytes),
      };

/** The sample between two Linux readings, or null when they are too far apart to compare. */
export function linuxSample(
  previous: LinuxReading,
  next: LinuxReading,
  sampledAt: number,
  cadenceMs: number,
): HostMetricsSample | null {
  const elapsedMs = next.at - previous.at;
  if (elapsedMs <= 0 || elapsedMs > MAX_DELTA_AGE_MS) return null;
  const load =
    previous.cpu !== null && next.cpu !== null ? cpuLoadBetween(previous.cpu, next.cpu) : null;
  const pair = (before: LinuxReading["network"], after: LinuxReading["network"]) =>
    before === null || after === null ? null : sumCounterDeltas(before, after);
  const network = pair(previous.network, next.network);
  const disk = pair(previous.disks, next.disks);
  return {
    sampledAt,
    cadenceMs,
    cpu:
      load === null || load.utilization === null
        ? null
        : { utilization: roundShare(load.utilization), cores: Math.max(1, load.cores) },
    memory: memoryOf(next.memory),
    network:
      network === null
        ? null
        : {
            receivedBytesPerSecond: perSecond(network[0], elapsedMs),
            transmittedBytesPerSecond: perSecond(network[1], elapsedMs),
          },
    disk:
      disk === null
        ? null
        : {
            readBytesPerSecond: perSecond(disk[0], elapsedMs),
            writtenBytesPerSecond: perSecond(disk[1], elapsedMs),
          },
  };
}

/** The sample from a primed sidecar answer, or null when it has no deltas yet. */
export function sidecarSample(
  payload: ResourceMonitorHostCountersPayload,
  sampledAt: number,
  cadenceMs: number,
): HostMetricsSample | null {
  if (!payload.primed || payload.elapsedMs <= 0) return null;
  const elapsedMs = payload.elapsedMs;
  return {
    sampledAt,
    cadenceMs,
    cpu:
      payload.cpu === undefined
        ? null
        : { utilization: roundShare(payload.cpu.utilization), cores: payload.cpu.cores },
    memory: memoryOf(payload.memory ?? null),
    network:
      payload.network === undefined
        ? null
        : {
            receivedBytesPerSecond: perSecond(payload.network.receivedBytes, elapsedMs),
            transmittedBytesPerSecond: perSecond(payload.network.transmittedBytes, elapsedMs),
          },
    disk:
      payload.disk === undefined
        ? null
        : {
            readBytesPerSecond: perSecond(payload.disk.readBytes, elapsedMs),
            writtenBytesPerSecond: perSecond(payload.disk.writtenBytes, elapsedMs),
          },
  };
}

export const clearedSample = (sampledAt: number, cadenceMs: number): HostMetricsSample => ({
  sampledAt,
  cadenceMs,
  cpu: null,
  memory: null,
  network: null,
  disk: null,
});

export const isSidecarReady = (health: NativeTelemetryClient.NativeTelemetryClientHealth) =>
  (health.status === "healthy" || health.status === "degraded") &&
  Option.getOrUndefined(health.hello)?.capabilities.hostCounters === true;

// Not currentTimeNanos, which follows wall-clock corrections and would skew the rates.
const monotonicMillis = Effect.map(Clock.monotonicTimeNanos, (nanos) => Number(nanos / 1_000_000n));
const epochMillis = Effect.map(DateTime.now, DateTime.toEpochMillis);

export const make = Effect.fn("makeHostMetrics")(function* () {
  const platform = yield* HostProcess.Platform;
  const fs = yield* FileSystem.FileSystem;
  const agentScope = yield* AgentScope.AgentScope;
  const native = yield* NativeTelemetryClient.NativeTelemetryClient;
  const hostPower = yield* HostPowerMonitor.HostPowerMonitor;

  const cadenceMs = hostPower.snapshot.pipe(
    Effect.map((power) =>
      power.onBattery === "true" ? HOST_METRICS_BATTERY_CADENCE_MS : HOST_METRICS_CADENCE_MS,
    ),
  );
  const readFile = (path: string) => fs.readFileString(path).pipe(Effect.orElseSucceed(() => ""));
  const exists = (path: string) => fs.exists(path).pipe(Effect.orElseSucceed(() => false));

  // The server's own cgroup (v2), resolved once; `/` inside a container.
  const serverCgroup = yield* Effect.cached(
    Effect.gen(function* () {
      const path = /^0::(\/.*)$/m.exec(yield* readFile("/proc/self/cgroup"))?.[1];
      return path === undefined ? null : `${CGROUP_ROOT}${path.replace(/\/$/, "")}`;
    }),
  );
  const limits = yield* Effect.cachedWithTTL(
    Effect.gen(function* () {
      const cgroup = yield* serverCgroup;
      const allowedCpus = parseCpuList(
        /^Cpus_allowed_list:\s*(\S+)$/m.exec(yield* readFile("/proc/self/status"))?.[1] ?? "",
      );
      const cpuMax = cgroup
        ? /^(\d+) (\d+)$/.exec((yield* readFile(`${cgroup}/cpu.max`)).trim())
        : null;
      const memoryMax = cgroup
        ? cgroupNumber(yield* readFile(`${cgroup}/memory.max`), /^(\d+)$/m)
        : null;
      return {
        allowedCpus,
        quota: cpuMax ? Number(cpuMax[1]) / Number(cpuMax[2]) : null,
        memoryMax,
      };
    }),
    `${CGROUP_LIMITS_TTL_MS} millis`,
  );
  const physicalInterfaces = makeDeviceClassifier((name) =>
    exists(`/sys/class/net/${name}/device`),
  );
  const physicalDisks = makeDeviceClassifier((name) => exists(`/sys/block/${name}/device`));

  const readLinux = Effect.fnUntraced(function* () {
    const cgroup = yield* serverCgroup;
    const { allowedCpus, quota, memoryMax } = yield* limits;
    const stat = yield* readFile("/proc/stat");
    const allCpus = new Set([...stat.matchAll(/^cpu(\d+) /gm)].map(([, id]) => Number(id)));
    const times = pinnedCpu(stat, allowedCpus ?? allCpus);
    const usage =
      quota !== null && cgroup !== null
        ? cgroupNumber(yield* readFile(`${cgroup}/cpu.stat`), /^usage_usec (\d+)$/m)
        : null;
    const host = parseMeminfo(yield* readFile("/proc/meminfo"));
    // Agents in a slice outside the server's cgroup use host memory, not its memory.max. The
    // slice is read only once discovered, so this never asks systemd.
    const slice = memoryMax === null ? undefined : yield* agentScope.discoveredSlice;
    const agentsOutside =
      cgroup !== null && slice !== undefined && !`${CGROUP_ROOT}${slice}/`.startsWith(`${cgroup}/`);
    const memory =
      host === null
        ? null
        : clampMemoryToCgroup(
            host,
            memoryMax !== null && cgroup !== null && !agentsOutside
              ? {
                  max: memoryMax,
                  current: cgroupNumber(yield* readFile(`${cgroup}/memory.current`), /^(\d+)$/m),
                  inactiveFile:
                    cgroupNumber(
                      yield* readFile(`${cgroup}/memory.stat`),
                      /^inactive_file (\d+)$/m,
                    ) ?? 0,
                }
              : null,
          );
    const interfaces = parseProcNetDev(yield* readFile("/proc/net/dev"));
    const devices = parseDiskstats(yield* readFile("/proc/diskstats"));
    const network = selectDevices(
      interfaces,
      yield* physicalInterfaces(interfaces.keys()),
      "all-but-loopback",
    );
    const disks = selectDevices(devices, yield* physicalDisks(devices.keys()), "none");
    const at = yield* monotonicMillis;
    return {
      at,
      cpu: times === null ? null : { ...times, quota, usage, at },
      memory,
      network: interfaces.size === 0 ? null : network,
      disks: devices.size === 0 ? null : disks,
    } satisfies LinuxReading;
  });

  // Ticks keep a fixed rate: the wait after a tick is its delay less the time the tick took, so a
  // slow read (a sidecar request that times out) does not push the next sample into a trace gap.
  const delayAfter = Effect.fnUntraced(function* (startedAt: number, delayMs: number) {
    return Math.max(0, delayMs - ((yield* monotonicMillis) - startedAt));
  });

  // Outlives the sampler, so a viewer back within MAX_DELTA_AGE_MS gets a value at once.
  const lastLinuxReading = yield* Ref.make<LinuxReading | null>(null);

  const linuxSamples = Stream.unwrap(
    Effect.sync(() => {
      let delayMs: number | null = null;
      return Stream.fromEffectRepeat(
        Effect.gen(function* () {
          if (delayMs !== null) yield* Effect.sleep(`${delayMs} millis`);
          const startedAt = yield* monotonicMillis;
          const next = yield* readLinux();
          const previous = yield* Ref.getAndSet(lastLinuxReading, next);
          const cadence = yield* cadenceMs;
          const sample =
            previous === null ? null : linuxSample(previous, next, yield* epochMillis, cadence);
          delayMs = yield* delayAfter(startedAt, sample === null ? PRIME_DELAY_MS : cadence);
          return sample;
        }),
      );
    }),
  );

  // macOS and Windows ask the sidecar, which keeps its own previous counters.
  const awaitSidecarReady = Effect.scoped(
    native.subscribeHealth.pipe(
      Effect.flatMap(({ latest, changes }) =>
        isSidecarReady(latest)
          ? Effect.void
          : changes.pipe(Stream.filter(isSidecarReady), Stream.runHead, Effect.asVoid),
      ),
    ),
  );

  const sidecarSamples = Stream.unwrap(
    Effect.sync(() => {
      let delayMs: number | null = null;
      let parked = false;
      let failures = 0;
      let showing: "values" | "cleared" | "nothing" = "nothing";
      const clear = Effect.gen(function* () {
        if (showing !== "values") return null;
        showing = "cleared";
        return clearedSample(yield* epochMillis, yield* cadenceMs);
      });
      return Stream.fromEffectRepeat(
        Effect.gen(function* () {
          if (parked) {
            // Parked: no ticks, requests or frames until the sidecar can answer again.
            yield* awaitSidecarReady;
            parked = false;
            delayMs = null;
          } else if (delayMs !== null) {
            yield* Effect.sleep(`${delayMs} millis`);
          }
          const startedAt = yield* monotonicMillis;
          if (!isSidecarReady(yield* native.health)) {
            parked = true;
            failures = 0;
            return yield* clear;
          }
          const cadence = yield* cadenceMs;
          const answer = yield* Effect.result(native.hostCounters);
          if (answer._tag === "Failure") {
            // One failure (a timeout behind a process sample) holds the values shown.
            failures += 1;
            delayMs = yield* delayAfter(startedAt, cadence);
            return failures >= SIDECAR_FAILURES_BEFORE_CLEAR ? yield* clear : null;
          }
          failures = 0;
          const sample = sidecarSample(answer.success, yield* epochMillis, cadence);
          delayMs = yield* delayAfter(startedAt, sample === null ? PRIME_DELAY_MS : cadence);
          if (sample !== null) showing = "values";
          return sample;
        }),
      );
    }),
  );

  const sampler = (platform === "linux" ? linuxSamples : sidecarSamples).pipe(
    Stream.filter((sample): sample is HostMetricsSample => sample !== null),
  );
  const samples = yield* Stream.share(sampler, {
    capacity: 1,
    strategy: "sliding",
    replay: 1,
  });
  return HostMetrics.of({ samples });
});

export const layer = Layer.effect(HostMetrics, make());
