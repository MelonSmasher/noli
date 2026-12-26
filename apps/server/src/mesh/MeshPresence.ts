import {
  EnvironmentMachineKind,
  ForwardCompatibleOptional,
  MeshClientKind,
  type MeshPresence as MeshPresenceSnapshot,
  type MeshStatus,
  meshControllerRole,
  meshServerReach,
} from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as PubSub from "effect/PubSub";
import * as Random from "effect/Random";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";

import * as ServerConfig from "../config.ts";

const FILE = "mesh-presence.json";
/**
 * Entries are created only by connections the helper admitted, and unpaired keys go on
 * reconciliation. The bound keeps a host whose helper never answers from growing.
 */
export const MAX_ENTRIES = 256;

const ControllerRecord = Schema.Struct({
  kind: Schema.NullOr(MeshClientKind),
  machine: ForwardCompatibleOptional(EnvironmentMachineKind),
  app: Schema.NullOr(Schema.String),
  lastSeenMs: Schema.NullOr(Schema.Number),
});
type ControllerRecord = typeof ControllerRecord.Type;

const Saved = Schema.fromJsonString(
  Schema.Struct({
    controllers: Schema.Record(Schema.String, ControllerRecord),
    servers: Schema.Record(Schema.String, Schema.Number),
  }),
);
const decodeSaved = Schema.decodeUnknownEffect(Saved);
const encodeSaved = Schema.encodeSync(Saved);

interface Entry {
  record: ControllerRecord;
  /** Open ingress connections. */
  live: number;
  /** The admission revision at its latest connection; a status read taken before it can't prune it. */
  revision: number;
}

/** What a controller's session request named. */
export interface MeshClientInfo {
  readonly kind: MeshClientKind | undefined;
  /** The icon it shows for itself. */
  readonly machine?: EnvironmentMachineKind | undefined;
  /** The app and its version, e.g. `Noli 0.2.0`. */
  readonly app: string;
}

/**
 * Noli's `mesh_presence.rs`: what this server saw of each paired device, since the helper's
 * grants cannot tell a phone from a desktop. Records only describe devices in the owner's lists
 * and never feed authorization or fleet admission; the kind is self-declared.
 */
export class MeshPresence extends Context.Service<
  MeshPresence,
  {
    /** The helper handed in a connection from this controller. Fleet and HTTP sockets count too. */
    readonly connected: (controllerId: string) => Effect.Effect<void>;
    /** One of its connections closed: last seen now. */
    readonly disconnected: (controllerId: string) => Effect.Effect<void>;
    /**
     * What its session request named. A request naming no kind or icon keeps the one named
     * earlier.
     */
    readonly observe: (controllerId: string, info: MeshClientInfo) => Effect.Effect<void>;
    /** A request to this paired server got an answer; `announce` also tells `reached`. */
    readonly serverReached: (instanceId: string, announce?: boolean) => Effect.Effect<void>;
    /** Each paired server an announced request reached, as it is reached. */
    readonly reached: Stream.Stream<string>;
    /** The admission revision, captured before a status read for `reconcile`. */
    readonly revision: Effect.Effect<number>;
    /**
     * Forgets keys a status no longer lists as paired. `since` is the revision captured before
     * the status was read: a key admitted after it is kept, so a stale read never prunes it.
     */
    readonly reconcile: (status: MeshStatus, since: number) => Effect.Effect<void>;
    /**
     * The helper published `status`, `fresh` when a discovery pass just ran for it. Notes since
     * when each paired server has not been online in discovery: one that answered after that is
     * reachable, whatever that pass said. A fresh pass restarts the count for every such server.
     */
    readonly discovered: (status: MeshStatus, fresh: boolean) => Effect.Effect<void>;
    /** Every controller and paired server in `status`, in its order, with what was observed. */
    readonly snapshot: (status: MeshStatus) => Effect.Effect<MeshPresenceSnapshot>;
    /** Ticks after each change a snapshot could show. */
    readonly changes: Stream.Stream<number>;
    /** Waits for the saves queued so far. */
    readonly flush: Effect.Effect<void>;
  }
>()("noli/mesh/MeshPresence") {}

export const make = Effect.fn("MeshPresence.make")(function* (file: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const entries = new Map<string, Entry>();
  const servers = new Map<string, number>();

  // An unreadable record is replaced, not fatal: it only describes devices, it grants nothing.
  const saved = yield* fs.readFileString(file).pipe(
    Effect.flatMap(decodeSaved),
    Effect.catchTags({
      PlatformError: (error) =>
        error.reason._tag === "NotFound"
          ? Effect.undefined
          : Effect.logWarning("Mesh presence record unavailable; starting empty").pipe(
              Effect.as(undefined),
            ),
      SchemaError: () =>
        Effect.logWarning("Ignoring an unreadable Mesh presence record").pipe(Effect.as(undefined)),
    }),
  );
  for (const [id, record] of Object.entries(saved?.controllers ?? {}).slice(0, MAX_ENTRIES)) {
    entries.set(id, { record, live: 0, revision: 0 });
  }
  for (const [id, reachedMs] of Object.entries(saved?.servers ?? {}).slice(0, MAX_ENTRIES)) {
    servers.set(id, reachedMs);
  }

  let revision = 0;
  const version = yield* SubscriptionRef.make(0);
  const changed = SubscriptionRef.update(version, (current) => current + 1);
  const reachedHub = yield* PubSub.unbounded<string>();
  // The helper's first status may hold a discovery pass from before this process started, so
  // servers it lists as not online count from the start: an answer since then still wins.
  const startedMs = yield* Clock.currentTimeMillis;
  const notOnlineSince = new Map<string, number>();
  let discoveredOnce = false;

  // Saves coalesce: one queued save writes every change made before it runs. The lock keeps
  // writes in order and lets shutdown wait for the one in flight.
  const writeLock = yield* Semaphore.make(1);
  const runFork = Effect.runForkWith(yield* Effect.context<never>());
  let queued = false;
  let closed = false;
  let pendingSave: Fiber.Fiber<void> | undefined;

  const writeLocked = Effect.gen(function* () {
    queued = false;
    const content = encodeSaved({
      controllers: Object.fromEntries([...entries].map(([id, entry]) => [id, entry.record])),
      servers: Object.fromEntries(servers),
    });
    const temporary = `${file}.${(yield* Random.nextInt).toString(36)}.tmp`;
    yield* fs.makeDirectory(path.dirname(file), { recursive: true });
    yield* Effect.gen(function* () {
      yield* fs.writeFileString(temporary, content, { flag: "wx", mode: 0o600 });
      yield* fs.chmod(temporary, 0o600);
      yield* fs.rename(temporary, file);
    }).pipe(Effect.tapError(() => fs.remove(temporary, { force: true }).pipe(Effect.ignore)));
  }).pipe(
    Effect.catch((cause) =>
      Effect.logWarning("Could not save the Mesh presence record", { cause }),
    ),
  );

  const save = () => {
    if (closed || queued) return;
    queued = true;
    pendingSave = runFork(
      writeLock.withPermits(1)(Effect.suspend(() => (closed ? Effect.void : writeLocked))),
    );
  };

  const flush: MeshPresence["Service"]["flush"] = Effect.suspend(() => {
    const fiber = pendingSave;
    return fiber === undefined
      ? Effect.void
      : Fiber.await(fiber).pipe(Effect.andThen(pendingSave === fiber ? Effect.void : flush));
  });

  /** The entry for `id`, made room for when new: the idle entry unseen longest goes. */
  const entryFor = (id: string) => {
    const existing = entries.get(id);
    if (existing !== undefined) return existing;
    if (entries.size >= MAX_ENTRIES) {
      let oldest: [string, number] | undefined;
      for (const [candidate, entry] of entries) {
        if (entry.live > 0) continue;
        const seen = entry.record.lastSeenMs ?? Number.NEGATIVE_INFINITY;
        if (oldest === undefined || seen < oldest[1]) oldest = [candidate, seen];
      }
      if (oldest !== undefined) entries.delete(oldest[0]);
    }
    const entry: Entry = {
      record: { kind: null, app: null, lastSeenMs: null },
      live: 0,
      revision,
    };
    entries.set(id, entry);
    return entry;
  };

  const admit = (id: string) => {
    const entry = entryFor(id);
    revision += 1;
    entry.revision = revision;
    return entry;
  };

  const connected: MeshPresence["Service"]["connected"] = (controllerId) =>
    Effect.suspend(() => {
      const entry = admit(controllerId);
      entry.live += 1;
      return entry.live === 1 ? changed : Effect.void;
    });

  const disconnected: MeshPresence["Service"]["disconnected"] = (controllerId) =>
    Effect.flatMap(Clock.currentTimeMillis, (now) =>
      Effect.suspend(() => {
        // Forgotten meanwhile: the key was unpaired, and stays forgotten.
        const entry = entries.get(controllerId);
        if (entry === undefined) return Effect.void;
        entry.live = Math.max(0, entry.live - 1);
        entry.record = { ...entry.record, lastSeenMs: now };
        save();
        return changed;
      }),
    );

  const observe: MeshPresence["Service"]["observe"] = (controllerId, info) =>
    Effect.suspend(() => {
      const entry = admit(controllerId);
      const machine = info.machine ?? entry.record.machine;
      const next = {
        ...entry.record,
        kind: info.kind ?? entry.record.kind,
        ...(machine === undefined ? {} : { machine }),
        app: info.app,
      };
      if (
        next.kind === entry.record.kind &&
        next.machine === entry.record.machine &&
        next.app === entry.record.app
      ) {
        return Effect.void;
      }
      entry.record = next;
      save();
      return changed;
    });

  const serverReached: MeshPresence["Service"]["serverReached"] = (instanceId, announce = true) =>
    Effect.flatMap(Clock.currentTimeMillis, (now) =>
      Effect.suspend(() => {
        if (!servers.has(instanceId) && servers.size >= MAX_ENTRIES) {
          const oldest = [...servers].reduce((a, b) => (b[1] < a[1] ? b : a));
          servers.delete(oldest[0]);
        }
        servers.set(instanceId, now);
        save();
        return announce
          ? PubSub.publish(reachedHub, instanceId).pipe(Effect.andThen(changed))
          : changed;
      }),
    );

  const reconcile: MeshPresence["Service"]["reconcile"] = (status, since) =>
    Effect.suspend(() => {
      // A helper that is not answering lists nothing; that is not every pairing going.
      if (!status.available) return Effect.void;
      const paired = new Set(status.controllers.map((controller) => controller.controllerId));
      const pairedServers = new Set(status.servers.map((server) => server.instanceId));
      let pruned = false;
      for (const [id, entry] of entries) {
        if (entry.revision > since || paired.has(id)) continue;
        entries.delete(id);
        pruned = true;
      }
      for (const id of servers.keys()) {
        if (pairedServers.has(id)) continue;
        servers.delete(id);
        pruned = true;
      }
      if (!pruned) return Effect.void;
      save();
      return changed;
    });

  const discovered: MeshPresence["Service"]["discovered"] = (status, fresh) =>
    Effect.flatMap(Clock.currentTimeMillis, (now) =>
      Effect.suspend(() => {
        if (!status.available || status.state !== "online") return Effect.void;
        const since = fresh || discoveredOnce ? now : startedMs;
        discoveredOnce = true;
        const paired = new Set<string>();
        let restarted = false;
        for (const server of status.servers) {
          paired.add(server.instanceId);
          if (meshServerReach(status, server.instanceId) === "online") {
            notOnlineSince.delete(server.instanceId);
          } else if (fresh || !notOnlineSince.has(server.instanceId)) {
            notOnlineSince.set(server.instanceId, since);
            restarted = true;
          }
        }
        for (const id of notOnlineSince.keys()) {
          if (!paired.has(id)) notOnlineSince.delete(id);
        }
        // A fresh pass may leave the helper's status unchanged, so nothing else re-reads it.
        return fresh && restarted ? changed : Effect.void;
      }),
    );

  const snapshot: MeshPresence["Service"]["snapshot"] = (status) =>
    Effect.sync(() => ({
      controllers: status.controllers.map((controller) => {
        const entry = entries.get(controller.controllerId);
        const kind = entry?.record.kind ?? null;
        const machine = entry?.record.machine;
        return {
          controllerId: controller.controllerId,
          role: meshControllerRole(status, controller.controllerId, kind),
          kind,
          ...(machine === undefined ? {} : { machine }),
          app: entry?.record.app ?? null,
          connected: (entry?.live ?? 0) > 0,
          lastSeenMs: entry?.record.lastSeenMs ?? null,
        };
      }),
      servers: status.servers.map((server) => {
        const reach = meshServerReach(status, server.instanceId);
        const lastReachedMs = servers.get(server.instanceId) ?? null;
        return {
          instanceId: server.instanceId,
          reachable:
            (reach === "offline" || reach === "unknown") &&
            lastReachedMs !== null &&
            lastReachedMs > (notOnlineSince.get(server.instanceId) ?? startedMs)
              ? "online"
              : reach,
          lastReachedMs,
        };
      }),
    }));

  // Shutdown settles the record: a save in flight finishes, controllers still connected are
  // last seen now, and nothing writes after it.
  yield* Effect.addFinalizer(() =>
    Effect.flatMap(Clock.currentTimeMillis, (now) =>
      writeLock.withPermits(1)(
        Effect.suspend(() => {
          if (closed) return Effect.void;
          closed = true;
          let stamped = false;
          for (const entry of entries.values()) {
            if (entry.live === 0) continue;
            entry.record = { ...entry.record, lastSeenMs: now };
            stamped = true;
          }
          return stamped || queued ? writeLocked : Effect.void;
        }),
      ),
    ),
  );

  return MeshPresence.of({
    connected,
    disconnected,
    observe,
    serverReached,
    reached: Stream.fromPubSub(reachedHub),
    revision: Effect.sync(() => revision),
    reconcile,
    discovered,
    snapshot,
    changes: SubscriptionRef.changes(version),
    flush,
  });
});

export const layerAt = (file: string) => Layer.effect(MeshPresence, make(file));

export const layer = Layer.unwrap(
  Effect.gen(function* () {
    const config = yield* ServerConfig.ServerConfig;
    const path = yield* Path.Path;
    return layerAt(path.join(config.stateDir, FILE));
  }),
);

/**
 * This machine's presence for its own settings: reconciled with each status the helper reports,
 * then the snapshot whenever something it shows changed.
 */
export const snapshots = (
  presence: MeshPresence["Service"],
  statuses: Stream.Stream<MeshStatus>,
): Stream.Stream<MeshPresenceSnapshot> =>
  statuses.pipe(
    Stream.mapEffect((status) =>
      presence.revision.pipe(
        Effect.flatMap((since) => presence.reconcile(status, since)),
        Effect.as(status),
      ),
    ),
    Stream.zipLatest(presence.changes),
    // Ingress connections come in bursts: a fleet POST opens and closes one.
    Stream.debounce("250 millis"),
    Stream.mapEffect(([status]) => presence.snapshot(status)),
    // The whole snapshot rather than deltas: at most 256 controllers keep it near 40 KB, and
    // it is sent only when a field changed.
    Stream.changesWith((a, b) => JSON.stringify(a) === JSON.stringify(b)),
  );
