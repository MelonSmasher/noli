import {
  DOCKER_STATS_ID_LENGTH,
  DOCKER_STATS_INTERVAL_MS,
  DOCKER_STATS_STALE_MS,
  DOCKER_STATS_STREAMS_MAX,
  DOCKER_UPDATE_COALESCE_MS,
  type DockerLaneId,
  type DockerResourceScope,
  type DockerStatsEvent,
  type DockerStatsSample,
  type DockerStatsSubscribeInput,
  type ThreadId,
} from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FiberMap from "effect/FiberMap";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as DockerEngine from "./DockerEngine.ts";
import * as DockerInventory from "./DockerInventory.ts";
import { dockerEntryLaneId, inDockerScope } from "./DockerLanes.ts";

/** `docker_stats` reads at most this many containers at once, on free stream slots only. */
const ONE_SHOT_MAX = 8;
/** A first sample may cover one of Docker's 1 s readings; later ones cover the full window. */
const FIRST_WINDOW_MS = 500;
const WINDOW_MS = DOCKER_STATS_INTERVAL_MS - 100;
/** A stream that failed or ended is opened again after this, while it is still wanted. */
const REOPEN_AFTER = Duration.seconds(5);
/** A subscription's first message waits this long at most for the streams to be allotted. */
const FIRST_MESSAGE_WAIT = Duration.seconds(2);

/** One of Docker's stats readings: cumulative counters at `atMs`. */
export interface DockerStatsReading {
  readonly atMs: number;
  readonly cpuNs: number;
  readonly systemNs: number;
  readonly cpus: number;
  readonly memoryBytes: number;
  readonly memoryLimitBytes: number;
  readonly receivedBytes: number;
  readonly sentBytes: number;
}

/** What one window of readings says about a container. */
export interface DockerStatsValue {
  readonly cpuPercent: number;
  readonly memoryBytes: number;
  readonly memoryLimitBytes: number;
  readonly receivedPerSecond: number;
  readonly sentPerSecond: number;
}

const record = (value: unknown): Record<string, unknown> =>
  typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
const number = (value: unknown): number =>
  typeof value === "number" && Number.isFinite(value) ? value : 0;

/**
 * Reads one line of `/containers/{id}/stats`. A stopped container keeps streaming zeroed
 * readings with no system time, which are null.
 */
export function dockerStatsReading(json: unknown): DockerStatsReading | null {
  const stats = record(json);
  const cpu = record(stats.cpu_stats);
  const atMs = Date.parse(typeof stats.read === "string" ? stats.read : "");
  // Only an engine for Windows containers counts processors here, and it gives no system time:
  // usage comes in 100 ns units and is measured against the clock.
  const processors = number(stats.num_procs);
  const systemNs = processors > 0 ? atMs * 1e6 * processors : number(cpu.system_cpu_usage);
  if (Number.isNaN(atMs) || systemNs <= 0) return null;
  const usage = record(cpu.cpu_usage);
  const perCpu = Array.isArray(usage.percpu_usage) ? usage.percpu_usage.length : 0;
  const memory = record(stats.memory_stats);
  const memoryStats = record(memory.stats);
  // As `docker stats` shows it: page cache that can be dropped is not counted (cgroup v2, then v1).
  const cache = number(memoryStats.inactive_file ?? memoryStats.total_inactive_file);
  const usageBytes = number(memory.usage);
  let receivedBytes = 0;
  let sentBytes = 0;
  for (const network of Object.values(record(stats.networks))) {
    receivedBytes += number(record(network).rx_bytes);
    sentBytes += number(record(network).tx_bytes);
  }
  return {
    atMs,
    cpuNs: number(usage.total_usage) * (processors > 0 ? 100 : 1),
    systemNs,
    cpus: processors || number(cpu.online_cpus) || perCpu || 1,
    memoryBytes:
      processors > 0
        ? number(memory.privateworkingset)
        : cache < usageBytes
          ? usageBytes - cache
          : usageBytes,
    memoryLimitBytes: number(memory.limit),
    receivedBytes,
    sentBytes,
  };
}

/** CPU and network rates between two readings; memory as of the later one. */
export function dockerStatsValue(
  from: DockerStatsReading,
  to: DockerStatsReading,
): DockerStatsValue | null {
  const systemNs = to.systemNs - from.systemNs;
  const seconds = (to.atMs - from.atMs) / 1000;
  if (systemNs <= 0 || seconds <= 0) return null;
  const rate = (bytes: number) => Math.max(0, Math.round(bytes / seconds));
  return {
    cpuPercent: (Math.max(0, to.cpuNs - from.cpuNs) / systemNs) * to.cpus * 100,
    memoryBytes: to.memoryBytes,
    memoryLimitBytes: to.memoryLimitBytes,
    receivedPerSecond: rate(to.receivedBytes - from.receivedBytes),
    sentPerSecond: rate(to.sentBytes - from.sentBytes),
  };
}

export interface DockerStatsCandidate {
  readonly id: string;
  readonly laneId: DockerLaneId;
  readonly threadId: ThreadId | null;
  readonly createdAtMs: number;
}

/**
 * Which containers get one of `slots` streams: lanes by their thread's latest activity (project
 * lanes after every thread's), each lane's newest containers first.
 */
export function allotDockerStats(
  candidates: ReadonlyArray<DockerStatsCandidate>,
  activity: (threadId: ThreadId) => number,
  slots: number,
): ReadonlyArray<DockerStatsCandidate> {
  if (candidates.length <= slots) return candidates;
  const score = (candidate: DockerStatsCandidate) =>
    candidate.threadId === null ? -1 : activity(candidate.threadId);
  return candidates
    .toSorted(
      (left, right) =>
        score(right) - score(left) ||
        left.laneId.localeCompare(right.laneId) ||
        right.createdAtMs - left.createdAtMs ||
        left.id.localeCompare(right.id),
    )
    .slice(0, Math.max(0, slots));
}

export interface DockerStatsLatest {
  readonly laneId: DockerLaneId;
  readonly value: DockerStatsValue | null;
  /** When the value was taken, on this server's clock. */
  readonly atMs: number;
}

export interface DockerStatsMachine {
  readonly cpus: number;
  readonly memoryBytes: number;
}

const round1 = (value: number) => Math.round(value * 10) / 10;
const KIB = 1024;

/** A subscriber's message: the fresh samples of its lanes' containers, lane by lane. */
export function dockerStatsEvent(input: {
  readonly lanes: ReadonlyMap<DockerLaneId, number>;
  readonly latest: Iterable<readonly [string, DockerStatsLatest]>;
  readonly nowMs: number;
  readonly running: number;
  readonly machine: DockerStatsMachine;
}): DockerStatsEvent {
  const samples: Array<DockerStatsSample> = [];
  for (const [id, { laneId, value, atMs }] of input.latest) {
    const lane = input.lanes.get(laneId);
    if (lane === undefined || value === null || input.nowMs - atMs > DOCKER_STATS_STALE_MS) {
      continue;
    }
    const limit =
      value.memoryLimitBytes > 0 && value.memoryLimitBytes < input.machine.memoryBytes
        ? value.memoryLimitBytes
        : 0;
    samples.push([
      lane,
      id.slice(0, DOCKER_STATS_ID_LENGTH),
      round1(value.cpuPercent),
      Math.round(value.memoryBytes / KIB),
      Math.round(limit / KIB),
      Math.ceil(value.receivedPerSecond / KIB),
      Math.ceil(value.sentPerSecond / KIB),
    ]);
  }
  samples.sort((left, right) => left[0] - right[0] || left[1].localeCompare(right[1]));
  return {
    cpus: input.machine.cpus,
    memoryBytes: input.machine.memoryBytes,
    running: input.running,
    samples,
  };
}

const parseLine = (line: string): DockerStatsReading | null => {
  try {
    return dockerStatsReading(JSON.parse(line));
  } catch {
    return null;
  }
};

const readings = <E>(body: Stream.Stream<Uint8Array, E>) =>
  body.pipe(
    Stream.decodeText,
    Stream.splitLines,
    Stream.map(parseLine),
    Stream.filter((reading): reading is DockerStatsReading => reading !== null),
  );

export class DockerStats extends Context.Service<
  DockerStats,
  {
    /**
     * The latest samples of the running Thread and Project containers in the lanes named, every
     * window while anything in it changed. Their engine streams stay open while some subscriber's
     * lanes include them, up to `DOCKER_STATS_STREAMS_MAX` per machine.
     */
    readonly subscribe: (input: DockerStatsSubscribeInput) => Stream.Stream<DockerStatsEvent>;
    /**
     * `docker_stats`: the latest sample of each container where one is live; the rest are read
     * once on free stream slots (two readings, about a second) until `budgetMs` runs out.
     */
    readonly read: (
      ids: ReadonlyArray<string>,
      budgetMs: number,
    ) => Effect.Effect<{
      readonly values: ReadonlyMap<string, DockerStatsValue>;
      readonly machine: DockerStatsMachine;
    }>;
  }
>()("noli/docker/DockerStats") {}

interface Subscriber {
  readonly scope: DockerResourceScope;
  /** Lane ID to its index in the subscription's `lanes`. */
  readonly lanes: ReadonlyMap<DockerLaneId, number>;
  running: number;
  readonly allotted: Deferred.Deferred<void>;
}

interface Followed {
  laneId: DockerLaneId;
  value: DockerStatsValue | null;
  atMs: number;
}

const make = Effect.gen(function* () {
  const engine = yield* DockerEngine.DockerEngine;
  const inventory = yield* DockerInventory.DockerInventory;
  const projections = yield* Effect.serviceOption(ProjectionStore.ProjectionStoreV2);

  const subscribers = new Set<Subscriber>();
  const followed = new Map<string, Followed>();
  const fibers = yield* FiberMap.make<string>();
  let oneShots = 0;
  let machine: DockerStatsMachine = { cpus: 0, memoryBytes: 0 };

  let cached: { readonly key: string; readonly docker: DockerEngine.DockerConnection } | null =
    null;
  const connectionFor = Effect.fnUntraced(function* (
    status: Extract<DockerInventory.DockerInventoryState["engine"], { status: "connected" }>,
  ) {
    const key = `${status.endpoint.socketPath}\u0000${status.engine.id}`;
    if (cached?.key === key) return cached.docker;
    const docker = yield* engine.connect(status.endpoint);
    cached = { key, docker };
    machine = docker.machine;
    return docker;
  });

  /** One engine stream: keeps the container's latest value on `entry` until it ends. */
  const followOnce = Effect.fn("DockerStats.follow")(function* (
    docker: DockerEngine.DockerConnection,
    id: string,
    entry: Followed,
  ) {
    const body = yield* docker.openStream("container stats", `/containers/${id}/stats?stream=1`);
    let anchor: DockerStatsReading | null = null;
    yield* readings(body).pipe(
      Stream.runForEach((reading) =>
        Clock.currentTimeMillis.pipe(
          Effect.map((now) => {
            if (anchor === null) {
              anchor = reading;
              return;
            }
            const window = reading.atMs - anchor.atMs;
            if (window < (entry.value === null ? FIRST_WINDOW_MS : WINDOW_MS)) return;
            const value = dockerStatsValue(anchor, reading);
            anchor = reading;
            if (value === null) return;
            entry.value = value;
            entry.atMs = now;
          }),
        ),
      ),
    );
  }, Effect.scoped);
  /** Runs until the allotment drops it; a stream that fails or ends opens again after a pause. */
  const follow = (docker: DockerEngine.DockerConnection, id: string, entry: Followed) =>
    Effect.suspend(() => followOnce(docker, id, entry)).pipe(
      Effect.ignore,
      Effect.andThen(Effect.sleep(REOPEN_AFTER)),
      Effect.forever,
    );

  /** Two readings, about a second apart, then the stream closes. */
  const readOnce = Effect.fn("DockerStats.readOnce")(
    function* (docker: DockerEngine.DockerConnection, id: string) {
      const body = yield* docker.openStream("container stats", `/containers/${id}/stats?stream=1`);
      const [first, second] = yield* readings(body).pipe(Stream.take(2), Stream.runCollect);
      return first === undefined || second === undefined ? null : dockerStatsValue(first, second);
    },
    Effect.scoped,
    Effect.orElseSucceed(() => null),
  );

  const threadActivity = Effect.fnUntraced(function* (
    candidates: ReadonlyArray<DockerStatsCandidate>,
  ) {
    const activity = new Map<ThreadId, number>();
    if (Option.isNone(projections)) return activity;
    const threads = new Set(candidates.flatMap(({ threadId }) => (threadId ? [threadId] : [])));
    yield* Effect.forEach(
      threads,
      (threadId) =>
        projections.value.getThreadShell(threadId).pipe(
          Effect.map((shell) => {
            if (shell === null) return;
            const times = [
              shell.latestRunStartedAt,
              shell.latestRunCompletedAt,
              shell.latestUserMessageAt,
            ].flatMap((time) => (time ? [DateTime.toEpochMillis(time)] : []));
            // A thread working now outranks any finished one.
            activity.set(
              threadId,
              shell.activeRunId === null ? Math.max(0, ...times) : Number.MAX_SAFE_INTEGER,
            );
          }),
          Effect.ignore,
        ),
      { concurrency: 8, discard: true },
    );
    return activity;
  });

  const stopFollowing = Effect.fnUntraced(function* (id: string) {
    followed.delete(id);
    yield* FiberMap.remove(fibers, id);
  });

  const allot = Effect.gen(function* () {
    const settle = Effect.forEach(subscribers, (subscriber) =>
      Deferred.succeed(subscriber.allotted, undefined),
    );
    if (subscribers.size === 0 && followed.size === 0) return;
    const view = yield* inventory.view;
    const status = view.state.engine;
    const engineKey =
      status?.status === "connected"
        ? `${status.endpoint.socketPath}\u0000${status.engine.id}`
        : "";
    if (cached !== null && cached.key !== engineKey) {
      for (const id of Array.from(followed.keys())) yield* stopFollowing(id);
    }
    const candidates = new Map<string, DockerStatsCandidate>();
    for (const subscriber of subscribers) subscriber.running = 0;
    if (status?.status === "connected" && view.state.listed) {
      for (const entry of view.entries.values()) {
        if (entry.kind !== "container" || entry.state !== "running") continue;
        if (entry.owner.kind === "user") continue;
        const laneId = dockerEntryLaneId(entry);
        for (const subscriber of subscribers) {
          if (!inDockerScope(entry, subscriber.scope)) continue;
          subscriber.running += 1;
          if (!subscriber.lanes.has(laneId) || candidates.has(entry.id)) continue;
          candidates.set(entry.id, {
            id: entry.id,
            laneId,
            threadId: entry.owner.kind === "thread" ? entry.owner.threadId : null,
            createdAtMs: entry.createdAtMs,
          });
        }
      }
    }
    const slots = DOCKER_STATS_STREAMS_MAX - oneShots;
    const all = [...candidates.values()];
    const activity = all.length > slots ? yield* threadActivity(all) : new Map<ThreadId, number>();
    const chosen = new Map(
      allotDockerStats(all, (threadId) => activity.get(threadId) ?? 0, slots).map(
        (candidate) => [candidate.id, candidate] as const,
      ),
    );
    for (const id of Array.from(followed.keys())) {
      if (!chosen.has(id)) yield* stopFollowing(id);
    }
    if (chosen.size > 0 && status?.status === "connected") {
      const docker = yield* connectionFor(status).pipe(Effect.option);
      if (Option.isSome(docker)) {
        for (const candidate of chosen.values()) {
          const known = followed.get(candidate.id);
          if (known !== undefined) {
            known.laneId = candidate.laneId;
            continue;
          }
          // A one-shot read may have taken a slot since `slots` was counted.
          if (followed.size + oneShots >= DOCKER_STATS_STREAMS_MAX) continue;
          const entry: Followed = { laneId: candidate.laneId, value: null, atMs: 0 };
          followed.set(candidate.id, entry);
          yield* FiberMap.run(fibers, candidate.id, follow(docker.value, candidate.id, entry));
        }
      }
    }
    yield* settle;
  }).pipe(Effect.withSpan("DockerStats.allot"));

  // Allotment runs on inventory changes and on (un)subscribing, coalesced, one at a time.
  const kicks = yield* Queue.sliding<void>(1);
  const kick = Queue.offer(kicks, undefined).pipe(Effect.asVoid);
  yield* Stream.merge(
    inventory.changes.pipe(Stream.map(() => undefined)),
    Stream.fromQueue(kicks),
  ).pipe(
    Stream.groupedWithin(Number.MAX_SAFE_INTEGER, DOCKER_UPDATE_COALESCE_MS),
    Stream.runForEach(() =>
      allot.pipe(
        Effect.catchCause((cause) => Effect.logWarning("Docker stats allotment failed.", cause)),
      ),
    ),
    Effect.forkScoped,
  );

  const subscribe = (input: DockerStatsSubscribeInput) =>
    Stream.unwrap(
      Effect.gen(function* () {
        yield* inventory.acquire;
        const lanes = new Map<DockerLaneId, number>();
        input.lanes.forEach((laneId, index) => {
          if (!lanes.has(laneId)) lanes.set(laneId, index);
        });
        const subscriber: Subscriber = {
          scope: input.scope,
          lanes,
          running: 0,
          allotted: yield* Deferred.make<void>(),
        };
        yield* Effect.acquireRelease(
          Effect.sync(() => subscribers.add(subscriber)).pipe(Effect.andThen(kick)),
          () => Effect.sync(() => subscribers.delete(subscriber)).pipe(Effect.andThen(kick)),
        );
        yield* Deferred.await(subscriber.allotted).pipe(Effect.timeoutOption(FIRST_MESSAGE_WAIT));
        let previous: string | null = null;
        return Stream.tick(DOCKER_STATS_INTERVAL_MS).pipe(
          Stream.mapEffect(() =>
            Clock.currentTimeMillis.pipe(
              Effect.map((nowMs) => {
                const event = dockerStatsEvent({
                  lanes,
                  latest: followed,
                  nowMs,
                  running: subscriber.running,
                  machine,
                });
                // Under 2 KB: comparing the text is cheaper than sending it again.
                const text = JSON.stringify(event);
                if (text === previous) return null;
                previous = text;
                return event;
              }),
            ),
          ),
          Stream.filter((event): event is DockerStatsEvent => event !== null),
        );
      }),
    ).pipe(Stream.withSpan("DockerStats.subscribe"));

  const read = Effect.fn("DockerStats.read")(function* (
    ids: ReadonlyArray<string>,
    budgetMs: number,
  ) {
    const nowMs = yield* Clock.currentTimeMillis;
    const values = new Map<string, DockerStatsValue>();
    const rest: Array<string> = [];
    for (const id of ids) {
      const known = followed.get(id);
      if (known?.value != null && nowMs - known.atMs <= DOCKER_STATS_STALE_MS) {
        values.set(id, known.value);
      } else {
        rest.push(id);
      }
    }
    const view = yield* inventory.view;
    const status = view.state.engine;
    if (status?.status !== "connected") return { values, machine };
    const docker = yield* connectionFor(status).pipe(Effect.option);
    if (Option.isNone(docker) || rest.length === 0 || budgetMs <= 0) {
      return { values, machine };
    }
    const read = yield* Effect.acquireUseRelease(
      // Counted and reserved in one step, so concurrent reads can't both take the last slots.
      // Only free slots: a visible lane's stream is never closed for this.
      Effect.sync(() => {
        const free = Math.min(
          DOCKER_STATS_STREAMS_MAX - followed.size - oneShots,
          ONE_SHOT_MAX - oneShots,
        );
        const reading = rest.slice(0, Math.max(0, free));
        oneShots += reading.length;
        return reading;
      }),
      (reading) =>
        Effect.forEach(
          reading,
          (id) =>
            readOnce(docker.value, id).pipe(
              Effect.timeoutOption(Duration.millis(budgetMs)),
              Effect.map((value) => [id, Option.getOrNull(value)] as const),
            ),
          { concurrency: "unbounded" },
        ),
      (reading) =>
        Effect.suspend(() => {
          oneShots -= reading.length;
          return reading.length > 0 && subscribers.size > 0 ? kick : Effect.void;
        }),
    );
    for (const [id, value] of read) if (value !== null) values.set(id, value);
    return { values, machine };
  });

  return DockerStats.of({ subscribe, read });
});

export const layer = Layer.effect(DockerStats, make);
