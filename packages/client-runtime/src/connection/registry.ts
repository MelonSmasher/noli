import { routineSpan } from "@noli/shared/routineSpan";
import { msg } from "gt-i18n";
import { translatableDetail } from "../errors/translatable.ts";
import { EnvironmentId } from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Equal from "effect/Equal";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";

import {
  BearerConnectionRegistration,
  type ConnectionCatalogEntry,
  type ConnectionCredential,
  type ConnectionProfile,
  type ConnectionRegistration,
  type ConnectionRoute,
  type PlatformConnectionRegistration,
  connectionRegistrationCatalogEntry,
} from "./catalog.ts";
import * as ConnectionCredentialStore from "./credentialStore.ts";
import * as ConnectionProfileStore from "./profileStore.ts";
import * as Connectivity from "./connectivity.ts";
import type {
  ConnectionAttemptError,
  ConnectionTarget,
  NetworkStatus,
  PersistedConnectionTarget,
  SupervisorConnectionState,
} from "./model.ts";
import { ConnectionBlockedError } from "./model.ts";
import * as Persistence from "../platform/persistence.ts";
import * as EnvironmentSupervisor from "./supervisor.ts";
import * as ConnectionDriver from "./driver.ts";
import * as ConnectionWakeups from "./wakeups.ts";
import {
  PullRequestRoutingPermissions,
  pullRequestRoutingConnectionKey,
} from "./pullRequestRoutingPermissions.ts";
import {
  connectionRouteId,
  connectionRoutes,
  entryWithLabel,
  entryWithRoutes,
  findRouteToSameAddress,
  hasSavedBearerRoute,
  routesAfterRemoving,
  routesWithLabel,
  upsertRoute,
} from "./routes.ts";

function unsupportedState(
  entry: ConnectionCatalogEntry,
): Pick<ConnectionCatalogEntry, "unsupportedReason" | "versionSkew"> {
  return entry.unsupportedReason === undefined
    ? {}
    : {
        unsupportedReason: entry.unsupportedReason,
        ...(entry.versionSkew === undefined ? {} : { versionSkew: entry.versionSkew }),
      };
}

function withoutUnsupported(entry: ConnectionCatalogEntry): ConnectionCatalogEntry {
  const { unsupportedReason: _reason, versionSkew: _skew, ...rest } = entry;
  return rest;
}

/** Switched on, compatible and not suspended. A suspended entry still counts as enabled elsewhere. */
function entryWantsConnection(entry: ConnectionCatalogEntry): boolean {
  return entry.enabled && entry.unsupportedReason === undefined && entry.suspended !== true;
}

function setMembership<A>(set: ReadonlySet<A>, value: A, member: boolean): ReadonlySet<A> {
  if (set.has(value) === member) return set;
  const next = new Set(set);
  if (member) next.add(value);
  else next.delete(value);
  return next;
}

function withSuspension(entry: ConnectionCatalogEntry, suspended: boolean): ConnectionCatalogEntry {
  const { suspended: _suspended, ...rest } = entry;
  return suspended ? { ...rest, suspended: true } : rest;
}

export class EnvironmentNotRegisteredError extends Schema.TaggedError<EnvironmentNotRegisteredError>()(
  "EnvironmentNotRegisteredError",
  {
    environmentId: EnvironmentId,
  },
) {
  override get message(): string {
    return `Environment ${this.environmentId} is not registered.`;
  }
}

export class PlatformEnvironmentRemovalError extends Schema.TaggedError<PlatformEnvironmentRemovalError>()(
  "PlatformEnvironmentRemovalError",
  {
    environmentId: EnvironmentId,
  },
) {
  override get message(): string {
    return `Platform-managed environment ${this.environmentId} cannot be removed.`;
  }
}

export class EnvironmentRegistry extends Context.Service<
  EnvironmentRegistry,
  {
    readonly entries: SubscriptionRef.SubscriptionRef<
      ReadonlyMap<EnvironmentId, ConnectionCatalogEntry>
    >;
    readonly networkStatus: SubscriptionRef.SubscriptionRef<NetworkStatus>;
    readonly start: Effect.Effect<void>;
    readonly register: (
      registration: ConnectionRegistration,
      options?: {
        readonly knownAddressOnly?: boolean;
      },
    ) => Effect.Effect<boolean, Persistence.ConnectionPersistenceError | ConnectionBlockedError>;
    /**
     * Fails when the route would add a new address to a saved user environment. Pairing that does
     * not target an environment checks this, because the server reports its own environment id.
     */
    readonly assertKnownAddress: (
      route: ConnectionRoute,
    ) => Effect.Effect<void, ConnectionBlockedError>;
    readonly reconcilePlatform: (
      registrations: ReadonlyArray<PlatformConnectionRegistration>,
    ) => Effect.Effect<void>;
    readonly remove: (
      environmentId: EnvironmentId,
    ) => Effect.Effect<
      void,
      | Persistence.ConnectionPersistenceError
      | ConnectionAttemptError
      | EnvironmentNotRegisteredError
      | PlatformEnvironmentRemovalError
    >;
    /**
     * Saves a session-only environment, the one a missing keyring kept in memory, without
     * reconnecting it. Fails with the keyring error while there is still none.
     */
    readonly remember: (
      environmentId: EnvironmentId,
    ) => Effect.Effect<
      void,
      Persistence.ConnectionPersistenceError | EnvironmentNotRegisteredError
    >;
    /**
     * Removing an environment's last route removes the environment, the same as
     * `remove`.
     */
    readonly removeRoute: (
      environmentId: EnvironmentId,
      routeId: string,
    ) => Effect.Effect<
      void,
      | Persistence.ConnectionPersistenceError
      | ConnectionAttemptError
      | EnvironmentNotRegisteredError
      | PlatformEnvironmentRemovalError
    >;
    readonly reorderRoutes: (
      environmentId: EnvironmentId,
      routeIds: ReadonlyArray<string>,
    ) => Effect.Effect<
      void,
      | Persistence.ConnectionPersistenceError
      | EnvironmentNotRegisteredError
      | PlatformEnvironmentRemovalError
      | ConnectionBlockedError
    >;
    /** Applies the name a connected server reports for itself, without reconnecting. */
    readonly followServerLabel: (
      environmentId: EnvironmentId,
      label: string,
    ) => Effect.Effect<
      Option.Option<ConnectionCatalogEntry>,
      Persistence.ConnectionPersistenceError
    >;
    readonly retryNow: (environmentId: EnvironmentId) => Effect.Effect<void>;
    readonly setEnabled: (
      environmentId: EnvironmentId,
      enabled: boolean,
    ) => Effect.Effect<
      void,
      | EnvironmentNotRegisteredError
      | Persistence.ConnectionPersistenceError
      | ConnectionBlockedError
    >;
    readonly setPinned: (
      environmentId: EnvironmentId,
      pinned: boolean,
    ) => Effect.Effect<
      void,
      EnvironmentNotRegisteredError | Persistence.ConnectionPersistenceError
    >;
    readonly setCompatibility: (
      environmentId: EnvironmentId,
      error: ConnectionBlockedError | null,
    ) => Effect.Effect<void, Persistence.ConnectionPersistenceError>;
    /**
     * Pauses or resumes a platform environment without touching its cache, drafts, outbox or
     * credentials. The suspension outlives re-registration and is apart from `setEnabled`.
     */
    readonly setPlatformSuspended: (
      environmentId: EnvironmentId,
      suspended: boolean,
    ) => Effect.Effect<void, EnvironmentNotRegisteredError>;
    readonly state: (
      environmentId: EnvironmentId,
    ) => Effect.Effect<SupervisorConnectionState, EnvironmentNotRegisteredError>;
    readonly stateChanges: (
      environmentId: EnvironmentId,
    ) => Stream.Stream<SupervisorConnectionState, EnvironmentNotRegisteredError>;
    readonly run: <A, E, R>(
      environmentId: EnvironmentId,
      effect: Effect.Effect<A, E, R>,
    ) => Effect.Effect<
      A,
      E | EnvironmentNotRegisteredError,
      Exclude<R, EnvironmentSupervisor.EnvironmentSupervisor>
    >;
    readonly runStream: <A, E, R>(
      environmentId: EnvironmentId,
      stream: Stream.Stream<A, E, R>,
    ) => Stream.Stream<
      A,
      E | EnvironmentNotRegisteredError,
      Exclude<R, EnvironmentSupervisor.EnvironmentSupervisor>
    >;
    readonly followStream: <A, E, R>(
      environmentId: EnvironmentId,
      stream: Stream.Stream<A, E, R>,
      options?: {
        readonly onRemoved?: Stream.Stream<
          A,
          E,
          Exclude<R, EnvironmentSupervisor.EnvironmentSupervisor>
        >;
      },
    ) => Stream.Stream<A, E, Exclude<R, EnvironmentSupervisor.EnvironmentSupervisor>>;
  }
>()("@noli/client-runtime/connection/registry/EnvironmentRegistry") {}

interface EnvironmentServiceScope {
  readonly entry: ConnectionCatalogEntry;
  readonly supervisor: EnvironmentSupervisor.EnvironmentSupervisor["Service"];
  readonly scope: Scope.Closeable;
}

/** @public */
export const make = Effect.gen(function* () {
  const registryScope = yield* Scope.Scope;
  const storage = yield* Persistence.ConnectionTargetStore;
  const registrations = yield* Persistence.ConnectionRegistrationStore;
  const cache = yield* Persistence.EnvironmentCacheStore;
  const ownedDataCleanup = yield* Persistence.EnvironmentOwnedDataCleanup;
  const profiles = yield* ConnectionProfileStore.ConnectionProfileStore;
  const credentials = yield* ConnectionCredentialStore.ConnectionCredentialStore;
  const pullRequestRoutingPermissions = yield* PullRequestRoutingPermissions;
  const connectivity = yield* Connectivity.Connectivity;
  const driver = yield* ConnectionDriver.ConnectionDriver;
  const wakeups = yield* ConnectionWakeups.ConnectionWakeups;
  const persistedTargets = yield* storage.list;
  const disabledEnvironmentIds = new Set(yield* storage.listDisabled);
  const initialPinnedEnvironmentIds = new Set(yield* storage.listPinned);
  const initialLastConnectedRoutes = yield* storage.listLastConnectedRoutes;
  const loadRoute = Effect.fn("EnvironmentRegistry.loadRoute")(function* (
    target: ConnectionTarget,
  ) {
    const profile: Option.Option<ConnectionProfile> =
      target._tag === "BearerConnectionTarget"
        ? yield* profiles.get(target.connectionId)
        : Option.none();
    return { target, profile } satisfies ConnectionRoute;
  });
  const persistedRoutesByEnvironment = new Map<EnvironmentId, Array<ConnectionTarget>>();
  for (const target of persistedTargets) {
    const routes = persistedRoutesByEnvironment.get(target.environmentId) ?? [];
    routes.push(target);
    persistedRoutesByEnvironment.set(target.environmentId, routes);
  }
  const initialEntries = new Map(
    yield* Effect.forEach(
      persistedRoutesByEnvironment,
      Effect.fn("EnvironmentRegistry.loadCatalogEntry")(function* ([environmentId, targets]) {
        const loaded = yield* Effect.forEach(targets, loadRoute, { concurrency: "unbounded" });
        const seen = new Set<string>();
        const usable = loaded.filter((route) => {
          const id = connectionRouteId(route.target);
          if (seen.has(id)) return false;
          seen.add(id);
          return Option.isSome(route.profile);
        });
        const routes = usable.length > 0 ? usable : loaded.slice(0, 1);
        const first = routes[0]!;
        return [
          environmentId,
          entryWithRoutes(
            {
              target: first.target,
              profile: first.profile,
              enabled: !disabledEnvironmentIds.has(environmentId),
              ...(initialPinnedEnvironmentIds.has(environmentId) ? { pinned: true } : {}),
            },
            routes,
          ),
        ] as const;
      }),
      { concurrency: "unbounded" },
    ),
  );
  const entries =
    yield* SubscriptionRef.make<ReadonlyMap<EnvironmentId, ConnectionCatalogEntry>>(initialEntries);
  const networkStatus = yield* SubscriptionRef.make(yield* connectivity.status);
  const serviceScopes = yield* SubscriptionRef.make<
    ReadonlyMap<EnvironmentId, EnvironmentServiceScope>
  >(new Map());
  const platformEnvironmentIds = yield* Ref.make<ReadonlySet<EnvironmentId>>(new Set());
  const suspendedEnvironmentIds = yield* Ref.make<ReadonlySet<EnvironmentId>>(new Set());
  // Platform entries whose incompatibility verdict came from their own registration, as a Mesh
  // session refusal does: a later registration without one ends it.
  const platformVerdictIds = yield* Ref.make<ReadonlySet<EnvironmentId>>(new Set());
  // Platform entries whose latest registration is refused, whoever's verdict is shown.
  const platformRefusedIds = yield* Ref.make<ReadonlySet<EnvironmentId>>(new Set());
  const persistedEnvironmentIds = yield* Ref.make<ReadonlySet<EnvironmentId>>(
    new Set(persistedRoutesByEnvironment.keys()),
  );
  const pinnedEnvironmentIds = yield* Ref.make<ReadonlySet<EnvironmentId>>(
    initialPinnedEnvironmentIds,
  );
  const lastConnectedRoutes = yield* Ref.make<ReadonlyMap<EnvironmentId, string>>(
    initialLastConnectedRoutes,
  );
  interface LeaseLock {
    readonly semaphore: Semaphore.Semaphore;
    readonly users: number;
  }

  const leaseLocks = yield* Ref.make<ReadonlyMap<EnvironmentId, LeaseLock>>(new Map());
  const leaseLocksGuard = yield* Semaphore.make(1);
  const started = yield* Ref.make(false);

  const withLeaseLock = <A, E, R>(
    environmentId: EnvironmentId,
    effect: Effect.Effect<A, E, R>,
  ): Effect.Effect<A, E, R> =>
    Effect.acquireUseRelease(
      leaseLocksGuard.withPermits(1)(
        Effect.gen(function* () {
          const current = yield* Ref.get(leaseLocks);
          const existing = current.get(environmentId);
          if (existing !== undefined) {
            yield* Ref.set(
              leaseLocks,
              new Map(current).set(environmentId, {
                semaphore: existing.semaphore,
                users: existing.users + 1,
              }),
            );
            return existing.semaphore;
          }
          const semaphore = yield* Semaphore.make(1);
          yield* Ref.set(leaseLocks, new Map(current).set(environmentId, { semaphore, users: 1 }));
          return semaphore;
        }),
      ),
      (semaphore) => semaphore.withPermits(1)(effect),
      (semaphore) =>
        leaseLocksGuard.withPermits(1)(
          Ref.update(leaseLocks, (current) => {
            const existing = current.get(environmentId);
            if (existing === undefined || existing.semaphore !== semaphore) {
              return current;
            }
            const next = new Map(current);
            if (existing.users === 1) {
              next.delete(environmentId);
            } else {
              next.set(environmentId, {
                semaphore,
                users: existing.users - 1,
              });
            }
            return next;
          }),
        ),
    ).pipe(Effect.withSpan("EnvironmentRegistry.withLeaseLock", { attributes: routineSpan }));

  const getEntry = Effect.fn("EnvironmentRegistry.getEntry", { attributes: routineSpan })(
    function* (environmentId: EnvironmentId) {
      const entry = (yield* SubscriptionRef.get(entries)).get(environmentId);
      if (entry === undefined) {
        return yield* new EnvironmentNotRegisteredError({
          environmentId,
        });
      }
      return entry;
    },
  );

  const closeServiceScope = Effect.fn("EnvironmentRegistry.closeServiceScope")(function* (
    environmentId: EnvironmentId,
  ) {
    const current = yield* SubscriptionRef.get(serviceScopes);
    const lease = current.get(environmentId);
    if (lease === undefined) {
      return;
    }
    const next = new Map(current);
    next.delete(environmentId);
    yield* SubscriptionRef.set(serviceScopes, next);
    yield* Scope.close(lease.scope, Exit.void);
  });

  const rememberConnectedRoute = Effect.fn("EnvironmentRegistry.rememberConnectedRoute")(function* (
    environmentId: EnvironmentId,
    routeId: string,
  ) {
    if ((yield* Ref.get(platformEnvironmentIds)).has(environmentId)) return;
    if ((yield* Ref.get(lastConnectedRoutes)).get(environmentId) === routeId) return;
    yield* Ref.update(lastConnectedRoutes, (current) =>
      new Map(current).set(environmentId, routeId),
    );
    yield* registrations.setLastConnectedRoute(environmentId, routeId).pipe(
      Effect.catch((error) =>
        Effect.logWarning("Could not save the last connected route.", {
          environmentId,
          routeId,
          error,
        }),
      ),
    );
  });

  const forgetLastConnectedRoute = (environmentId: EnvironmentId) =>
    Ref.update(lastConnectedRoutes, (current) => {
      if (!current.has(environmentId)) return current;
      const next = new Map(current);
      next.delete(environmentId);
      return next;
    });

  const createServiceScope = Effect.fn("EnvironmentRegistry.createServiceScope")(
    (entry: ConnectionCatalogEntry) =>
      Effect.uninterruptible(
        Effect.gen(function* () {
          const environmentId = entry.target.environmentId;
          const scope = yield* Scope.fork(registryScope);
          const initialPreferredRouteId = Option.fromUndefinedOr(
            (yield* Ref.get(lastConnectedRoutes)).get(environmentId),
          );
          const supervisor = yield* EnvironmentSupervisor.make(entry, {
            // Seed the intent to avoid publishing a false switched-off state
            // before an enabled, compatible environment starts connecting.
            initiallyDesired: entryWantsConnection(entry),
            initialPreferredRouteId,
            followLabel: (label) => followServerLabel(environmentId, label),
            rememberConnectedRoute: (routeId) => rememberConnectedRoute(environmentId, routeId),
          }).pipe(
            Effect.provideService(Connectivity.Connectivity, connectivity),
            Effect.provideService(ConnectionDriver.ConnectionDriver, driver),
            Effect.provideService(ConnectionWakeups.ConnectionWakeups, wakeups),
            Scope.provide(scope),
            Effect.onError(() => Scope.close(scope, Exit.void)),
          );
          yield* SubscriptionRef.update(serviceScopes, (current) => {
            const next = new Map(current);
            next.set(environmentId, { entry, supervisor, scope });
            return next;
          });
          yield* SubscriptionRef.changes(supervisor.state).pipe(
            Stream.runForEach((state) =>
              state.phase === "blocked" && state.lastFailure?.reason === "unsupported"
                ? setCompatibility(environmentId, state.lastFailure)
                : Effect.void,
            ),
            Effect.forkIn(scope),
          );
          return supervisor;
        }),
      ),
  );

  const acquireSupervisor = Effect.fn("EnvironmentRegistry.acquireSupervisor", {
    attributes: routineSpan,
  })(function* (environmentId: EnvironmentId) {
    return yield* withLeaseLock(
      environmentId,
      Effect.gen(function* () {
        const entry = yield* getEntry(environmentId);
        const existing = (yield* SubscriptionRef.get(serviceScopes)).get(environmentId);
        if (existing !== undefined) {
          if (Equal.equals(existing.entry, entry)) {
            return existing.supervisor;
          }
          yield* closeServiceScope(environmentId);
        }
        return yield* createServiceScope(entry);
      }),
    );
  });

  const run: EnvironmentRegistry["Service"]["run"] = Effect.fn("EnvironmentRegistry.run")(
    function* <A, E, R>(environmentId: EnvironmentId, effect: Effect.Effect<A, E, R>) {
      const supervisor = yield* acquireSupervisor(environmentId);
      return yield* Effect.provideService(
        effect,
        EnvironmentSupervisor.EnvironmentSupervisor,
        supervisor,
      );
    },
  );

  const runStream: EnvironmentRegistry["Service"]["runStream"] = <A, E, R>(
    environmentId: EnvironmentId,
    stream: Stream.Stream<A, E, R>,
  ) =>
    Stream.unwrap(
      acquireSupervisor(environmentId).pipe(
        Effect.map((supervisor) =>
          Stream.provideService(stream, EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
        ),
      ),
    );

  const followStream: EnvironmentRegistry["Service"]["followStream"] = <A, E, R>(
    environmentId: EnvironmentId,
    stream: Stream.Stream<A, E, R>,
    options?: {
      readonly onRemoved?: Stream.Stream<
        A,
        E,
        Exclude<R, EnvironmentSupervisor.EnvironmentSupervisor>
      >;
    },
  ) =>
    Stream.suspend(() => {
      // Stays set until `onRemoved` finishes so a rapid re-add that interrupts a pending reset
      // still runs `onRemoved` before starting the replacement supervisor's stream.
      let hadSupervisor = false;
      let needsReset = false;
      return Stream.concat(
        Stream.fromEffect(SubscriptionRef.get(entries)),
        SubscriptionRef.changes(entries),
      ).pipe(
        Stream.map((current) => Option.fromUndefinedOr(current.get(environmentId))),
        Stream.changesWith(
          (previous, current) => Option.getOrNull(previous) === Option.getOrNull(current),
        ),
        Stream.mapEffect(
          Option.match({
            onNone: () => Effect.succeedNone,
            onSome: () => Effect.option(acquireSupervisor(environmentId)),
          }),
        ),
        Stream.changesWith(
          (previous, current) => Option.getOrNull(previous) === Option.getOrNull(current),
        ),
        Stream.switchMap((current) => {
          if (hadSupervisor) needsReset = true;
          hadSupervisor = Option.isSome(current);
          const reset =
            needsReset && options?.onRemoved !== undefined
              ? Stream.concat(
                  options.onRemoved,
                  Stream.drain(
                    Stream.fromEffect(
                      Effect.sync(() => {
                        needsReset = false;
                      }),
                    ),
                  ),
                )
              : Stream.empty;
          return Option.match(current, {
            onNone: () => reset,
            onSome: (supervisor) =>
              Stream.concat(
                reset,
                Stream.provideService(
                  stream,
                  EnvironmentSupervisor.EnvironmentSupervisor,
                  supervisor,
                ),
              ),
          });
        }),
      );
    });

  const start = Effect.gen(function* () {
    if (yield* Ref.getAndSet(started, true)) {
      return;
    }
    yield* Effect.forEach(
      persistedRoutesByEnvironment.keys(),
      (environmentId) =>
        acquireSupervisor(environmentId).pipe(
          Effect.catchTags({ EnvironmentNotRegisteredError: () => Effect.void }),
        ),
      {
        concurrency: "unbounded",
        discard: true,
      },
    );
  }).pipe(Effect.withSpan("EnvironmentRegistry.start"));

  const installEntryLocked = Effect.fn("EnvironmentRegistry.installEntryLocked")(function* (
    entry: ConnectionCatalogEntry,
    options?: { readonly retainEquivalentRuntime?: boolean },
  ) {
    const target = entry.target;
    const previous = (yield* SubscriptionRef.get(entries)).get(target.environmentId);
    const existingScope = (yield* SubscriptionRef.get(serviceScopes)).get(target.environmentId);
    if (
      options?.retainEquivalentRuntime === true &&
      previous !== undefined &&
      Equal.equals(previous, entry) &&
      existingScope !== undefined &&
      Equal.equals(existingScope.entry, entry)
    ) {
      return;
    }

    yield* closeServiceScope(target.environmentId);
    yield* SubscriptionRef.update(entries, (current) => {
      const next = new Map(current);
      next.set(target.environmentId, entry);
      return next;
    });
    yield* createServiceScope(entry);
  });

  const forgetRoutingTrust = (
    environmentId: EnvironmentId,
    operation: "register-connection" | "set-connection-routes",
  ) =>
    pullRequestRoutingPermissions.forget(environmentId).pipe(
      Effect.mapError(
        (error) =>
          new Persistence.ConnectionPersistenceError({
            operation,
            message: error.message,
          }),
      ),
    );

  const persistedRoutes = (entry: ConnectionCatalogEntry) =>
    connectionRoutes(entry).map((route) => route.target as PersistedConnectionTarget);

  const removeSessionCredentials = (routes: ReadonlyArray<ConnectionRoute>) =>
    Effect.forEach(
      routes,
      ({ target }) =>
        target._tag === "BearerConnectionTarget"
          ? credentials.removeSession(target.connectionId)
          : Effect.void,
      { discard: true },
    );

  /**
   * Writes a session-only environment whole: every route's credential may exist only in memory,
   * and its on/off and pin choices were never saved.
   */
  const saveSessionEntryLocked = Effect.fn("EnvironmentRegistry.saveSessionEntryLocked")(function* (
    entry: ConnectionCatalogEntry,
  ) {
    const environmentId = entry.target.environmentId;
    const routes = persistedRoutes(entry);
    for (const { target, profile } of connectionRoutes(entry)) {
      if (target._tag !== "BearerConnectionTarget" || Option.isNone(profile)) continue;
      const credential = yield* credentials.get(target.connectionId).pipe(
        Effect.mapError(
          (error) =>
            new Persistence.ConnectionPersistenceError({
              operation: "register-connection",
              message: error.message,
            }),
        ),
      );
      if (Option.isNone(credential)) continue;
      yield* registrations.register(
        new BearerConnectionRegistration({
          target,
          profile: profile.value,
          credential: credential.value,
        }),
        routes,
      );
    }
    yield* registrations.setEnabled(environmentId, entry.enabled);
    yield* registrations.setPinned(environmentId, entry.pinned === true);
    yield* Ref.update(persistedEnvironmentIds, (current) => new Set(current).add(environmentId));
    yield* removeSessionCredentials(connectionRoutes(entry));
  });

  /**
   * Pull request routing trust and an unsupported verdict both belong to the saved addresses: a changed set may
   * reach a different server, so both are dropped and the next connection decides.
   */
  const withRoutes = (previous: ConnectionCatalogEntry, routes: ReadonlyArray<ConnectionRoute>) => {
    const next = entryWithRoutes(previous, routes);
    if (pullRequestRoutingConnectionKey(previous) === pullRequestRoutingConnectionKey(next)) {
      return { entry: next, addressesChanged: false };
    }
    return { entry: withoutUnsupported(next), addressesChanged: true };
  };

  const assertKnownAddress = Effect.fn("EnvironmentRegistry.assertKnownAddress")(function* (
    route: ConnectionRoute,
  ) {
    const environmentId = route.target.environmentId;
    if ((yield* Ref.get(platformEnvironmentIds)).has(environmentId)) return;
    const saved = (yield* SubscriptionRef.get(entries)).get(environmentId);
    if (
      saved !== undefined &&
      findRouteToSameAddress(connectionRoutes(saved), route) === undefined
    ) {
      return yield* new ConnectionBlockedError({
        reason: "configuration",
        ...translatableDetail(
          msg`That address claims to be ${{ host: saved.target.label }}, which is already saved. Add it as a route from that environment's settings instead.`,
        ),
      });
    }
  });

  const register = Effect.fn("EnvironmentRegistry.register")(function* (
    registration: ConnectionRegistration,
    options?: {
      readonly knownAddressOnly?: boolean;
    },
  ) {
    const registered = connectionRegistrationCatalogEntry(registration);
    const environmentId = registered.target.environmentId;
    const incoming: ConnectionRoute = { target: registered.target, profile: registered.profile };
    // A registration's label is the name the server reported.
    const reported = registered.target.label;
    const save = withLeaseLock(
      environmentId,
      Effect.gen(function* () {
        if ((yield* Ref.get(platformEnvironmentIds)).has(environmentId)) {
          return false;
        }
        if (options?.knownAddressOnly === true) {
          yield* assertKnownAddress(incoming);
        }
        const previous = (yield* SubscriptionRef.get(entries)).get(environmentId);
        const pinned = (yield* Ref.get(pinnedEnvironmentIds)).has(environmentId);
        let entry: ConnectionCatalogEntry = pinned ? { ...registered, pinned: true } : registered;
        if (previous !== undefined) {
          const existing = connectionRoutes(previous);
          const sameAddress = findRouteToSameAddress(existing, incoming);
          const routes = existing.filter(
            (existing) =>
              existing !== sameAddress ||
              connectionRouteId(existing.target) === connectionRouteId(incoming.target),
          );
          const next = withRoutes(previous, upsertRoute(routes, incoming));
          if (next.addressesChanged) {
            yield* forgetRoutingTrust(environmentId, "register-connection");
          }
          entry = entryWithLabel(next.entry, reported);
        }
        const { sessionOnly: heldInMemory, ...saveable } = entry;
        // A session-only environment's other routes have no saved credential yet.
        if (heldInMemory === true) {
          yield* credentials.putSession(registration.target.connectionId, registration.credential);
        }
        const saved = yield* (
          heldInMemory === true
            ? saveSessionEntryLocked(saveable)
            : registrations
                .register(registration, persistedRoutes(saveable))
                .pipe(
                  Effect.andThen(
                    Ref.update(persistedEnvironmentIds, (current) =>
                      new Set(current).add(environmentId),
                    ),
                  ),
                  Effect.andThen(removeSessionCredentials(connectionRoutes(saveable))),
                )
        ).pipe(
          Effect.as(true),
          Effect.catchIf(
            (error) => error.reason === "keyring-unavailable",
            () => Effect.succeed(false),
          ),
        );
        yield* forgetLastConnectedRoute(environmentId);
        if (saved) {
          yield* installEntryLocked(saveable);
        } else {
          // No keyring can encrypt it, so it stays usable until Noli quits and is never written.
          yield* credentials.putSession(registration.target.connectionId, registration.credential);
          yield* installEntryLocked({ ...saveable, sessionOnly: true });
        }
        return true;
      }),
    );
    return yield* save;
  });

  const replaceRoutesLocked = Effect.fn("EnvironmentRegistry.replaceRoutesLocked")(function* (
    previous: ConnectionCatalogEntry,
    routes: ReadonlyArray<ConnectionRoute>,
  ) {
    const environmentId = previous.target.environmentId;
    const next = withRoutes(previous, routes);
    if (next.addressesChanged) {
      yield* forgetRoutingTrust(environmentId, "set-connection-routes");
    }
    if (previous.sessionOnly === true) {
      const kept = new Set(routes.map((route) => connectionRouteId(route.target)));
      yield* removeSessionCredentials(
        connectionRoutes(previous).filter((route) => !kept.has(connectionRouteId(route.target))),
      );
    } else {
      yield* registrations.setRoutes(environmentId, persistedRoutes(next.entry));
    }
    yield* installEntryLocked(next.entry);
  });

  const userEntry = Effect.fn("EnvironmentRegistry.userEntry")(function* (
    environmentId: EnvironmentId,
  ) {
    if ((yield* Ref.get(platformEnvironmentIds)).has(environmentId)) {
      return yield* new PlatformEnvironmentRemovalError({ environmentId });
    }
    return yield* getEntry(environmentId);
  });

  const installPlatformRegistration = Effect.fn("EnvironmentRegistry.installPlatformRegistration")(
    function* (registration: PlatformConnectionRegistration) {
      const registered = connectionRegistrationCatalogEntry(registration);
      const target = registered.target;
      return yield* withLeaseLock(
        target.environmentId,
        Effect.gen(function* () {
          let applied = true;
          const previous = (yield* SubscriptionRef.get(entries)).get(target.environmentId);
          const previousPlatform =
            previous !== undefined &&
            (yield* Ref.get(platformEnvironmentIds)).has(target.environmentId)
              ? previous
              : undefined;
          // The live server name, once followed, outranks the label a refreshed registration
          // carries, so a credential renewal does not restart the connection over a label.
          const labelled =
            previousPlatform === undefined
              ? registered
              : entryWithLabel(registered, previousPlatform.target.label);
          const pinned = (yield* Ref.get(pinnedEnvironmentIds)).has(target.environmentId);
          // Only a new platform entry is seeded; later, `setPlatformSuspended` alone decides.
          const seededSuspended =
            registration._tag === "BearerConnectionRegistration" &&
            registration.suspended === true &&
            !(yield* Ref.get(platformEnvironmentIds)).has(target.environmentId);
          const suspended =
            seededSuspended || (yield* Ref.get(suspendedEnvironmentIds)).has(target.environmentId);
          // A verdict the connection reached itself outlives a registration for the same address;
          // one the platform's registration gave is replaced by the platform's next word.
          const keepsVerdict =
            previous?.unsupportedReason !== undefined &&
            !(yield* Ref.get(platformVerdictIds)).has(target.environmentId) &&
            pullRequestRoutingConnectionKey(previous) ===
              pullRequestRoutingConnectionKey(registered);
          const baseEntry: ConnectionCatalogEntry = keepsVerdict
            ? { ...withoutUnsupported(labelled), ...unsupportedState(previous) }
            : labelled;
          // A new port or token is not the user switching the environment back on.
          const entry = withSuspension(
            {
              ...baseEntry,
              ...(previousPlatform?.enabled === false ? { enabled: false } : {}),
              ...(pinned ? { pinned: true } : {}),
            },
            suspended,
          );
          const persisted = (yield* Ref.get(persistedEnvironmentIds)).has(target.environmentId);
          if (
            persisted ||
            (previous !== undefined &&
              pullRequestRoutingConnectionKey(previous) !== pullRequestRoutingConnectionKey(entry))
          ) {
            const revoked = yield* pullRequestRoutingPermissions.forget(target.environmentId).pipe(
              Effect.tapError((error) =>
                Effect.logWarning(
                  "Could not clear pull request routing permission for a platform environment.",
                  {
                    environmentId: target.environmentId,
                    error,
                  },
                ),
              ),
              Effect.exit,
            );
            if (Exit.isFailure(revoked)) return false;
          }
          yield* Ref.update(platformEnvironmentIds, (current) => {
            const next = new Set(current);
            next.add(target.environmentId);
            return next;
          });
          if (seededSuspended) {
            yield* Ref.update(suspendedEnvironmentIds, (current) =>
              new Set(current).add(target.environmentId),
            );
          }
          const refused =
            registration._tag === "BearerConnectionRegistration" &&
            registration.unsupported !== undefined;
          yield* Ref.update(platformVerdictIds, (current) =>
            setMembership(current, target.environmentId, refused && !keepsVerdict),
          );
          yield* Ref.update(platformRefusedIds, (current) =>
            setMembership(current, target.environmentId, refused),
          );

          // Secondary desktop-local backends (e.g. a parallel WSL backend) live
          // on their own loopback origin, so they authenticate with a bearer
          // token instead of the primary's same-origin cookie. Stash it where
          // the resolver's bearer broker looks it up.
          let bearerChanged = false;
          if (registration._tag === "BearerConnectionRegistration") {
            const stored = yield* credentials
              .get(registration.target.connectionId)
              .pipe(Effect.orElseSucceed(() => Option.none<ConnectionCredential>()));
            bearerChanged =
              Option.isSome(stored) && !Equal.equals(stored.value, registration.credential);
          }

          if (persisted) {
            const removed = yield* registrations
              .remove(target.environmentId, { preservePin: true })
              .pipe(
                Effect.tap(() =>
                  Ref.update(persistedEnvironmentIds, (current) => {
                    const next = new Set(current);
                    next.delete(target.environmentId);
                    return next;
                  }),
                ),
                Effect.as(true),
                Effect.catch((error) =>
                  Effect.logWarning(
                    "Could not remove a persisted registration shadowed by a platform environment.",
                    {
                      environmentId: target.environmentId,
                      error,
                    },
                  ).pipe(Effect.as(false)),
                ),
              );
            applied &&= removed;
          }

          let bearerReplaced = false;
          if (registration._tag === "BearerConnectionRegistration") {
            const written = yield* credentials
              .put(registration.target.connectionId, registration.credential)
              .pipe(
                Effect.as(true),
                // Platforms register again on every launch, so a bearer no keyring can store
                // only needs to last this session.
                Effect.catchIf(
                  (error) => error.failureCause === "keyring_unavailable",
                  () =>
                    credentials
                      .putSession(registration.target.connectionId, registration.credential)
                      .pipe(Effect.as(true)),
                ),
                Effect.catch((error) =>
                  Effect.logWarning("Could not store the platform bearer credential.", {
                    environmentId: target.environmentId,
                    error,
                  }).pipe(Effect.as(false)),
                ),
              );
            // Only a bearer that was actually stored can be retried with; a
            // failed write leaves the rejected one in place.
            bearerReplaced = written && bearerChanged;
            applied &&= written;
          }

          yield* installEntryLocked(entry, { retainEquivalentRuntime: true });

          if (
            bearerReplaced &&
            registration._tag === "BearerConnectionRegistration" &&
            registration.credential._tag === "BearerConnectionCredential"
          ) {
            const scope = (yield* SubscriptionRef.get(serviceScopes)).get(target.environmentId);
            if (scope !== undefined) {
              const state = yield* SubscriptionRef.get(scope.supervisor.state);
              if (
                state.phase === "connecting" ||
                state.phase === "backoff" ||
                (state.phase === "blocked" &&
                  state.lastFailure?._tag === "ConnectionBlockedError" &&
                  state.lastFailure.reason === "authentication")
              ) {
                yield* scope.supervisor.retryNow;
              } else if (state.phase === "connected") {
                const token = registration.credential.token;
                yield* SubscriptionRef.updateSome(scope.supervisor.prepared, (current) =>
                  Option.isSome(current) &&
                  current.value.target._tag === "BearerConnectionTarget" &&
                  current.value.target.connectionId === registration.target.connectionId &&
                  current.value.httpAuthorization?._tag === "Bearer" &&
                  current.value.httpAuthorization.token !== token
                    ? Option.some(
                        Option.some({
                          ...current.value,
                          httpAuthorization: { _tag: "Bearer", token },
                        }),
                      )
                    : Option.none(),
                );
              }
            }
          }
          return applied;
        }),
      );
    },
  );

  const removePlatformEnvironment = Effect.fn("EnvironmentRegistry.removePlatformEnvironment")(
    function* (environmentId: EnvironmentId) {
      return yield* withLeaseLock(
        environmentId,
        Effect.gen(function* () {
          const entry = (yield* SubscriptionRef.get(entries)).get(environmentId);
          const revoked = yield* pullRequestRoutingPermissions.forget(environmentId).pipe(
            Effect.tapError((error) =>
              Effect.logWarning(
                "Could not clear pull request routing permission after platform removal.",
                {
                  environmentId,
                  error,
                },
              ),
            ),
            Effect.exit,
          );
          if (Exit.isFailure(revoked)) return false;
          yield* Ref.update(platformEnvironmentIds, (current) => {
            const next = new Set(current);
            next.delete(environmentId);
            return next;
          });
          yield* Ref.update(suspendedEnvironmentIds, (current) =>
            setMembership(current, environmentId, false),
          );
          yield* Ref.update(platformVerdictIds, (current) =>
            setMembership(current, environmentId, false),
          );
          yield* Ref.update(platformRefusedIds, (current) =>
            setMembership(current, environmentId, false),
          );
          yield* closeServiceScope(environmentId);
          yield* SubscriptionRef.update(entries, (current) => {
            const next = new Map(current);
            next.delete(environmentId);
            return next;
          });
          if (entry !== undefined && entry.target._tag === "BearerConnectionTarget") {
            yield* credentials.remove(entry.target.connectionId).pipe(
              Effect.catch((error) =>
                Effect.logWarning("Could not clear the platform bearer credential.", {
                  environmentId,
                  error,
                }),
              ),
            );
          }
          yield* Effect.all(
            [
              cache.clear(environmentId).pipe(
                Effect.catch((error) =>
                  Effect.logWarning("Could not clear cached environment data after removal.", {
                    environmentId,
                    error,
                  }),
                ),
              ),
              ownedDataCleanup.clear(environmentId),
            ],
            { concurrency: "unbounded", discard: true },
          );
          return true;
        }),
      );
    },
  );

  /** Succeeds with `false` when a best-effort write failed, so an identical repeat retries it. */
  const applyPlatformRegistrations = Effect.fn("EnvironmentRegistry.reconcilePlatform")(function* (
    platformRegistrations: ReadonlyArray<PlatformConnectionRegistration>,
  ) {
    const desiredIds = new Set(
      platformRegistrations.map((registration) => registration.target.environmentId),
    );
    const currentPlatformIds = yield* Ref.get(platformEnvironmentIds);
    const removed = yield* Effect.forEach(currentPlatformIds, (environmentId) =>
      desiredIds.has(environmentId)
        ? Effect.succeed(true)
        : removePlatformEnvironment(environmentId),
    );
    const installed = yield* Effect.forEach(platformRegistrations, installPlatformRegistration);
    return [...removed, ...installed].every(Boolean);
  });

  const reconcileLock = yield* Semaphore.make(1);
  let appliedPlatformRegistrations: ReadonlyArray<PlatformConnectionRegistration> | undefined;
  // Untraced: platforms repeat unchanged registrations every few seconds, and a
  // span per poll would make idle clients export traces continuously.
  const reconcilePlatform = Effect.fnUntraced(function* (
    platformRegistrations: ReadonlyArray<PlatformConnectionRegistration>,
  ) {
    if (Equal.equals(appliedPlatformRegistrations, platformRegistrations)) return;
    appliedPlatformRegistrations = undefined;
    if (yield* applyPlatformRegistrations(platformRegistrations)) {
      appliedPlatformRegistrations = platformRegistrations;
    }
  }, reconcileLock.withPermits(1));

  /** Callers hold its lease lock. */
  const removeLocked = Effect.fn("EnvironmentRegistry.removeLocked")(function* (
    environmentId: EnvironmentId,
  ) {
    if ((yield* Ref.get(platformEnvironmentIds)).has(environmentId)) {
      return yield* new PlatformEnvironmentRemovalError({
        environmentId,
      });
    }
    const entry = yield* getEntry(environmentId);
    // A session-only environment saved nothing, unless it replaced one that was saved.
    if (
      entry.sessionOnly !== true ||
      (yield* Ref.get(persistedEnvironmentIds)).has(environmentId)
    ) {
      yield* pullRequestRoutingPermissions.forget(environmentId);
      yield* registrations.remove(environmentId);
    }
    if (entry.sessionOnly === true) yield* removeSessionCredentials(connectionRoutes(entry));
    yield* Ref.update(persistedEnvironmentIds, (current) => {
      const next = new Set(current);
      next.delete(environmentId);
      return next;
    });
    yield* Ref.update(pinnedEnvironmentIds, (current) => {
      if (!current.has(environmentId)) return current;
      const next = new Set(current);
      next.delete(environmentId);
      return next;
    });
    yield* forgetLastConnectedRoute(environmentId);
    yield* SubscriptionRef.update(entries, (current) => {
      const next = new Map(current);
      next.delete(environmentId);
      return next;
    });
    yield* closeServiceScope(environmentId);
    yield* Effect.all(
      [
        cache.clear(environmentId).pipe(
          Effect.catch((error) =>
            Effect.logWarning("Could not clear cached environment data after removal.", {
              environmentId,
              error,
            }),
          ),
        ),
        ownedDataCleanup.clear(environmentId),
      ],
      { concurrency: "unbounded", discard: true },
    );
  });

  const remove = Effect.fn("EnvironmentRegistry.remove")(function* (environmentId: EnvironmentId) {
    return yield* withLeaseLock(environmentId, removeLocked(environmentId));
  });

  const remember = Effect.fn("EnvironmentRegistry.remember")(function* (
    environmentId: EnvironmentId,
  ) {
    yield* withLeaseLock(
      environmentId,
      Effect.gen(function* () {
        const { sessionOnly, ...next } = yield* getEntry(environmentId);
        if (sessionOnly !== true) return;
        yield* saveSessionEntryLocked(next);
        // The connection itself is unchanged, so the live service keeps running.
        const lease = (yield* SubscriptionRef.get(serviceScopes)).get(environmentId);
        if (lease !== undefined) {
          yield* lease.supervisor.updateEntry?.(next) ?? Effect.void;
          yield* SubscriptionRef.update(serviceScopes, (current) =>
            new Map(current).set(environmentId, { ...lease, entry: next }),
          );
        }
        yield* SubscriptionRef.update(entries, (current) =>
          new Map(current).set(environmentId, next),
        );
      }).pipe(Effect.uninterruptible),
    );
  });

  const removeRoute = Effect.fn("EnvironmentRegistry.removeRoute")(function* (
    environmentId: EnvironmentId,
    routeId: string,
  ) {
    // One lock for the whole decision: a route registered between "this was
    // the last route" and the removal must not be deleted with it.
    yield* withLeaseLock(
      environmentId,
      Effect.gen(function* () {
        const entry = yield* userEntry(environmentId);
        const routes = connectionRoutes(entry);
        const route = routes.find((candidate) => connectionRouteId(candidate.target) === routeId);
        if (route === undefined) return;
        const remaining = routesAfterRemoving(routes, routeId);
        if (remaining.length === 0) return yield* removeLocked(environmentId);
        const remembered = (yield* Ref.get(lastConnectedRoutes)).get(environmentId);
        if (
          remembered !== undefined &&
          !remaining.some((candidate) => connectionRouteId(candidate.target) === remembered)
        ) {
          yield* forgetLastConnectedRoute(environmentId);
        }
        yield* replaceRoutesLocked(entry, remaining);
      }),
    );
  });

  const reorderRoutes = Effect.fn("EnvironmentRegistry.reorderRoutes")(function* (
    environmentId: EnvironmentId,
    routeIds: ReadonlyArray<string>,
  ) {
    yield* withLeaseLock(
      environmentId,
      Effect.gen(function* () {
        const entry = yield* userEntry(environmentId);
        const routes = connectionRoutes(entry);
        const byId = new Map(routes.map((route) => [connectionRouteId(route.target), route]));
        const reordered = routeIds.flatMap((id) => byId.get(id) ?? []);
        if (reordered.length !== routes.length || new Set(routeIds).size !== routes.length) {
          return yield* new ConnectionBlockedError({
            reason: "configuration",
            ...translatableDetail(msg("The route order must list every saved route once.")),
          });
        }
        if (reordered.every((route, index) => route === routes[index])) return;
        yield* forgetLastConnectedRoute(environmentId);
        yield* registrations.setLastConnectedRoute(environmentId, null);
        yield* replaceRoutesLocked(entry, reordered);
      }),
    );
  });

  const followServerLabel = Effect.fn("EnvironmentRegistry.followServerLabel")(function* (
    environmentId: EnvironmentId,
    reported: string,
  ) {
    return yield* withLeaseLock(
      environmentId,
      Effect.gen(function* () {
        const entry = (yield* SubscriptionRef.get(entries)).get(environmentId);
        if (entry === undefined) return Option.none<ConnectionCatalogEntry>();
        const routes = routesWithLabel(connectionRoutes(entry), reported);
        if (routes === null) return Option.none<ConnectionCatalogEntry>();
        const next = entryWithRoutes(entry, routes);
        if (
          !(yield* Ref.get(platformEnvironmentIds)).has(environmentId) &&
          entry.sessionOnly !== true
        ) {
          yield* registrations.setRoutes(environmentId, persistedRoutes(next));
        }
        // The live service keeps running: only the labels changed.
        const lease = (yield* SubscriptionRef.get(serviceScopes)).get(environmentId);
        if (lease !== undefined) {
          yield* SubscriptionRef.update(serviceScopes, (current) =>
            new Map(current).set(environmentId, { ...lease, entry: next }),
          );
        }
        yield* SubscriptionRef.update(entries, (current) =>
          new Map(current).set(environmentId, next),
        );
        return Option.some(next);
      }).pipe(Effect.uninterruptible),
    );
  });

  const retryNow = (environmentId: EnvironmentId) =>
    acquireSupervisor(environmentId).pipe(
      Effect.flatMap((supervisor) => supervisor.retryNow),
      Effect.catchTags({ EnvironmentNotRegisteredError: () => Effect.void }),
      Effect.withSpan("EnvironmentRegistry.retryNow"),
    );
  const setEnabled = Effect.fn("EnvironmentRegistry.setEnabled")(function* (
    environmentId: EnvironmentId,
    enabled: boolean,
  ) {
    yield* withLeaseLock(
      environmentId,
      Effect.gen(function* () {
        const entry = yield* getEntry(environmentId);
        // While the platform's registration is refused, dialling its route again cannot help;
        // only the platform's next registration can.
        const retryUnsupported =
          enabled &&
          entry.unsupportedReason !== undefined &&
          !(yield* Ref.get(platformRefusedIds)).has(environmentId);
        if (retryUnsupported && !hasSavedBearerRoute(entry)) {
          return yield* new ConnectionBlockedError({
            reason: "unsupported",
            detail: entry.unsupportedReason,
            ...(entry.versionSkew === undefined ? {} : { versionSkew: entry.versionSkew }),
          });
        }
        if (entry.enabled === enabled && !retryUnsupported) {
          return;
        }
        if (
          !(yield* Ref.get(platformEnvironmentIds)).has(environmentId) &&
          entry.sessionOnly !== true
        ) {
          yield* registrations.setEnabled(environmentId, enabled);
        }
        // A cached rejection can outlive a server update.
        const next: ConnectionCatalogEntry = {
          ...(retryUnsupported ? withoutUnsupported(entry) : entry),
          enabled,
        };
        // Update the lease in place so the supervisor keeps its generation and
        // durable streams; `installEntryLocked` would tear it down instead.
        const lease = (yield* SubscriptionRef.get(serviceScopes)).get(environmentId);
        if (lease !== undefined) {
          yield* SubscriptionRef.update(serviceScopes, (current) => {
            const nextScopes = new Map(current);
            nextScopes.set(environmentId, { ...lease, entry: next });
            return nextScopes;
          });
        }
        yield* SubscriptionRef.update(entries, (current) => {
          const nextEntries = new Map(current);
          nextEntries.set(environmentId, next);
          return nextEntries;
        });
        if (lease !== undefined) {
          yield* entryWantsConnection(next)
            ? lease.supervisor.connect
            : lease.supervisor.disconnect;
        } else if (enabled) {
          yield* createServiceScope(next);
        }
      }),
    );
  });

  const setPinned = Effect.fn("EnvironmentRegistry.setPinned")(function* (
    environmentId: EnvironmentId,
    pinned: boolean,
  ) {
    yield* withLeaseLock(
      environmentId,
      Effect.gen(function* () {
        const entry = yield* getEntry(environmentId);
        if ((entry.pinned === true) === pinned) {
          return;
        }
        if (entry.sessionOnly !== true) yield* registrations.setPinned(environmentId, pinned);
        yield* Ref.update(pinnedEnvironmentIds, (current) => {
          const next = new Set(current);
          if (pinned) next.add(environmentId);
          else next.delete(environmentId);
          return next;
        });
        const { pinned: _previousPinned, ...rest } = entry;
        const next: ConnectionCatalogEntry = pinned ? { ...rest, pinned: true } : rest;
        const lease = (yield* SubscriptionRef.get(serviceScopes)).get(environmentId);
        if (lease !== undefined) {
          yield* SubscriptionRef.update(serviceScopes, (current) => {
            const nextScopes = new Map(current);
            nextScopes.set(environmentId, { ...lease, entry: next });
            return nextScopes;
          });
        }
        yield* SubscriptionRef.update(entries, (current) => {
          const nextEntries = new Map(current);
          nextEntries.set(environmentId, next);
          return nextEntries;
        });
      }).pipe(Effect.uninterruptible),
    );
  });

  const state = Effect.fn("EnvironmentRegistry.state")(function* (environmentId: EnvironmentId) {
    const supervisor = yield* acquireSupervisor(environmentId);
    return yield* SubscriptionRef.get(supervisor.state);
  });
  const stateChanges = (environmentId: EnvironmentId) =>
    followStream(
      environmentId,
      Stream.unwrap(
        EnvironmentSupervisor.EnvironmentSupervisor.pipe(
          Effect.map((supervisor) => SubscriptionRef.changes(supervisor.state)),
        ),
      ),
    );

  yield* Effect.addFinalizer(() =>
    SubscriptionRef.get(serviceScopes).pipe(
      Effect.flatMap((current) =>
        Effect.forEach(current.values(), (lease) => Scope.close(lease.scope, Exit.void), {
          concurrency: "unbounded",
          discard: true,
        }),
      ),
    ),
  );
  // Mobile reports the status again on every foreground, mostly unchanged.
  yield* connectivity.changes.pipe(
    Stream.runForEach((status) =>
      SubscriptionRef.updateSome(networkStatus, (current) =>
        current === status ? Option.none() : Option.some(status),
      ),
    ),
    Effect.forkScoped,
  );

  const setCompatibility = Effect.fn("EnvironmentRegistry.setCompatibility")(function* (
    environmentId: EnvironmentId,
    error: ConnectionBlockedError | null,
  ) {
    yield* withLeaseLock(
      environmentId,
      Effect.gen(function* () {
        // From here the verdict is the caller's, even one worded like the registration's.
        yield* Ref.update(platformVerdictIds, (current) =>
          setMembership(current, environmentId, false),
        );
        const entry = (yield* SubscriptionRef.get(entries)).get(environmentId);
        if (entry === undefined || entry.unsupportedReason === error?.message) return;
        const rest = withoutUnsupported(entry);
        // Compatibility pauses connections without changing the user's saved on/off choice.
        const next: ConnectionCatalogEntry =
          error === null
            ? rest
            : {
                ...rest,
                unsupportedReason: error.message,
                ...(error.versionSkew === undefined ? {} : { versionSkew: error.versionSkew }),
              };
        const lease = (yield* SubscriptionRef.get(serviceScopes)).get(environmentId);
        if (lease !== undefined) {
          yield* SubscriptionRef.update(serviceScopes, (current) =>
            new Map(current).set(environmentId, { ...lease, entry: next }),
          );
          if (error !== null) yield* lease.supervisor.disconnect;
          else if (entryWantsConnection(next)) yield* lease.supervisor.connect;
        }
        yield* SubscriptionRef.update(entries, (current) =>
          new Map(current).set(environmentId, next),
        );
      }),
    );
  });

  const setPlatformSuspended = Effect.fn("EnvironmentRegistry.setPlatformSuspended")(function* (
    environmentId: EnvironmentId,
    suspended: boolean,
  ) {
    yield* withLeaseLock(
      environmentId,
      Effect.gen(function* () {
        const entry = (yield* SubscriptionRef.get(entries)).get(environmentId);
        if (entry === undefined || !(yield* Ref.get(platformEnvironmentIds)).has(environmentId)) {
          return yield* new EnvironmentNotRegisteredError({ environmentId });
        }
        yield* Ref.update(suspendedEnvironmentIds, (current) =>
          setMembership(current, environmentId, suspended),
        );
        if ((entry.suspended === true) === suspended) return;
        const next = withSuspension(entry, suspended);
        // In place, like `setEnabled`: the supervisor keeps its generation and durable streams.
        const lease = (yield* SubscriptionRef.get(serviceScopes)).get(environmentId);
        if (lease !== undefined) {
          yield* SubscriptionRef.update(serviceScopes, (current) =>
            new Map(current).set(environmentId, { ...lease, entry: next }),
          );
          yield* entryWantsConnection(next)
            ? lease.supervisor.connect
            : lease.supervisor.disconnect;
        }
        yield* SubscriptionRef.update(entries, (current) =>
          new Map(current).set(environmentId, next),
        );
      }),
    );
  });

  return EnvironmentRegistry.of({
    entries,
    networkStatus,
    start,
    register,
    assertKnownAddress,
    reconcilePlatform,
    remove,
    remember,
    removeRoute,
    reorderRoutes,
    followServerLabel,
    retryNow,
    setEnabled,
    setPinned,
    setCompatibility,
    setPlatformSuspended,
    state,
    stateChanges,
    run,
    runStream,
    followStream,
  });
});

export const layer = Layer.effect(EnvironmentRegistry, make);
