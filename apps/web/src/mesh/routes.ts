import {
  BearerConnectionCredential,
  BearerConnectionProfile,
  BearerConnectionRegistration,
  BearerConnectionTarget,
  type ConnectionAttemptError,
  mapRemoteEnvironmentError,
  meshConnectionId,
  meshUpdateRequiredError,
} from "@noli/client-runtime/connection";
import { fetchRemoteEnvironmentDescriptor } from "@noli/client-runtime/environment";
import {
  MeshError,
  type MeshPairedServer,
  type MeshStatus,
  type MeshStatusUpdate,
  meshServerReach,
} from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Equal from "effect/Equal";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import { FetchHttpClient, type HttpClient } from "effect/http";

import * as MeshApi from "./api";
import { updateLaunchMeshServers } from "./launchServers";
import { keepLaunchServers, type LaunchMeshServers, rememberLaunchServer } from "./launch.logic";

export interface OpenedMeshRoute {
  readonly registration: BearerConnectionRegistration;
  /** The paired server's own word on whether it stays online, from its descriptor. */
  readonly alwaysOn: boolean | undefined;
}

/**
 * A paired server that shares no protocol version with this build answers with no session; it
 * is still registered, paused with the same version skew a descriptor mismatch shows, so its
 * remote update stays one click away.
 */
const loadMeshConnectionRegistration = Effect.fn("web.meshRoutes.loadRegistration")(function* (
  server: MeshPairedServer,
  cached: BearerConnectionRegistration | undefined,
) {
  const route = yield* MeshApi.openRoute(server.instanceId);
  const descriptor = yield* fetchRemoteEnvironmentDescriptor({
    httpBaseUrl: route.httpBaseUrl,
  }).pipe(Effect.mapError(mapRemoteEnvironmentError));
  const connectionId = meshConnectionId(server.instanceId);
  const label = descriptor.label || server.name;
  const session = route.session;
  const refusal =
    session._tag === "granted"
      ? undefined
      : meshUpdateRequiredError({
          code: session.code,
          serverLabel: label,
          serverVersion: session.serverVersion || descriptor.serverVersion,
        });
  const registration = new BearerConnectionRegistration({
    target: new BearerConnectionTarget({
      environmentId: descriptor.environmentId,
      label,
      connectionId,
    }),
    profile: new BearerConnectionProfile({
      connectionId,
      environmentId: descriptor.environmentId,
      label,
      httpBaseUrl: route.httpBaseUrl,
      wsBaseUrl: route.wsBaseUrl,
    }),
    // A refused route carries no session; a paused entry never uses its credential.
    credential:
      session._tag === "granted"
        ? new BearerConnectionCredential({ token: session.bearerToken })
        : (cached?.credential ?? new BearerConnectionCredential({ token: "" })),
    ...(refusal === undefined
      ? {}
      : {
          unsupported: {
            reason: refusal.message,
            ...(refusal.versionSkew === undefined ? {} : { versionSkew: refusal.versionSkew }),
          },
        }),
  });
  return { registration, alwaysOn: descriptor.alwaysOn } satisfies OpenedMeshRoute;
});

// A restart on either side changes the route: here the local port, there the session (a paired
// server issues a new one when it restarts, and that revokes the old). Reopening picks both up.
// The status long poll answers at least every 25 s, so a due route is reopened then.
const MESH_ROUTE_REFRESH_MS = 20_000;
/**
 * How long a server is retried after the helper comes online or lists the server online. A
 * paired server reads offline until a discovery pass reaches it, and can join the netmap a moment
 * after the helper is online; the helper dials it as soon as it is in the netmap.
 */
const MESH_ROUTE_BURST_MS = 8_000;
const MESH_ROUTE_BURST_RETRY_MIN_MS = 250;
const MESH_ROUTE_BURST_RETRY_MAX_MS = 4_000;
// How soon to ask again when this machine's own server did not answer.
const MESH_STATUS_RETRY_MIN_MS = 250;
const MESH_STATUS_RETRY_MAX_MS = 3_000;

interface MeshRouteEntry {
  readonly registration: BearerConnectionRegistration;
  readonly refreshAtEpochMs: number;
}

export interface MeshRouteSource {
  readonly waitStatus: (afterSeq: number) => Effect.Effect<MeshStatusUpdate, MeshError>;
  readonly open: (
    server: MeshPairedServer,
    cached: BearerConnectionRegistration | undefined,
  ) => Effect.Effect<OpenedMeshRoute, MeshError | ConnectionAttemptError, HttpClient.HttpClient>;
  /** The paired servers a launch waits for. */
  readonly updateLaunchServers: (
    update: (current: LaunchMeshServers) => LaunchMeshServers,
  ) => Effect.Effect<void>;
}

const helperOnline = (status: MeshStatus | null) =>
  status !== null && status.available && status.state === "online";

const listedOnline = (status: MeshStatus | null, instanceId: string) =>
  status !== null && helperOnline(status) && meshServerReach(status, instanceId) === "online";

// Only pairing again helps a server that refused this device.
const deniedByServer = (cause: Cause.Cause<MeshError | ConnectionAttemptError>) =>
  Option.exists(
    Cause.findErrorOption(cause),
    (error) => error._tag === "MeshError" && error.reason === "denied",
  );

const registrationsOf = (routes: ReadonlyMap<string, MeshRouteEntry>) =>
  [...routes.values()].map((entry) => entry.registration);

interface Opening {
  fiber?: Fiber.Fiber<void>;
  /** Retried until then; a burst a status extends while it runs. Undefined for one attempt. */
  burstUntil: number | undefined;
  /** Ends the current wait between retries, when the server becomes reachable meanwhile. */
  wake: Deferred.Deferred<void> | undefined;
  /** The server became reachable during a dial: retry without waiting if it fails. */
  retryNow: boolean;
  /** The follower's `epoch` when this attempt started. */
  readonly epoch: number;
}

/**
 * Follows this machine's Mesh status by long poll and keeps a route to each paired server while
 * the calling scope lives. Each server opens on its own, so a dial that hangs holds nothing else.
 */
export const makeMeshRouteFollower = Effect.fn("web.meshRoutes.follow")(function* (
  source: MeshRouteSource,
) {
  const scope = yield* Effect.scope;
  const routes = yield* SubscriptionRef.make<ReadonlyMap<string, MeshRouteEntry>>(new Map());
  const opening = new Map<string, Opening>();
  let paired: ReadonlySet<string> = new Set();
  let previous: MeshStatus | null = null;
  // Moves whenever routes may have gone stale: this machine's server stopped answering, or its
  // helper is not online. An attempt's late write from before then is dropped.
  let epoch = 0;

  const isCurrent = (instanceId: string, attempt: Opening) =>
    paired.has(instanceId) && opening.get(instanceId) === attempt;

  // Checked inside each write: a status that ends this attempt's world can land just before it.
  const stillValid = (instanceId: string, attempt: Opening) =>
    paired.has(instanceId) && attempt.epoch === epoch;

  const setRoute = (
    instanceId: string,
    attempt: Opening,
    entry: MeshRouteEntry,
    replacing?: BearerConnectionRegistration,
  ) =>
    SubscriptionRef.update(routes, (current) =>
      stillValid(instanceId, attempt) &&
      (replacing === undefined || current.get(instanceId)?.registration === replacing)
        ? new Map(current).set(instanceId, entry)
        : current,
    );

  /** Opens one server's route, retrying until the attempt's `burstUntil`. */
  const open = Effect.fn("web.meshRoutes.open")(function* (
    server: MeshPairedServer,
    attempt: Opening,
  ) {
    const { instanceId } = server;
    // Ends the burst without a route. A status that arrives during these writes starts a new
    // attempt, not this one.
    const giveUp = Effect.fnUntraced(function* (
      denied: boolean,
      cached: MeshRouteEntry | undefined,
      nowEpochMs: number,
    ) {
      opening.delete(instanceId);
      // A machine that refused this device, or did not answer a whole burst, is not waited
      // for at the next launch; it is remembered again when its route opens.
      if (denied || attempt.burstUntil !== undefined) {
        yield* source.updateLaunchServers((current) =>
          stillValid(instanceId, attempt)
            ? keepLaunchServers(current, (id) => id !== instanceId)
            : current,
        );
      }
      // A failed reopen keeps the route it had until the next one is due.
      if (cached !== undefined) {
        yield* setRoute(
          instanceId,
          attempt,
          {
            registration: cached.registration,
            refreshAtEpochMs: nowEpochMs + MESH_ROUTE_REFRESH_MS,
          },
          cached.registration,
        );
      }
    });
    let retryMs = MESH_ROUTE_BURST_RETRY_MIN_MS;
    while (true) {
      const cached = (yield* SubscriptionRef.get(routes)).get(instanceId);
      const result = yield* Effect.exit(source.open(server, cached?.registration));
      const nowEpochMs = yield* Clock.currentTimeMillis;
      if (!isCurrent(instanceId, attempt)) return;
      if (Exit.isSuccess(result)) {
        opening.delete(instanceId);
        yield* setRoute(instanceId, attempt, {
          registration: result.value.registration,
          refreshAtEpochMs: nowEpochMs + MESH_ROUTE_REFRESH_MS,
        });
        yield* source.updateLaunchServers((current) =>
          stillValid(instanceId, attempt)
            ? rememberLaunchServer(current, instanceId, result.value.alwaysOn)
            : current,
        );
        return;
      }
      const denied = deniedByServer(result.cause);
      const burstUntil = attempt.burstUntil;
      // An immediate retry, after a trigger, still starts no dial past the burst's end.
      if (
        denied ||
        burstUntil === undefined ||
        nowEpochMs + (attempt.retryNow ? 0 : retryMs) > burstUntil
      ) {
        return yield* giveUp(denied, cached, nowEpochMs);
      }
      if (!attempt.retryNow) {
        const wake = yield* Deferred.make<void>();
        attempt.wake = wake;
        yield* Deferred.await(wake).pipe(
          Effect.timeoutOrElse({ duration: retryMs, orElse: () => Effect.void }),
        );
        attempt.wake = undefined;
        // A throttled timer (a hidden tab) can wake past the burst's end.
        const wokeAt = yield* Clock.currentTimeMillis;
        if (!isCurrent(instanceId, attempt)) return;
        if (attempt.burstUntil === undefined || wokeAt > attempt.burstUntil) {
          return yield* giveUp(false, cached, wokeAt);
        }
      }
      // A server that just became reachable starts the backoff again.
      retryMs = attempt.retryNow
        ? MESH_ROUTE_BURST_RETRY_MIN_MS
        : Math.min(retryMs * 2, MESH_ROUTE_BURST_RETRY_MAX_MS);
      attempt.retryNow = false;
    }
  });

  const start = Effect.fnUntraced(function* (
    server: MeshPairedServer,
    burstUntil: number | undefined,
  ) {
    const attempt: Opening = { burstUntil, wake: undefined, retryNow: false, epoch };
    opening.set(server.instanceId, attempt);
    attempt.fiber = yield* open(server, attempt).pipe(
      Effect.ensuring(
        Effect.sync(() => {
          if (opening.get(server.instanceId) === attempt) opening.delete(server.instanceId);
        }),
      ),
      Effect.forkIn(scope),
    );
  });

  const stop = Effect.fnUntraced(function* (keep: (instanceId: string) => boolean) {
    for (const [instanceId, attempt] of opening) {
      if (keep(instanceId)) continue;
      opening.delete(instanceId);
      if (attempt.fiber !== undefined) yield* Fiber.interrupt(attempt.fiber);
    }
  });

  const follow = Effect.fnUntraced(function* (status: MeshStatus) {
    // A helper that is restarting lists no servers; that is not the pairings being forgotten.
    if (!status.available) {
      epoch += 1;
      yield* stop(() => false);
      previous = status;
      return;
    }
    paired = new Set(status.servers.map((server) => server.instanceId));
    if (!helperOnline(status)) epoch += 1;
    yield* stop((instanceId) => paired.has(instanceId) && helperOnline(status));
    yield* SubscriptionRef.update(routes, (current) =>
      [...current.keys()].every((instanceId) => paired.has(instanceId))
        ? current
        : new Map([...current].filter(([instanceId]) => paired.has(instanceId))),
    );
    // A helper that is off, signed out or failed gives a launch nothing to wait for.
    const canConnect = status.enabled && (status.state === "starting" || status.state === "online");
    yield* source.updateLaunchServers((current) =>
      keepLaunchServers(current, (instanceId) => canConnect && paired.has(instanceId)),
    );
    if (!helperOnline(status)) {
      previous = status;
      return;
    }
    const cameOnline = !helperOnline(previous);
    const nowEpochMs = yield* Clock.currentTimeMillis;
    const burstUntil = nowEpochMs + MESH_ROUTE_BURST_MS;
    const current = yield* SubscriptionRef.get(routes);
    for (const server of status.servers) {
      const { instanceId } = server;
      // A paired server reads offline until a discovery pass reaches it, but the helper dials
      // it as soon as it is in the netmap.
      const burst =
        cameOnline || (listedOnline(status, instanceId) && !listedOnline(previous, instanceId));
      const attempt = opening.get(instanceId);
      if (attempt !== undefined) {
        if (burst) {
          attempt.burstUntil = Math.max(attempt.burstUntil ?? 0, burstUntil);
          attempt.retryNow = true;
          if (attempt.wake !== undefined) yield* Deferred.succeed(attempt.wake, undefined);
        }
        continue;
      }
      const cached = current.get(instanceId);
      if (cached !== undefined && nowEpochMs < cached.refreshAtEpochMs) continue;
      if (burst) {
        yield* start(server, burstUntil);
      } else if (meshServerReach(status, instanceId) !== "offline") {
        yield* start(server, undefined);
      }
    }
    previous = status;
  });

  yield* Effect.gen(function* () {
    let afterSeq = -1;
    let retryMs = MESH_STATUS_RETRY_MIN_MS;
    while (true) {
      const update = yield* Effect.exit(source.waitStatus(afterSeq));
      if (Exit.isFailure(update)) {
        // An open in flight would write its old route back after this.
        epoch += 1;
        yield* stop(() => false);
        // This machine's server may have restarted with new forward ports: reopen every route.
        yield* SubscriptionRef.update(
          routes,
          (current) =>
            new Map([...current].map(([id, entry]) => [id, { ...entry, refreshAtEpochMs: 0 }])),
        );
        afterSeq = -1;
        previous = null;
        const delayMs = retryMs;
        retryMs = Math.min(retryMs * 2, MESH_STATUS_RETRY_MAX_MS);
        yield* Effect.sleep(delayMs);
        continue;
      }
      retryMs = MESH_STATUS_RETRY_MIN_MS;
      afterSeq = update.value.seq;
      yield* follow(update.value.status);
    }
  }).pipe(Effect.forkIn(scope));

  return {
    /** The registrations to show now. */
    registrations: SubscriptionRef.get(routes).pipe(Effect.map(registrationsOf)),
    /** The registrations now, then each time they change. */
    changes: SubscriptionRef.changes(routes).pipe(
      Stream.map(registrationsOf),
      Stream.changesWith(Equal.equals),
      Stream.as(undefined),
    ),
  };
});

/**
 * Follows this machine's Mesh status and keeps a route to each paired server, for as long as the
 * calling scope lives. Dialling a paired server can take seconds, so it runs beside the caller and
 * never delays it.
 */
export const followMeshRoutes = makeMeshRouteFollower({
  waitStatus: MeshApi.waitStatus,
  open: loadMeshConnectionRegistration,
  updateLaunchServers: (update) => Effect.sync(() => updateLaunchMeshServers(update)),
}).pipe(Effect.provide(FetchHttpClient.layer));
