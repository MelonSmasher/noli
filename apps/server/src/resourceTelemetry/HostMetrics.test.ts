import { assert, describe, it } from "@effect/vitest";
import type {
  HostMetricsSample,
  HostPowerSnapshot,
  ResourceMonitorHelloEvent,
  ResourceMonitorHostCountersPayload,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PlatformError from "effect/PlatformError";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";

import * as HostPowerMonitor from "../background/HostPowerMonitor.ts";
import * as HostMetrics from "./HostMetrics.ts";
import * as NativeTelemetryClient from "./NativeTelemetryClient.ts";

const MiB = 1024 ** 2;
const GiB = 1024 ** 3;

const power = (onBattery: "true" | "false"): HostPowerSnapshot => ({
  source: "electron-main",
  idle: "false",
  idleSeconds: 0,
  locked: "false",
  suspended: false,
  onBattery,
  lowPowerMode: "false",
  thermalState: "nominal",
  stale: false,
  updatedAt: DateTime.makeUnsafe(0),
});

const layerPower = (onBattery: "true" | "false" = "false") =>
  Layer.effect(HostPowerMonitor.HostPowerMonitor, HostPowerMonitor.make(power(onBattery)));

// A two-CPU Linux host. Every /proc/stat read is one tick: each CPU does 50 ms of work and idles
// 50 ms, eth0 receives 2 MiB and sends 1 MiB, and sda reads 1 MiB.
const linux = () => {
  const host = { ticks: 0 };
  const files: Record<string, () => string> = {
    "/proc/self/cgroup": () => "0::/\n",
    "/proc/self/status": () => "Cpus_allowed_list:\t0-1\n",
    "/proc/stat": () => {
      const n = ++host.ticks;
      return [0, 1].map((cpu) => `cpu${cpu} ${50 * n} 0 0 ${50 * n} 0 0 0 0\n`).join("");
    },
    "/proc/meminfo": () => `MemTotal: ${8 * 1024 * 1024} kB\nMemAvailable: ${6 * 1024 * 1024} kB\n`,
    "/proc/net/dev": () =>
      [
        "Inter-| Receive | Transmit",
        " face |bytes packets errs drop fifo frame compressed multicast|bytes",
        `    lo: 100 0 0 0 0 0 0 0 100 0 0 0 0 0 0 0`,
        `  eth0: ${2 * MiB * host.ticks} 0 0 0 0 0 0 0 ${MiB * host.ticks} 0 0 0 0 0 0 0`,
      ].join("\n"),
    "/proc/diskstats": () =>
      `   8       0 sda 1 0 ${2048 * host.ticks} 0 1 0 0 0 0 0 0 0 0 0 0 0 0\n` +
      `   8       1 sda1 1 0 ${2048 * host.ticks} 0 1 0 0 0 0 0 0 0 0 0 0 0 0\n`,
  };
  const physical = new Set(["/sys/class/net/eth0/device", "/sys/block/sda/device"]);
  const layer = Layer.mergeAll(
    FileSystem.layerNoop({
      readFileString: (path) => {
        const read = files[path];
        return read
          ? Effect.sync(read)
          : Effect.fail(
              PlatformError.systemError({
                _tag: "NotFound",
                module: "FileSystem",
                method: "readFileString",
                pathOrDescriptor: path,
              }),
            );
      },
      exists: (path) => Effect.succeed(physical.has(path)),
    }),
    Layer.succeed(HostProcess.Platform, "linux"),
    NativeTelemetryClient.layerTest(),
  );
  return { host, layer };
};

const withLinux = <A, E>(
  test: (host: { ticks: number }) => Effect.Effect<A, E, HostMetrics.HostMetrics>,
  onBattery: "true" | "false" = "false",
) => {
  const { host, layer } = linux();
  return test(host).pipe(
    Effect.provide(
      HostMetrics.layer.pipe(Layer.provide(Layer.mergeAll(layer, layerPower(onBattery)))),
    ),
  );
};

const take = (count: number) =>
  Effect.gen(function* () {
    const metrics = yield* HostMetrics.HostMetrics;
    return yield* metrics.samples.pipe(Stream.take(count), Stream.runCollect, Effect.forkChild);
  });

const isDone = (fiber: Fiber.Fiber<unknown, unknown>) => fiber.pollUnsafe() !== undefined;

describe("HostMetrics on Linux", () => {
  it.effect("reads nothing while nobody subscribes", () =>
    withLinux((host) =>
      Effect.gen(function* () {
        yield* TestClock.adjust("1 minute");
        assert.strictEqual(host.ticks, 0);
      }),
    ),
  );

  it.effect("serves every subscriber from one sampler and stops when the last one leaves", () =>
    withLinux((host) =>
      Effect.gen(function* () {
        const first = yield* take(2);
        const second = yield* take(2);
        // Primes at once, measures a second later, then every two seconds.
        yield* TestClock.adjust("1 second");
        yield* TestClock.adjust("2 seconds");
        const samples = [...(yield* Fiber.join(first))];
        assert.deepStrictEqual([...(yield* Fiber.join(second))], samples);
        assert.strictEqual(host.ticks, 3);

        const [one, two] = samples as [HostMetricsSample, HostMetricsSample];
        assert.deepStrictEqual(one.cpu, { utilization: 0.5, cores: 2 });
        assert.deepStrictEqual(one.memory, { usedBytes: 2 * GiB, totalBytes: 8 * GiB });
        // The partition and loopback are not counted again.
        assert.deepStrictEqual(one.network, {
          receivedBytesPerSecond: 2 * MiB,
          transmittedBytesPerSecond: MiB,
        });
        assert.deepStrictEqual(one.disk, { readBytesPerSecond: MiB, writtenBytesPerSecond: 0 });
        assert.strictEqual(two.cadenceMs, 2_000);
        assert.deepStrictEqual(two.network, {
          receivedBytesPerSecond: MiB,
          transmittedBytesPerSecond: MiB / 2,
        });

        yield* TestClock.adjust("1 minute");
        assert.strictEqual(host.ticks, 3);
      }),
    ),
  );

  it.effect("answers a viewer back within 30 seconds at once, and primes again after that", () =>
    withLinux((host) =>
      Effect.gen(function* () {
        const opened = yield* take(1);
        yield* TestClock.adjust("1 second");
        yield* Fiber.join(opened);

        yield* TestClock.adjust("10 seconds");
        assert.strictEqual(host.ticks, 2);
        const back = yield* take(1);
        yield* TestClock.adjust("0 millis");
        assert.isTrue(isDone(back));
        assert.strictEqual(host.ticks, 3);

        yield* TestClock.adjust("31 seconds");
        const later = yield* take(1);
        yield* TestClock.adjust("999 millis");
        assert.isFalse(isDone(later));
        yield* TestClock.adjust("1 millis");
        assert.isTrue(isDone(later));
      }),
    ),
  );

  it.effect("samples every five seconds on battery", () =>
    withLinux(
      () =>
        Effect.gen(function* () {
          const samples = yield* take(2);
          yield* TestClock.adjust("1 second");
          yield* TestClock.adjust("4999 millis");
          assert.isFalse(isDone(samples));
          yield* TestClock.adjust("1 millis");
          const [, second] = [...(yield* Fiber.join(samples))];
          assert.strictEqual(second?.cadenceMs, 5_000);
        }),
      "true",
    ),
  );
});

const hello: ResourceMonitorHelloEvent = {
  version: 3,
  type: "hello",
  sidecarVersion: "0.1.0",
  sidecarPid: 4242,
  platform: "macos",
  arch: "aarch64",
  capabilities: {
    cumulativeCpuTime: true,
    currentCpuPercent: true,
    residentMemory: true,
    virtualMemory: true,
    ioBytes: true,
    processStartTime: true,
    processTree: true,
    hostCounters: true,
  },
};

const health = (ready: boolean): NativeTelemetryClient.NativeTelemetryClientHealth => ({
  status: ready ? "healthy" : "unavailable",
  hello: ready ? Option.some(hello) : Option.none(),
  lastSampleAt: Option.none(),
  lastError: Option.none(),
  restartCount: 0,
  sampleIntervalMs: 0,
});

const UNPRIMED: ResourceMonitorHostCountersPayload = {
  primed: false,
  elapsedMs: 0,
  collectionDurationMicros: 40,
};
const PRIMED: ResourceMonitorHostCountersPayload = {
  primed: true,
  elapsedMs: 2_000,
  collectionDurationMicros: 40,
  cpu: { utilization: 0.25, cores: 8 },
  memory: { totalBytes: 16 * GiB, availableBytes: 12 * GiB },
  network: { receivedBytes: 4 * MiB, transmittedBytes: 2 * MiB },
  disk: { readBytes: 8 * MiB, writtenBytes: 0 },
};
const FAILED = "fail" as const;
// A request that waits out the client's 1 s timeout before failing.
const TIMED_OUT = "timeout" as const;

// A macOS host whose sidecar answers from a script, then with PRIMED.
const withSidecar = <A, E>(
  test: (sidecar: {
    requests: number;
    readonly script: Array<ResourceMonitorHostCountersPayload | typeof FAILED | typeof TIMED_OUT>;
    readonly setReady: (ready: boolean) => Effect.Effect<void>;
  }) => Effect.Effect<A, E, HostMetrics.HostMetrics>,
  initiallyReady: boolean,
) => {
  const listeners = new Set<(health: NativeTelemetryClient.NativeTelemetryClientHealth) => void>();
  let current = health(initiallyReady);
  const sidecar = {
    requests: 0,
    script: [] as Array<ResourceMonitorHostCountersPayload | typeof FAILED | typeof TIMED_OUT>,
    setReady: (ready: boolean) =>
      Effect.sync(() => {
        current = health(ready);
        for (const listener of listeners) listener(current);
      }),
  };
  const native = NativeTelemetryClient.layerTest({
    health: Effect.sync(() => current),
    subscribeHealth: Effect.sync(() => ({
      latest: current,
      changes: Stream.callback<NativeTelemetryClient.NativeTelemetryClientHealth>((queue) =>
        Effect.acquireRelease(
          Effect.sync(() => {
            const listener = (next: NativeTelemetryClient.NativeTelemetryClientHealth) => {
              Queue.offerUnsafe(queue, next);
            };
            listeners.add(listener);
            return listener;
          }),
          (listener) => Effect.sync(() => listeners.delete(listener)),
        ),
      ),
    })),
    hostCounters: Effect.suspend(() => {
      sidecar.requests += 1;
      const next = sidecar.script.shift() ?? PRIMED;
      const failed = new NativeTelemetryClient.NativeTelemetryUnavailable({ reason: "timed out" });
      return next === FAILED
        ? Effect.fail(failed)
        : next === TIMED_OUT
          ? Effect.sleep("1 second").pipe(Effect.andThen(Effect.fail(failed)))
          : Effect.succeed(next);
    }),
  });
  return test(sidecar).pipe(
    Effect.provide(
      HostMetrics.layer.pipe(
        Layer.provide(
          Layer.mergeAll(
            native,
            layerPower(),
            FileSystem.layerNoop({}),
            Layer.succeed(HostProcess.Platform, "darwin"),
          ),
        ),
      ),
    ),
  );
};

describe("HostMetrics from the resource monitor", () => {
  it.effect("asks nothing while the sidecar cannot answer, then resumes when it can", () =>
    withSidecar(
      (sidecar) =>
        Effect.gen(function* () {
          const samples = yield* take(1);
          yield* TestClock.adjust("1 minute");
          assert.strictEqual(sidecar.requests, 0);
          assert.isFalse(isDone(samples));

          sidecar.script.push(UNPRIMED);
          yield* sidecar.setReady(true);
          // Lets the woken sampler reach its sleep before the clock moves.
          yield* TestClock.adjust("0 millis");
          yield* TestClock.adjust("1 second");
          const [sample] = [...(yield* Fiber.join(samples))];
          assert.strictEqual(sidecar.requests, 2);
          assert.deepStrictEqual(sample?.network, {
            receivedBytesPerSecond: 2 * MiB,
            transmittedBytesPerSecond: MiB,
          });
          assert.deepStrictEqual(sample?.memory, { usedBytes: 4 * GiB, totalBytes: 16 * GiB });
        }),
      false,
    ),
  );

  it.effect("holds its values through one failed request and clears them after two", () =>
    withSidecar(
      (sidecar) =>
        Effect.gen(function* () {
          sidecar.script.push(UNPRIMED, PRIMED, FAILED, PRIMED, FAILED, FAILED);
          const samples = yield* take(3);
          yield* TestClock.adjust("1 second");
          for (let tick = 0; tick < 4; tick++) yield* TestClock.adjust("2 seconds");
          const [held, again, cleared] = [...(yield* Fiber.join(samples))];
          assert.isNotNull(held?.cpu);
          assert.isNotNull(again?.cpu);
          assert.deepStrictEqual(
            [cleared?.cpu, cleared?.memory, cleared?.network, cleared?.disk],
            [null, null, null, null],
          );
          assert.strictEqual(sidecar.requests, 6);
        }),
      true,
    ),
  );

  it.effect("keeps its rate through a request that times out, so the traces see no gap", () =>
    withSidecar(
      (sidecar) =>
        Effect.gen(function* () {
          sidecar.script.push(UNPRIMED, PRIMED, TIMED_OUT, PRIMED);
          const samples = yield* take(2);
          yield* TestClock.adjust("1 second");
          // The timed-out tick takes 1 s of the next tick's 2 s wait, not 1 s on top of it.
          yield* TestClock.adjust("2 seconds");
          yield* TestClock.adjust("1 second");
          yield* TestClock.adjust("1 second");
          const [before, after] = [...(yield* Fiber.join(samples))];
          assert.strictEqual((after?.sampledAt ?? 0) - (before?.sampledAt ?? 0), 4_000);
          assert.strictEqual(sidecar.requests, 4);
        }),
      true,
    ),
  );

  it.effect("clears once and parks when the sidecar goes away", () =>
    withSidecar(
      (sidecar) =>
        Effect.gen(function* () {
          sidecar.script.push(UNPRIMED);
          const samples = yield* take(3);
          yield* TestClock.adjust("1 second");
          assert.strictEqual(sidecar.requests, 2);

          yield* sidecar.setReady(false);
          yield* TestClock.adjust("2 seconds");
          yield* TestClock.adjust("1 minute");
          assert.strictEqual(sidecar.requests, 2);
          assert.isFalse(isDone(samples));

          yield* sidecar.setReady(true);
          yield* TestClock.adjust("0 millis");
          const [, cleared, resumed] = [...(yield* Fiber.join(samples))];
          assert.isNull(cleared?.cpu);
          assert.isNotNull(resumed?.cpu);
          assert.strictEqual(sidecar.requests, 3);
        }),
      true,
    ),
  );
});
