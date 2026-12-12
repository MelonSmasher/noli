import {
  EnvironmentId,
  ProviderInstanceId,
  UsageDay,
  type ServerConfig,
  type ServerConfigStreamEvent,
  type ServerLifecycleLegacyThreadMigrationPayload,
  type ServerLifecycleStreamEvent,
  type ServerLifecycleWelcomePayload,
  type UsageSummary,
  type UsageSummaryInput,
  WS_METHODS,
} from "@t3tools/contracts";
import { describe, expect, it } from "@effect/vitest";
import { vi } from "vite-plus/test";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import { AsyncResult, Atom, AtomRegistry } from "effect/reactivity";
import * as TestClock from "effect/testing/TestClock";

import {
  AVAILABLE_CONNECTION_STATE,
  PrimaryConnectionTarget,
  type PreparedConnection,
  type SupervisorConnectionState,
} from "../connection/model.ts";
import * as EnvironmentRegistry from "../connection/registry.ts";
import * as EnvironmentSupervisor from "../connection/supervisor.ts";
import { RpcPermissionGuard } from "../rpc/client.ts";
import * as Persistence from "../platform/persistence.ts";
import type { WsRpcProtocolClient } from "../rpc/protocol.ts";
import type { RpcSession } from "../rpc/session.ts";
import {
  createServerEnvironmentAtoms,
  diagnosticsHistorySinceTimestamp,
  type FetchedMachineCatalog,
  hydrateUsageSummary,
  makeEnvironmentServerWelcomeState,
  makeEnvironmentServerConfigState,
  mergeIncrementalDiagnosticsBuckets,
  recordFetchedWorkspaceSnapshot,
  withFetchedWorkspaceSnapshots,
  resolveServerConfigValue,
  resolveServerWelcomeState,
} from "./server.ts";
import { bumpMcpGatewayRevision } from "./mcpGatewayRevision.ts";

const CONFIG = {
  availableEditors: [],
  issues: [],
  keybindings: {},
  keybindingsConfigPath: null,
  observability: null,
  providers: [],
  settings: {},
  environment: { capabilities: { environmentThemes: true } },
} as unknown as ServerConfig;

const snapshotEvent = (config: ServerConfig): ServerConfigStreamEvent => ({
  version: 1,
  type: "snapshot",
  config,
});

const TARGET = new PrimaryConnectionTarget({
  environmentId: EnvironmentId.make("environment-1"),
  label: "Test environment",
  httpBaseUrl: "https://environment.example.test",
  wsBaseUrl: "wss://environment.example.test",
});

function session(client: WsRpcProtocolClient): RpcSession {
  return {
    client,
    initialConfig: Effect.succeed(CONFIG),
    subscribeServerConfig: (input = {}) => client.subscribeServerConfig(input),
    ready: Effect.void,
    probe: Effect.void,
    inboundFrames: Effect.succeed(0),
    awaitingReply: Effect.succeed(false),
    closed: Effect.never,
  };
}

const makeConfigPersistenceHarness = Effect.fn("test.makeConfigPersistenceHarness")(function* (
  saveServerConfig: Persistence.EnvironmentCacheStore["Service"]["saveServerConfig"],
  machineCatalogs?: Stream.Stream<ReadonlyArray<FetchedMachineCatalog>>,
) {
  const events = yield* Queue.unbounded<ServerConfigStreamEvent>();
  const client = {
    [WS_METHODS.subscribeServerConfig]: () => Stream.fromQueue(events),
  } as unknown as WsRpcProtocolClient;
  const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
    target: TARGET,
    state: yield* SubscriptionRef.make(AVAILABLE_CONNECTION_STATE),
    session: yield* SubscriptionRef.make(Option.some(session(client))),
    prepared: yield* SubscriptionRef.make(Option.none<PreparedConnection>()),
    connect: Effect.void,
    disconnect: Effect.void,
    retryNow: Effect.void,
  });
  const cache = Persistence.EnvironmentCacheStore.of({
    loadShell: () => Effect.succeedNone,
    saveShell: () => Effect.void,
    loadThread: () => Effect.succeedNone,
    saveThread: () => Effect.void,
    removeThread: () => Effect.void,
    loadServerConfig: () =>
      Effect.succeedSome({ ...CONFIG, keybindingsConfigPath: "/cached/keybindings.json" }),
    saveServerConfig,
    loadVcsRefs: () => Effect.succeedNone,
    saveVcsRefs: () => Effect.void,
    removeVcsRefs: () => Effect.void,
    clearVcsRefs: () => Effect.void,
    clear: () => Effect.void,
  });
  const state = yield* makeEnvironmentServerConfigState(
    { environmentThemes: true, usageLimitSources: true },
    machineCatalogs,
  ).pipe(
    Effect.provideService(EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
    Effect.provideService(Persistence.EnvironmentCacheStore, cache),
  );
  const send = Effect.fn("test.sendConfigEvent")(function* (event: ServerConfigStreamEvent) {
    yield* Queue.offer(events, event);
    return yield* SubscriptionRef.changes(state).pipe(
      Stream.filter(Option.isSome),
      Stream.map((value) => value.value),
      Stream.filter((projection) => projection.latestEvent === event),
      Stream.runHead,
      Effect.map(Option.getOrThrow),
    );
  });
  return { send, state };
});

describe("server state projection", () => {
  it.effect("caches the lists a cwd snapshot loaded for a catalog digest", () =>
    Effect.gen(function* () {
      const saved = yield* Ref.make<ReadonlyArray<ServerConfig>>([]);
      const catalogs = yield* Queue.unbounded<ReadonlyArray<FetchedMachineCatalog>>();
      const instanceId = ProviderInstanceId.make("claudeAgent");
      const otherInstanceId = ProviderInstanceId.make("codex");
      const thirdInstanceId = ProviderInstanceId.make("antigravity");
      const slashCommands = [{ name: "compact" }];
      // What the server sends: a digest in place of the two lists.
      const snapshot = (catalogDigest = "d1") =>
        snapshotEvent({
          ...CONFIG,
          providers: [
            { instanceId, slashCommands: [], skills: [], catalogDigest },
            { instanceId: otherInstanceId, slashCommands: [], skills: [], catalogDigest: "c1" },
            { instanceId: thirdInstanceId, slashCommands: [], skills: [], catalogDigest: "t1" },
          ],
        } as unknown as ServerConfig);
      yield* Effect.scoped(
        Effect.gen(function* () {
          const h = yield* makeConfigPersistenceHarness(
            (_id, config) => Ref.update(saved, (values) => [...values, config]),
            Stream.fromQueue(catalogs),
          );
          yield* h.send(snapshot());
          yield* Queue.offer(catalogs, [{ instanceId, digest: "d1", slashCommands, skills: [] }]);
          const loaded = yield* SubscriptionRef.changes(h.state).pipe(
            Stream.map((value) => Option.getOrThrow(value).config.providers[0]),
            Stream.filter((provider) => provider?.loadedCatalogDigest === "d1"),
            Stream.runHead,
          );
          expect(Option.getOrThrow(loaded)?.slashCommands).toEqual(slashCommands);

          yield* TestClock.adjust("10 seconds");
          expect((yield* Ref.get(saved)).at(-1)?.providers[0]).toMatchObject({
            slashCommands,
            loadedCatalogDigest: "d1",
          });

          // A reconnect sends the digest again, and the loaded lists stay.
          const reconnected = yield* h.send(snapshot());
          expect(reconnected.config.providers[0]).toMatchObject({
            slashCommands,
            loadedCatalogDigest: "d1",
          });

          // A reply for an older catalog that lands late does not replace the current lists.
          const late = { instanceId, digest: "d0", slashCommands: [{ name: "old" }], skills: [] };
          yield* Queue.offer(catalogs, [late]);
          yield* Queue.offer(catalogs, [
            late,
            { instanceId: otherInstanceId, digest: "c1", slashCommands: [], skills: [] },
          ]);
          const settled = yield* SubscriptionRef.changes(h.state).pipe(
            Stream.map((value) => Option.getOrThrow(value).config.providers),
            Stream.filter((providers) => providers[1]?.loadedCatalogDigest === "c1"),
            Stream.runHead,
          );
          expect(Option.getOrThrow(settled)[0]).toMatchObject({
            slashCommands,
            loadedCatalogDigest: "d1",
          });

          // A reply for a newer catalog can land before the config names its digest. It is
          // kept, and applies when the config does.
          const newer = { instanceId, digest: "d2", slashCommands: [{ name: "new" }], skills: [] };
          yield* Queue.offer(catalogs, [
            newer,
            { instanceId: thirdInstanceId, digest: "t1", slashCommands: [], skills: [] },
          ]);
          const kept = yield* SubscriptionRef.changes(h.state).pipe(
            Stream.map((value) => Option.getOrThrow(value).config.providers),
            Stream.filter((providers) => providers[2]?.loadedCatalogDigest === "t1"),
            Stream.runHead,
          );
          expect(Option.getOrThrow(kept)[0]).toMatchObject({ loadedCatalogDigest: "d1" });
          const advanced = yield* h.send(snapshot("d2"));
          expect(advanced.config.providers[0]).toMatchObject({
            slashCommands: newer.slashCommands,
            loadedCatalogDigest: "d2",
          });
        }),
      );
    }),
  );

  it.effect("clears a welcome until the reconnected session sends its own", () =>
    Effect.gen(function* () {
      const firstEvents = yield* Queue.unbounded<{
        readonly type: "welcome" | "ready";
        readonly payload: unknown;
      }>();
      const secondEvents = yield* Queue.unbounded<{
        readonly type: "welcome" | "ready";
        readonly payload: unknown;
      }>();
      const firstClient = {
        [WS_METHODS.subscribeServerLifecycle]: () => Stream.fromQueue(firstEvents),
      } as unknown as WsRpcProtocolClient;
      const secondClient = {
        [WS_METHODS.subscribeServerLifecycle]: () => Stream.fromQueue(secondEvents),
      } as unknown as WsRpcProtocolClient;
      const firstSession = session(firstClient);
      const secondSession = session(secondClient);
      const supervisorSession = yield* SubscriptionRef.make(Option.some(firstSession));
      const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
        target: TARGET,
        state: yield* SubscriptionRef.make(AVAILABLE_CONNECTION_STATE),
        session: supervisorSession,
        prepared: yield* SubscriptionRef.make(Option.none<PreparedConnection>()),
        connect: Effect.void,
        disconnect: Effect.void,
        retryNow: Effect.void,
      } satisfies EnvironmentSupervisor.EnvironmentSupervisor["Service"]);
      const firstWelcome = {
        environment: {} as ServerLifecycleWelcomePayload["environment"],
        cwd: "/first",
        projectName: "first",
      } as ServerLifecycleWelcomePayload;
      const secondWelcome = {
        environment: {} as ServerLifecycleWelcomePayload["environment"],
        cwd: "/second",
        projectName: "second",
      } as ServerLifecycleWelcomePayload;

      yield* Effect.scoped(
        Effect.gen(function* () {
          const state = yield* makeEnvironmentServerWelcomeState().pipe(
            Effect.provideService(EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
          );
          const nextResolved = (
            predicate: (value: ServerLifecycleWelcomePayload | null) => boolean,
          ) =>
            SubscriptionRef.changes(state).pipe(
              Stream.map(resolveServerWelcomeState),
              Stream.filter(predicate),
              Stream.runHead,
              Effect.map(Option.getOrThrow),
            );

          const first = yield* nextResolved((value) => value === firstWelcome).pipe(
            Effect.forkChild,
          );
          yield* Queue.offer(firstEvents, { type: "welcome", payload: firstWelcome });
          expect(yield* Fiber.join(first)).toBe(firstWelcome);

          const cleared = yield* nextResolved((value) => value === null).pipe(Effect.forkChild);
          yield* SubscriptionRef.set(supervisorSession, Option.some(secondSession));
          expect(yield* Fiber.join(cleared)).toBeNull();
          expect(resolveServerWelcomeState(yield* SubscriptionRef.get(state))).toBeNull();

          const second = yield* nextResolved((value) => value === secondWelcome).pipe(
            Effect.forkChild,
          );
          yield* Queue.offer(secondEvents, { type: "welcome", payload: secondWelcome });
          expect(yield* Fiber.join(second)).toBe(secondWelcome);
        }),
      );
    }),
  );

  it("prefers an active session config over cache until a live event arrives", () => {
    const config = (source: string, serverVersion: string) =>
      ({
        ...CONFIG,
        environment: { serverVersion },
        settings: { source },
      }) as unknown as ServerConfig;
    const cached = config("cache", "0.0.29");
    const staleLive = config("stale-live", "0.0.29");
    const initial = config("session", "0.0.30");
    const live = config("live", "0.0.30");

    expect(
      resolveServerConfigValue(
        {
          config: cached,
          latestEvent: snapshotEvent(cached),
          source: "cache",
        },
        initial,
      ),
    ).toBe(initial);
    expect(
      resolveServerConfigValue(
        {
          config: staleLive,
          latestEvent: snapshotEvent(staleLive),
          source: "live",
        },
        initial,
      ),
    ).toBe(initial);
    expect(
      resolveServerConfigValue(
        {
          config: live,
          latestEvent: snapshotEvent(live),
          source: "live",
        },
        initial,
      ),
    ).toBe(live);
  });

  it("merges fetched workspace snapshots only from servers that omit them", () => {
    const claude = ProviderInstanceId.make("claudeAgent");
    const codex = ProviderInstanceId.make("codex");
    const snapshot = (cwd: string, command: string) => ({
      cwd,
      checkedAt: "2026-10-25T00:00:00.000Z",
      slashCommands: [{ name: command }],
      skills: [],
    });
    const provider = (
      instanceId: ProviderInstanceId,
      workspaceSnapshots?: ReadonlyArray<ReturnType<typeof snapshot>>,
      slashCommands: ReadonlyArray<{ readonly name: string }> = [],
    ) =>
      ({
        instanceId,
        enabled: true,
        slashCommands,
        skills: [],
        ...(workspaceSnapshots ? { workspaceSnapshots } : {}),
      }) as unknown as ServerConfig["providers"][number];
    const configWith = (onDemand: boolean, providers: ServerConfig["providers"]) =>
      ({
        ...CONFIG,
        environment: { capabilities: { providerWorkspaceSnapshotsOnDemand: onDemand } },
        providers,
      }) as unknown as ServerConfig;
    const claudeA = snapshot("/a", "claude");
    const record = (
      current: Parameters<typeof recordFetchedWorkspaceSnapshot>[0],
      instanceId: ProviderInstanceId,
      fresh: boolean,
      reply: ServerConfig["providers"],
    ) =>
      recordFetchedWorkspaceSnapshot(
        current,
        { instanceId, cwd: "/a", fresh },
        reply,
        provider(instanceId),
      );

    let fetched = record([], claude, false, [provider(claude, [claudeA])]);
    fetched = record(fetched, codex, false, [provider(codex, [snapshot("/a", "codex")])]);
    const merged = withFetchedWorkspaceSnapshots(
      configWith(true, [provider(claude), provider(codex)]),
      fetched,
    );
    expect(merged.providers[0]?.workspaceSnapshots).toEqual([claudeA]);
    // An unchanged answer keeps the cache, so config readers do not re-render.
    expect(
      record(fetched, claude, false, [
        provider(claude, [JSON.parse(JSON.stringify(claudeA)) as typeof claudeA]),
      ]),
    ).toBe(fetched);

    // Health checks and usage updates leave the snapshot in place.
    expect(
      withFetchedWorkspaceSnapshots(
        configWith(true, [
          { ...provider(claude), checkedAt: "2026-10-25T00:09:00.000Z", usageLimits: {} },
        ] as unknown as ServerConfig["providers"]),
        fetched,
      ).providers[0]?.workspaceSnapshots,
    ).toEqual([claudeA]);

    // New provider-wide commands, such as a live session's, retire the old snapshot.
    expect(
      withFetchedWorkspaceSnapshots(
        configWith(true, [provider(claude, undefined, [{ name: "live" }])]),
        fetched,
      ).providers[0]?.workspaceSnapshots,
    ).toBeUndefined();

    // A server rescan that changed the skills retires the snapshot fetched before it.
    expect(
      withFetchedWorkspaceSnapshots(
        configWith(true, [
          { ...provider(claude), workspaceRescannedAt: "2026-10-25T00:09:00.000Z" },
        ] as unknown as ServerConfig["providers"]),
        fetched,
      ).providers[0]?.workspaceSnapshots,
    ).toBeUndefined();

    // A catalog digest stands for the lists: loading them keeps the snapshot, a new digest retires it.
    const digested = (catalogDigest: string, slashCommands: ReadonlyArray<{ name: string }> = []) =>
      ({ ...provider(claude, undefined, slashCommands), catalogDigest }) as ReturnType<
        typeof provider
      >;
    const fetchedByDigest = recordFetchedWorkspaceSnapshot(
      [],
      { instanceId: claude, cwd: "/a", fresh: false },
      [provider(claude, [claudeA])],
      digested("d1"),
    );
    const snapshotsFor = (current: ReturnType<typeof provider>) =>
      withFetchedWorkspaceSnapshots(configWith(true, [current]), fetchedByDigest).providers[0]
        ?.workspaceSnapshots;
    expect(snapshotsFor(digested("d1", [{ name: "loaded" }]))).toEqual([claudeA]);
    expect(snapshotsFor(digested("d2"))).toBeUndefined();

    // Older servers send every snapshot and every drop; their config stands.
    const legacy = configWith(false, [provider(claude)]);
    expect(withFetchedWorkspaceSnapshots(legacy, fetched)).toBe(legacy);

    // A fresh scan drops the cwd's other provider snapshots, as the server does.
    expect(record(fetched, claude, true, [])).toEqual([]);
  });

  it.effect.each([true, false])(
    "starts from cached configuration and writes only a changed live projection (changed: %s)",
    (changed) =>
      Effect.gen(function* () {
        const events = yield* Queue.unbounded<ServerConfigStreamEvent>();
        const client = {
          [WS_METHODS.subscribeServerConfig]: () => Stream.fromQueue(events),
        } as unknown as WsRpcProtocolClient;
        const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
          target: TARGET,
          state: yield* SubscriptionRef.make(AVAILABLE_CONNECTION_STATE),
          session: yield* SubscriptionRef.make(Option.some(session(client))),
          prepared: yield* SubscriptionRef.make(Option.none<PreparedConnection>()),
          connect: Effect.void,
          disconnect: Effect.void,
          retryNow: Effect.void,
        } satisfies EnvironmentSupervisor.EnvironmentSupervisor["Service"]);
        const savedConfigs = yield* Queue.unbounded<ServerConfig>();
        const cache = Persistence.EnvironmentCacheStore.of({
          loadShell: () => Effect.succeedNone,
          saveShell: () => Effect.void,
          loadThread: () => Effect.succeedNone,
          saveThread: () => Effect.void,
          removeThread: () => Effect.void,
          loadServerConfig: () => Effect.succeedSome(CONFIG),
          saveServerConfig: (_environmentId, config) => Queue.offer(savedConfigs, config),
          loadVcsRefs: () => Effect.succeedNone,
          saveVcsRefs: () => Effect.void,
          removeVcsRefs: () => Effect.void,
          clearVcsRefs: () => Effect.void,
          clear: () => Effect.void,
        });

        yield* Effect.scoped(
          Effect.gen(function* () {
            const state = yield* makeEnvironmentServerConfigState({}).pipe(
              Effect.provideService(EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
              Effect.provideService(Persistence.EnvironmentCacheStore, cache),
            );
            expect(Option.getOrThrow(yield* SubscriptionRef.get(state)).config).toBe(CONFIG);

            const live = changed
              ? { ...CONFIG, keybindingsConfigPath: "/live/keybindings.json" }
              : CONFIG;
            yield* Queue.offer(events, snapshotEvent(live));
            const projected = yield* SubscriptionRef.changes(state).pipe(
              Stream.filter((value) =>
                Option.match(value, {
                  onNone: () => false,
                  onSome: (projection) => projection.source === "live",
                }),
              ),
              Stream.runHead,
            );
            expect(Option.getOrThrow(Option.getOrThrow(projected)).config).toEqual(live);
          }),
        );

        const saved = yield* Queue.poll(savedConfigs);
        if (changed) {
          expect(Option.getOrThrow(saved).keybindingsConfigPath).toBe("/live/keybindings.json");
        } else {
          expect(Option.isNone(saved)).toBe(true);
        }
      }),
  );
});

describe("shared server lifecycle stream", () => {
  it.effect(
    "opens one subscribeServerLifecycle stream per environment for welcome and legacyThreadMigration",
    () =>
      Effect.gen(function* () {
        let subscribeCalls = 0;
        const firstEvents = yield* Queue.unbounded<ServerLifecycleStreamEvent>();
        const secondEvents = yield* Queue.unbounded<ServerLifecycleStreamEvent>();
        const firstSubscribed = yield* Deferred.make<void>();
        const secondSubscribed = yield* Deferred.make<void>();
        const firstClient = {
          [WS_METHODS.subscribeServerLifecycle]: () => {
            subscribeCalls += 1;
            return Stream.fromEffect(Deferred.succeed(firstSubscribed, undefined)).pipe(
              Stream.drain,
              Stream.concat(Stream.fromQueue(firstEvents)),
            );
          },
        } as unknown as WsRpcProtocolClient;
        const secondClient = {
          [WS_METHODS.subscribeServerLifecycle]: () => {
            subscribeCalls += 1;
            return Stream.fromEffect(Deferred.succeed(secondSubscribed, undefined)).pipe(
              Stream.drain,
              Stream.concat(Stream.fromQueue(secondEvents)),
            );
          },
        } as unknown as WsRpcProtocolClient;
        const firstSession = session(firstClient);
        const secondSession = session(secondClient);
        const supervisorSession = yield* SubscriptionRef.make(Option.some(firstSession));
        const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
          target: TARGET,
          state: yield* SubscriptionRef.make<SupervisorConnectionState>({
            ...AVAILABLE_CONNECTION_STATE,
            phase: "connected",
          }),
          session: supervisorSession,
          prepared: yield* SubscriptionRef.make(Option.none<PreparedConnection>()),
          connect: Effect.void,
          disconnect: Effect.void,
          retryNow: Effect.void,
        });
        const environments = EnvironmentRegistry.EnvironmentRegistry.of({
          run: (_id, effect) =>
            Effect.provideService(effect, EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
          followStream: (_id, stream) =>
            Stream.provideService(stream, EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
        } as EnvironmentRegistry.EnvironmentRegistry["Service"]);
        const runtime = Atom.runtime(
          Layer.merge(
            Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, environments),
            Layer.succeed(Persistence.EnvironmentCacheStore, {
              loadServerConfig: () => Effect.succeedNone,
            } as unknown as Persistence.EnvironmentCacheStore["Service"]),
          ),
        );
        const atoms = createServerEnvironmentAtoms(runtime, {
          initialConfigValueAtom: () => Atom.make(CONFIG),
        });

        const firstWelcome = {
          environment: {} as ServerLifecycleWelcomePayload["environment"],
          cwd: "/first",
          projectName: "first",
        } as ServerLifecycleWelcomePayload;
        const secondWelcome = {
          environment: {} as ServerLifecycleWelcomePayload["environment"],
          cwd: "/second",
          projectName: "second",
        } as ServerLifecycleWelcomePayload;
        const migration: ServerLifecycleLegacyThreadMigrationPayload = {
          status: "running",
          totalThreadCount: 4,
        };

        yield* Effect.scoped(
          Effect.gen(function* () {
            const registry = yield* Effect.acquireRelease(Effect.sync(AtomRegistry.make), (value) =>
              Effect.sync(() => value.dispose()),
            );
            const target = { environmentId: TARGET.environmentId, input: {} };
            const welcomeAtom = atoms.welcome(target);
            const migrationAtom = atoms.legacyThreadMigration(target);

            yield* AtomRegistry.mount(registry, welcomeAtom);
            yield* AtomRegistry.mount(registry, migrationAtom);
            yield* Deferred.await(firstSubscribed);
            expect(subscribeCalls).toBe(1);

            let welcomeNotifications = 0;
            const unwatchWelcome = registry.subscribe(welcomeAtom, () => {
              welcomeNotifications += 1;
            });
            yield* Effect.addFinalizer(() => Effect.sync(unwatchWelcome));

            const awaitMatch = <A, E>(
              atom: Atom.Atom<AsyncResult.AsyncResult<A, E>>,
              predicate: (result: AsyncResult.AsyncResult<A, E>) => boolean,
            ) =>
              AtomRegistry.toStream(registry, atom).pipe(
                Stream.filter(predicate),
                Stream.runHead,
                Effect.map(Option.getOrThrow),
              );

            const welcomeReceived = yield* awaitMatch(
              welcomeAtom,
              (result) => AsyncResult.isSuccess(result) && result.value === firstWelcome,
            ).pipe(Effect.forkChild);
            const migrationReceived = yield* awaitMatch(
              migrationAtom,
              (result) => AsyncResult.isSuccess(result) && result.value === migration,
            ).pipe(Effect.forkChild);

            yield* Queue.offer(firstEvents, {
              version: 1,
              sequence: 1,
              type: "welcome",
              payload: firstWelcome,
            });
            expect(AsyncResult.getOrElse(yield* Fiber.join(welcomeReceived), () => null)).toBe(
              firstWelcome,
            );
            const welcomeNotificationsAfterWelcome = welcomeNotifications;

            yield* Queue.offer(firstEvents, {
              version: 1,
              sequence: 2,
              type: "ready",
              payload: {
                at: "2026-08-01T00:00:00.000Z",
                environment: {} as ServerLifecycleWelcomePayload["environment"],
              },
            });
            yield* Queue.offer(firstEvents, {
              version: 1,
              sequence: 3,
              type: "legacyThreadMigration",
              payload: migration,
            });

            expect(AsyncResult.getOrElse(yield* Fiber.join(migrationReceived), () => null)).toBe(
              migration,
            );
            expect(welcomeNotifications).toBe(welcomeNotificationsAfterWelcome);
            expect(subscribeCalls).toBe(1);

            const cleared = yield* awaitMatch(welcomeAtom, AsyncResult.isInitial).pipe(
              Effect.forkChild,
            );
            yield* SubscriptionRef.set(supervisorSession, Option.some(secondSession));
            yield* Deferred.await(secondSubscribed);
            yield* Fiber.join(cleared);
            expect(subscribeCalls).toBe(2);

            const reconnectedWelcome = yield* awaitMatch(
              welcomeAtom,
              (result) => AsyncResult.isSuccess(result) && result.value === secondWelcome,
            ).pipe(Effect.forkChild);
            yield* Queue.offer(firstEvents, {
              version: 1,
              sequence: 4,
              type: "welcome",
              payload: { ...firstWelcome, cwd: "/stale" },
            });
            yield* Queue.offer(secondEvents, {
              version: 1,
              sequence: 1,
              type: "welcome",
              payload: secondWelcome,
            });
            expect(AsyncResult.getOrElse(yield* Fiber.join(reconnectedWelcome), () => null)).toBe(
              secondWelcome,
            );
          }),
        );
      }),
  );
});

describe("live host resources", () => {
  it.effect("polls every 15s while mounted and stops immediately on unmount", () =>
    Effect.gen(function* () {
      vi.useFakeTimers();
      try {
        yield* Effect.scoped(
          Effect.gen(function* () {
            let reads = 0;
            const client = {
              [WS_METHODS.serverGetHostResources]: () =>
                Effect.sync(() => ({
                  sampledAt: reads++,
                  cpuUtilization: 0.25,
                  cpuCount: 8,
                  availableMemoryBytes: 8_000,
                  totalMemoryBytes: 16_000,
                })),
            } as unknown as WsRpcProtocolClient;
            const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
              target: TARGET,
              state: yield* SubscriptionRef.make<SupervisorConnectionState>({
                ...AVAILABLE_CONNECTION_STATE,
                phase: "connected",
              }),
              session: yield* SubscriptionRef.make(Option.some(session(client))),
              prepared: yield* SubscriptionRef.make(Option.none<PreparedConnection>()),
              connect: Effect.void,
              disconnect: Effect.void,
              retryNow: Effect.void,
            });
            const environments = EnvironmentRegistry.EnvironmentRegistry.of({
              run: (_id, effect) =>
                Effect.provideService(
                  effect,
                  EnvironmentSupervisor.EnvironmentSupervisor,
                  supervisor,
                ),
              followStream: (_id, stream) =>
                Stream.provideService(
                  stream,
                  EnvironmentSupervisor.EnvironmentSupervisor,
                  supervisor,
                ),
            } as EnvironmentRegistry.EnvironmentRegistry["Service"]);
            const runtime = Atom.runtime(
              Layer.merge(
                Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, environments),
                Layer.succeed(Persistence.EnvironmentCacheStore, {
                  loadServerConfig: () => Effect.succeedNone,
                } as unknown as Persistence.EnvironmentCacheStore["Service"]),
              ),
            );
            const atoms = createServerEnvironmentAtoms(runtime, {
              initialConfigValueAtom: () => Atom.make(CONFIG),
            });
            const registry = yield* Effect.acquireRelease(Effect.sync(AtomRegistry.make), (value) =>
              Effect.sync(() => value.dispose()),
            );
            const live = atoms.liveHostResources({
              environmentId: TARGET.environmentId,
              input: {},
            });
            const unmount = registry.mount(live);
            const initial = yield* AtomRegistry.getResult(registry, live, {
              suspendOnWaiting: true,
            });
            expect(initial.sampledAt).toBe(0);
            expect(reads).toBe(1);

            yield* Effect.promise(() => vi.advanceTimersByTimeAsync(5_000));
            expect(reads).toBe(1);

            yield* Effect.promise(() => vi.advanceTimersByTimeAsync(9_999));
            expect(reads).toBe(1);

            yield* Effect.promise(() => vi.advanceTimersByTimeAsync(1));
            expect(reads).toBe(2);

            unmount();
            yield* Effect.promise(() => vi.advanceTimersByTimeAsync(30_000));
            expect(reads).toBe(2);
          }),
        );
      } finally {
        vi.useRealTimers();
      }
    }),
  );
});

describe("MCP gateway and icon query inputs", () => {
  it.effect(
    "preserves mcpGatewayServers and mcpServerIcons triggers alongside the shared lifecycle stream",
    () =>
      Effect.scoped(
        Effect.gen(function* () {
          let lifecycleCalls = 0;
          let gatewayCalls = 0;
          let iconCalls = 0;
          const client = {
            [WS_METHODS.subscribeServerConfig]: () => Stream.never,
            [WS_METHODS.subscribeServerLifecycle]: () => {
              lifecycleCalls += 1;
              return Stream.never;
            },
            [WS_METHODS.mcpGatewayServers]: () =>
              Effect.sync(() => {
                gatewayCalls += 1;
                return { enabled: true, servers: [] };
              }),
            [WS_METHODS.mcpServerIcons]: () =>
              Effect.sync(() => {
                iconCalls += 1;
                return { icons: {} };
              }),
            [WS_METHODS.mcpGatewaySignInComplete]: () => Effect.succeed({ signedIn: true }),
          } as unknown as WsRpcProtocolClient;
          const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
            target: TARGET,
            state: yield* SubscriptionRef.make<SupervisorConnectionState>({
              ...AVAILABLE_CONNECTION_STATE,
              phase: "connected",
            }),
            session: yield* SubscriptionRef.make(Option.some(session(client))),
            prepared: yield* SubscriptionRef.make(Option.none<PreparedConnection>()),
            connect: Effect.void,
            disconnect: Effect.void,
            retryNow: Effect.void,
          });
          const run: EnvironmentRegistry.EnvironmentRegistry["Service"]["run"] = (_id, effect) =>
            Effect.provideService(effect, EnvironmentSupervisor.EnvironmentSupervisor, supervisor);
          const runStream: EnvironmentRegistry.EnvironmentRegistry["Service"]["runStream"] = (
            _id,
            stream,
          ) =>
            Stream.provideService(stream, EnvironmentSupervisor.EnvironmentSupervisor, supervisor);
          const environments = EnvironmentRegistry.EnvironmentRegistry.of({
            run,
            runStream,
            followStream: runStream,
            stateChanges: () => Stream.never,
            retryNow: () => Effect.void,
          } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);
          const runtime = Atom.runtime(
            Layer.mergeAll(
              Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, environments),
              Layer.succeed(RpcPermissionGuard, { authorize: () => Effect.void }),
              Layer.succeed(Persistence.EnvironmentCacheStore, {
                loadServerConfig: () => Effect.succeedNone,
              } as unknown as Persistence.EnvironmentCacheStore["Service"]),
            ),
          );
          const baseConfig = {
            ...CONFIG,
            settings: {
              defaultAutoPull: false,
              mcpGatewayEnabled: true,
              mcpServers: {
                linear: {
                  enabled: true,
                  transport: { type: "http", url: "https://mcp.linear.app/v1" },
                },
              },
            },
          } as unknown as ServerConfig;
          const configAtom = Atom.make<ServerConfig | null>(baseConfig).pipe(Atom.keepAlive);
          const atoms = createServerEnvironmentAtoms(runtime, {
            initialConfigValueAtom: () => configAtom,
          });
          const registry = yield* Effect.acquireRelease(Effect.sync(AtomRegistry.make), (value) =>
            Effect.sync(() => value.dispose()),
          );

          const gatewayAtom = atoms.mcpGatewayServers({
            environmentId: TARGET.environmentId,
            input: {},
          });
          const iconsAtom = atoms.mcpServerIcons({
            environmentId: TARGET.environmentId,
            input: {},
          });
          const unmounts = [
            registry.mount(atoms.welcome({ environmentId: TARGET.environmentId, input: {} })),
            registry.mount(
              atoms.legacyThreadMigration({ environmentId: TARGET.environmentId, input: {} }),
            ),
            registry.mount(gatewayAtom),
            registry.mount(iconsAtom),
          ];
          yield* Effect.addFinalizer(() => Effect.sync(() => unmounts.forEach((u) => u())));

          yield* AtomRegistry.getResult(registry, gatewayAtom, { suspendOnWaiting: true });
          yield* AtomRegistry.getResult(registry, iconsAtom, { suspendOnWaiting: true });
          expect(lifecycleCalls).toBe(1);
          expect(gatewayCalls).toBe(1);
          expect(iconCalls).toBe(1);

          // Changing an MCP HTTP server URL refreshes both gateway servers and server icons.
          registry.set(configAtom, {
            ...baseConfig,
            settings: {
              ...baseConfig.settings,
              mcpServers: {
                linear: {
                  enabled: true,
                  transport: { type: "http", url: "https://mcp.linear.app/v2" },
                },
              },
            },
          } as unknown as ServerConfig);
          yield* AtomRegistry.getResult(registry, gatewayAtom, { suspendOnWaiting: true });
          yield* AtomRegistry.getResult(registry, iconsAtom, { suspendOnWaiting: true });
          expect(gatewayCalls).toBe(2);
          expect(iconCalls).toBe(2);

          // Unrelated settings changes leave mcpGatewayServers and mcpServerIcons untouched.
          registry.set(configAtom, {
            ...baseConfig,
            settings: {
              ...baseConfig.settings,
              defaultAutoPull: true,
              mcpServers: {
                linear: {
                  enabled: true,
                  transport: { type: "http", url: "https://mcp.linear.app/v2" },
                },
              },
            },
          } as unknown as ServerConfig);
          yield* AtomRegistry.getResult(registry, gatewayAtom, { suspendOnWaiting: true });
          expect(gatewayCalls).toBe(2);
          expect(iconCalls).toBe(2);

          // Bumping mcpGatewayRevision (as sign-in completion / sign-out does) refreshes both queries.
          bumpMcpGatewayRevision(registry, TARGET.environmentId);
          yield* AtomRegistry.getResult(registry, gatewayAtom, { suspendOnWaiting: true });
          yield* AtomRegistry.getResult(registry, iconsAtom, { suspendOnWaiting: true });
          expect(gatewayCalls).toBe(3);
          expect(iconCalls).toBe(3);
          expect(lifecycleCalls).toBe(1);
        }),
      ),
  );
});

describe("resource telemetry history", () => {
  it.effect.each([
    ["resourceTelemetryHistory", WS_METHODS.serverGetResourceTelemetryHistory],
    ["processResourceHistory", WS_METHODS.serverGetProcessResourceHistory],
  ] as const)(
    "%s merges recomputed leading partial and trailing incremental buckets, and falls back to full reads when leading buckets are missing",
    ([atomKey, method]) =>
      Effect.gen(function* () {
        vi.useFakeTimers();
        try {
          yield* Effect.scoped(
            Effect.gen(function* () {
              const baseMs = Date.parse("2026-06-17T12:00:00.000Z");
              const bucket = (
                startOffsetMs: number,
                endOffsetMs: number,
                avgCpuPercent: number,
              ) => ({
                startedAt: DateTime.makeUnsafe(baseMs + startOffsetMs),
                endedAt: DateTime.makeUnsafe(baseMs + endOffsetMs),
                avgCpuPercent,
                maxCpuPercent: avgCpuPercent,
                maxRssBytes: 1_024,
                ioReadBytes: 0,
                ioWriteBytes: 0,
                maxProcessCount: 1,
              });
              const requests: Array<{
                readonly windowMs: number;
                readonly bucketMs: number;
                readonly sinceTimestamp?: number;
              }> = [];
              const client = {
                [method]: (input: {
                  readonly windowMs: number;
                  readonly bucketMs: number;
                  readonly sinceTimestamp?: number;
                }) =>
                  Effect.sync(() => {
                    requests.push(input);
                    if (requests.length === 1) {
                      return {
                        readAt: DateTime.makeUnsafe(baseMs + 63_000),
                        windowMs: 60_000,
                        bucketMs: 10_000,
                        sampleIntervalMs: 1_000,
                        retainedSampleCount: 7,
                        buckets: [
                          bucket(3_000, 10_000, 99),
                          bucket(10_000, 20_000, 10),
                          bucket(20_000, 30_000, 20),
                          bucket(30_000, 40_000, 30),
                          bucket(40_000, 50_000, 40),
                          bucket(50_000, 60_000, 50),
                          bucket(60_000, 63_000, 60),
                        ],
                        topProcesses: [],
                      };
                    }
                    if (requests.length === 2) {
                      // Rolling 63s -> 68s: server recomputes partial leading [8s, 10s) and trailing [60s, 68s].
                      return {
                        readAt: DateTime.makeUnsafe(baseMs + 68_000),
                        windowMs: 60_000,
                        bucketMs: 10_000,
                        sampleIntervalMs: 1_000,
                        retainedSampleCount: 8,
                        incremental: true,
                        buckets: [bucket(8_000, 10_000, 12), bucket(60_000, 68_000, 65)],
                        topProcesses: [],
                      };
                    }
                    if (requests.length === 3) {
                      // Rolling 68s -> 73s without recomputed leading [13s, 20s) must trigger a full-read fallback.
                      return {
                        readAt: DateTime.makeUnsafe(baseMs + 73_000),
                        windowMs: 60_000,
                        bucketMs: 10_000,
                        sampleIntervalMs: 1_000,
                        retainedSampleCount: 8,
                        incremental: true,
                        buckets: [bucket(60_000, 70_000, 66), bucket(70_000, 73_000, 70)],
                        topProcesses: [],
                      };
                    }
                    // Full fallback read (no sinceTimestamp) returns the exact rolling window.
                    return {
                      readAt: DateTime.makeUnsafe(baseMs + 73_000),
                      windowMs: 60_000,
                      bucketMs: 10_000,
                      sampleIntervalMs: 1_000,
                      retainedSampleCount: 8,
                      buckets: [
                        bucket(13_000, 20_000, 15),
                        bucket(20_000, 30_000, 20),
                        bucket(30_000, 40_000, 30),
                        bucket(40_000, 50_000, 40),
                        bucket(50_000, 60_000, 50),
                        bucket(60_000, 70_000, 66),
                        bucket(70_000, 73_000, 70),
                      ],
                      topProcesses: [],
                    };
                  }),
              } as unknown as WsRpcProtocolClient;
              const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
                target: TARGET,
                state: yield* SubscriptionRef.make<SupervisorConnectionState>({
                  ...AVAILABLE_CONNECTION_STATE,
                  phase: "connected",
                }),
                session: yield* SubscriptionRef.make(Option.some(session(client))),
                prepared: yield* SubscriptionRef.make(Option.none<PreparedConnection>()),
                connect: Effect.void,
                disconnect: Effect.void,
                retryNow: Effect.void,
              });
              const environments = EnvironmentRegistry.EnvironmentRegistry.of({
                run: (_id, effect) =>
                  Effect.provideService(
                    effect,
                    EnvironmentSupervisor.EnvironmentSupervisor,
                    supervisor,
                  ),
                followStream: (_id, stream) =>
                  Stream.provideService(
                    stream,
                    EnvironmentSupervisor.EnvironmentSupervisor,
                    supervisor,
                  ),
              } as EnvironmentRegistry.EnvironmentRegistry["Service"]);
              const runtime = Atom.runtime(
                Layer.merge(
                  Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, environments),
                  Layer.succeed(Persistence.EnvironmentCacheStore, {
                    loadServerConfig: () => Effect.succeedNone,
                  } as unknown as Persistence.EnvironmentCacheStore["Service"]),
                ),
              );
              const atoms = createServerEnvironmentAtoms(runtime, {
                initialConfigValueAtom: () => Atom.make(CONFIG),
              });
              const registry = yield* Effect.acquireRelease(
                Effect.sync(AtomRegistry.make),
                (value) => Effect.sync(() => value.dispose()),
              );
              const history: Atom.Atom<
                AsyncResult.AsyncResult<
                  {
                    readonly buckets: ReadonlyArray<{
                      readonly startedAt: DateTime.Utc;
                      readonly endedAt: DateTime.Utc;
                      readonly avgCpuPercent: number;
                    }>;
                    readonly incremental?: boolean | undefined;
                  },
                  Error
                >
              > = atoms[atomKey]({
                environmentId: TARGET.environmentId,
                input: { windowMs: 60_000, bucketMs: 10_000 },
              });
              const unmount = registry.mount(history);
              const first = yield* AtomRegistry.getResult(registry, history, {
                suspendOnWaiting: true,
              });
              expect(requests[0]).toEqual({ windowMs: 60_000, bucketMs: 10_000 });
              expect(first.buckets.map((entry) => entry.avgCpuPercent)).toEqual([
                99, 10, 20, 30, 40, 50, 60,
              ]);

              yield* Effect.promise(() => vi.advanceTimersByTimeAsync(5_000));
              const merged = yield* AtomRegistry.getResult(registry, history, {
                suspendOnWaiting: true,
              });
              expect(requests[1]).toEqual({
                windowMs: 60_000,
                bucketMs: 10_000,
                sinceTimestamp: baseMs + 60_000,
              });
              expect(merged.incremental).toBe(false);
              // Old [3s, 10s) (avg 99) is replaced by recomputed [8s, 10s) (avg 12); interior [10s..60s) retained.
              expect(merged.buckets.map((entry) => entry.avgCpuPercent)).toEqual([
                12, 10, 20, 30, 40, 50, 65,
              ]);
              expect(DateTime.toEpochMillis(merged.buckets[0]!.startedAt)).toBe(baseMs + 8_000);

              // Next tick: server omits recomputed leading [13s, 20s) -> client refuses stale [10s, 20s) and falls back to full read.
              yield* Effect.promise(() => vi.advanceTimersByTimeAsync(5_000));
              const fallback = yield* AtomRegistry.getResult(registry, history, {
                suspendOnWaiting: true,
              });
              expect(requests[2]).toEqual({
                windowMs: 60_000,
                bucketMs: 10_000,
                sinceTimestamp: baseMs + 60_000,
              });
              expect(requests[3]).toEqual({
                windowMs: 60_000,
                bucketMs: 10_000,
              });
              expect(fallback.buckets.map((entry) => entry.avgCpuPercent)).toEqual([
                15, 20, 30, 40, 50, 66, 70,
              ]);
              expect(DateTime.toEpochMillis(fallback.buckets[0]!.startedAt)).toBe(baseMs + 13_000);
              unmount();
            }),
          );
        } finally {
          vi.useRealTimers();
        }
      }),
  );

  it("requests full history after a read with no retained samples so recovered samples backfill", () => {
    const lastBucketStartMs = Date.parse("2026-06-17T12:00:50.000Z");
    const previous = (retainedSampleCount: number) =>
      Option.some({
        windowMs: 60_000,
        bucketMs: 10_000,
        retainedSampleCount,
        buckets: [{ startedAt: DateTime.makeUnsafe(lastBucketStartMs) }],
      });
    expect(diagnosticsHistorySinceTimestamp(previous(0), {})).toBeUndefined();
    expect(diagnosticsHistorySinceTimestamp(previous(3), {})).toBe(lastBucketStartMs);
  });

  it("rejects incremental merge when windowStartMs cuts through a retained bucket without replacement", () => {
    const baseMs = Date.parse("2026-06-17T12:00:00.000Z");
    const bucket = (startOffsetMs: number, endOffsetMs: number, avgCpuPercent: number) => ({
      startedAt: DateTime.makeUnsafe(baseMs + startOffsetMs),
      endedAt: DateTime.makeUnsafe(baseMs + endOffsetMs),
      avgCpuPercent,
    });
    const merged = mergeIncrementalDiagnosticsBuckets(
      Option.some({
        windowMs: 30_000,
        bucketMs: 10_000,
        buckets: [bucket(0, 10_000, 10), bucket(10_000, 20_000, 50), bucket(20_000, 30_000, 30)],
      }),
      {
        readAt: DateTime.makeUnsafe(baseMs + 42_000),
        windowMs: 30_000,
        bucketMs: 10_000,
        incremental: true,
        buckets: [
          bucket(20_000, 30_000, 30),
          bucket(30_000, 40_000, 40),
          bucket(40_000, 42_000, 42),
        ],
      },
    );
    expect(merged).toBeNull();
  });
});

describe("usage summary revision deduplication", () => {
  it.effect(
    "passes ifRevision across provisional, plain, and awaitRefresh reads and hydrates cached buckets",
    () =>
      Effect.scoped(
        Effect.gen(function* () {
          const requests: UsageSummaryInput[] = [];
          const bucket = {
            day: UsageDay.make("2026-08-01"),
            provider: "claude" as const,
            model: "claude-fable-5",
            totals: {
              uncachedInputTokens: 10,
              cachedInputTokens: 0,
              cacheCreationTokens: 0,
              outputTokens: 5,
              reasoningTokens: 0,
            },
            costUsd: 0.01,
            cacheSavingsUsd: 0,
            costSource: "modelPriced" as const,
            records: 1,
            unpricedRecords: 0,
            sessions: 1,
          };
          const baseSource = {
            fingerprint: {
              hostId: "host-1",
              provider: "claude" as const,
              resolvedHomePath: "/home/user/.claude",
              volumeId: "1:1",
            },
            status: "ok" as const,
            scannedFiles: 1,
            skippedFiles: 0,
            malformedRecords: 0,
            distinctSessions: 1,
            message: null,
          };
          const baseSummary: UsageSummary = {
            contractVersion: 6,
            readAt: "2026-08-01T10:00:00.000Z",
            timeZone: "UTC",
            sinceDay: UsageDay.make("2026-08-01"),
            untilDay: UsageDay.make("2026-08-01"),
            buckets: [bucket],
            sources: [{ ...baseSource, refreshing: true }],
            pricing: {
              status: "fresh",
              source: "litellm",
              fetchedAt: "2026-08-01T09:00:00.000Z",
              knownModels: 1,
            },
            scanDurationMs: 12,
            revision: "rev-1",
          };
          const client = {
            [WS_METHODS.serverGetUsageSummary]: (input: UsageSummaryInput) =>
              Effect.sync((): UsageSummary => {
                requests.push(input);
                if (input.provisional === true) {
                  return baseSummary;
                }
                if (input.awaitRefresh === true) {
                  return {
                    ...baseSummary,
                    readAt: "2026-08-01T10:00:02.000Z",
                    buckets: [],
                    sources: [baseSource],
                    notModified: true,
                  };
                }
                if (requests.length === 2) {
                  return {
                    ...baseSummary,
                    readAt: "2026-08-01T10:00:01.000Z",
                    buckets: [],
                    notModified: true,
                  };
                }
                if (requests.length === 4) {
                  // Warm refresh with changed usage returns new buckets and new revision.
                  return {
                    ...baseSummary,
                    readAt: "2026-08-01T10:05:00.000Z",
                    buckets: [{ ...bucket, records: 2 }],
                    sources: [baseSource],
                    revision: "rev-2",
                  };
                }
                // Forced fresh scan with unchanged buckets still benefits from ifRevision hydration.
                return {
                  ...baseSummary,
                  readAt: "2026-08-01T10:06:00.000Z",
                  buckets: [],
                  sources: [baseSource],
                  revision: "rev-2",
                  notModified: true,
                };
              }),
          } as unknown as WsRpcProtocolClient;
          const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
            target: TARGET,
            state: yield* SubscriptionRef.make<SupervisorConnectionState>({
              ...AVAILABLE_CONNECTION_STATE,
              phase: "connected",
            }),
            session: yield* SubscriptionRef.make(Option.some(session(client))),
            prepared: yield* SubscriptionRef.make(Option.none<PreparedConnection>()),
            connect: Effect.void,
            disconnect: Effect.void,
            retryNow: Effect.void,
          });
          const environments = EnvironmentRegistry.EnvironmentRegistry.of({
            run: (_id, effect) =>
              Effect.provideService(
                effect,
                EnvironmentSupervisor.EnvironmentSupervisor,
                supervisor,
              ),
            followStream: (_id, stream) =>
              Stream.provideService(
                stream,
                EnvironmentSupervisor.EnvironmentSupervisor,
                supervisor,
              ),
          } as EnvironmentRegistry.EnvironmentRegistry["Service"]);
          const runtime = Atom.runtime(
            Layer.merge(
              Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, environments),
              Layer.succeed(Persistence.EnvironmentCacheStore, {
                loadServerConfig: () => Effect.succeedNone,
              } as unknown as Persistence.EnvironmentCacheStore["Service"]),
            ),
          );
          const atoms = createServerEnvironmentAtoms(runtime, {
            initialConfigValueAtom: () => Atom.make(CONFIG),
          });
          const registry = yield* Effect.acquireRelease(Effect.sync(AtomRegistry.make), (value) =>
            Effect.sync(() => value.dispose()),
          );
          const queryInput: UsageSummaryInput = {
            timeZone: "UTC",
            sinceDay: UsageDay.make("2026-08-01"),
            untilDay: UsageDay.make("2026-08-01"),
          };
          const query = atoms.usageSummary({
            environmentId: TARGET.environmentId,
            input: queryInput,
          });
          const unmount = registry.mount(query);
          const settled = yield* AtomRegistry.getResult(registry, query, {
            suspendOnWaiting: true,
          });
          expect(requests).toEqual([
            { ...queryInput, provisional: true },
            { ...queryInput, maxStaleMs: 60_000, ifRevision: "rev-1" },
            { ...queryInput, awaitRefresh: true, maxStaleMs: 60_000, ifRevision: "rev-1" },
          ]);
          expect(settled.revision).toBe("rev-1");
          expect(settled.notModified).toBeUndefined();
          expect(settled.buckets).toEqual([bucket]);
          expect(settled.sources[0]?.refreshing).toBeUndefined();

          registry.refresh(query);
          const refreshed = yield* AtomRegistry.getResult(registry, query, {
            suspendOnWaiting: true,
          });
          expect(requests[3]).toEqual({
            ...queryInput,
            maxStaleMs: 60_000,
            ifRevision: "rev-1",
          });
          expect(refreshed.revision).toBe("rev-2");
          expect(refreshed.buckets).toEqual([{ ...bucket, records: 2 }]);

          unmount();
        }),
      ),
  );

  it("hydrateUsageSummary reuses cached buckets only when notModified matches base.revision", () => {
    const bucket = {
      day: UsageDay.make("2026-08-01"),
      provider: "claude" as const,
      model: "claude-fable-5",
      totals: {
        uncachedInputTokens: 10,
        cachedInputTokens: 0,
        cacheCreationTokens: 0,
        outputTokens: 5,
        reasoningTokens: 0,
      },
      costUsd: 0.01,
      cacheSavingsUsd: 0,
      costSource: "modelPriced" as const,
      records: 1,
      unpricedRecords: 0,
      sessions: 1,
    };
    const base: UsageSummary = {
      contractVersion: 6,
      readAt: "2026-08-01T10:00:00.000Z",
      timeZone: "UTC",
      sinceDay: UsageDay.make("2026-08-01"),
      untilDay: UsageDay.make("2026-08-01"),
      buckets: [bucket],
      sources: [],
      pricing: {
        status: "fresh",
        source: "litellm",
        fetchedAt: "2026-08-01T09:00:00.000Z",
        knownModels: 1,
      },
      scanDurationMs: 10,
      revision: "rev-2",
    };

    // Matching revision hydrates cached buckets and strips notModified.
    const matched = hydrateUsageSummary(
      { ...base, buckets: [], revision: "rev-2", notModified: true },
      base,
    );
    expect(matched.buckets).toEqual([bucket]);
    expect(matched.notModified).toBeUndefined();

    // Mismatched revision must NOT attach base's buckets from a different revision.
    const mismatchedReply: UsageSummary = {
      ...base,
      buckets: [],
      revision: "rev-1",
      notModified: true,
    };
    expect(hydrateUsageSummary(mismatchedReply, base)).toBe(mismatchedReply);

    // Null base or missing revision returns the reply unchanged.
    expect(hydrateUsageSummary(mismatchedReply, null)).toBe(mismatchedReply);
    const { revision: _ignoredRevision, ...baseWithoutRevision } = base;
    const missingRevisionReply: UsageSummary = {
      ...baseWithoutRevision,
      buckets: [],
      notModified: true,
    };
    expect(hydrateUsageSummary(missingRevisionReply, baseWithoutRevision)).toBe(
      missingRevisionReply,
    );
  });
});

describe("derived server query triggers", () => {
  it.effect("keeps toolsList and mcpGatewayServers stable across unrelated config updates", () =>
    Effect.scoped(
      Effect.gen(function* () {
        let toolsCalls = 0;
        let gatewayCalls = 0;
        const client = {
          [WS_METHODS.toolsList]: () =>
            Effect.sync(() => {
              toolsCalls += 1;
              return { tools: [], mcpServers: [] };
            }),
          [WS_METHODS.mcpGatewayServers]: () =>
            Effect.sync(() => {
              gatewayCalls += 1;
              return { enabled: false, servers: [] };
            }),
        } as unknown as WsRpcProtocolClient;
        const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
          target: TARGET,
          state: yield* SubscriptionRef.make<SupervisorConnectionState>({
            ...AVAILABLE_CONNECTION_STATE,
            desired: true,
            network: "online",
            phase: "connected",
            attempt: 1,
            generation: 1,
          }),
          session: yield* SubscriptionRef.make(Option.some(session(client))),
          prepared: yield* SubscriptionRef.make(Option.none<PreparedConnection>()),
          connect: Effect.void,
          disconnect: Effect.void,
          retryNow: Effect.void,
        } satisfies EnvironmentSupervisor.EnvironmentSupervisor["Service"]);
        type Environments = EnvironmentRegistry.EnvironmentRegistry["Service"];
        const run: Environments["run"] = (_environmentId, effect) =>
          Effect.provideService(effect, EnvironmentSupervisor.EnvironmentSupervisor, supervisor);
        const runStream: Environments["runStream"] = (_environmentId, stream) =>
          Stream.provideService(stream, EnvironmentSupervisor.EnvironmentSupervisor, supervisor);
        const environments = EnvironmentRegistry.EnvironmentRegistry.of({
          run,
          runStream,
          followStream: runStream,
          stateChanges: () => Stream.never,
          retryNow: () => Effect.void,
        } as unknown as Environments);
        const runtime = Atom.runtime(
          Layer.mergeAll(
            Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, environments),
            Layer.succeed(Persistence.EnvironmentCacheStore, {
              loadServerConfig: () => Effect.succeedNone,
            } as unknown as Persistence.EnvironmentCacheStore["Service"]),
          ),
        );
        const baseConfig = {
          ...CONFIG,
          providers: [
            {
              instanceId: ProviderInstanceId.make("codex"),
              enabled: true,
              checkedAt: "2026-01-01T00:00:00.000Z",
              skills: [],
              workspaceSnapshots: [
                {
                  cwd: "/repo",
                  checkedAt: "2026-01-01T00:00:00.000Z",
                  slashCommands: [],
                  skills: [],
                },
              ],
            },
          ],
          settings: {
            defaultAutoPull: false,
            disabledSkills: [],
            mcpServers: {},
            projectSettingsOverrides: {},
            mcpGatewayEnabled: false,
            secretProviders: [],
          },
        } as unknown as ServerConfig;
        const configAtom = Atom.make<ServerConfig | null>(baseConfig).pipe(Atom.keepAlive);
        const atoms = createServerEnvironmentAtoms(runtime, {
          initialConfigValueAtom: () => configAtom,
        });
        const registry = yield* Effect.acquireRelease(
          Effect.sync(() =>
            AtomRegistry.make({
              scheduleTask: (task) => {
                let cancelled = false;
                queueMicrotask(() => {
                  if (!cancelled) task();
                });
                return () => {
                  cancelled = true;
                };
              },
            }),
          ),
          (value) => Effect.sync(() => value.dispose()),
        );
        const toolsAtom = atoms.toolsList({ environmentId: TARGET.environmentId, input: {} });
        const gatewayAtom = atoms.mcpGatewayServers({
          environmentId: TARGET.environmentId,
          input: {},
        });
        const unmountTools = registry.mount(toolsAtom);
        const unmountGateway = registry.mount(gatewayAtom);
        yield* Effect.addFinalizer(() =>
          Effect.sync(() => {
            unmountTools();
            unmountGateway();
          }),
        );

        yield* AtomRegistry.getResult(registry, toolsAtom, { suspendOnWaiting: true });
        yield* AtomRegistry.getResult(registry, gatewayAtom, { suspendOnWaiting: true });
        expect(toolsCalls).toBe(1);
        expect(gatewayCalls).toBe(1);

        // Unrelated updates (usage limit polls, checkedAt/slashCommands, unrelated settings) must not refetch either query.
        registry.set(configAtom, {
          ...baseConfig,
          usageLimitSources: [{ id: "usage-1" }],
          providers: [
            {
              ...baseConfig.providers[0]!,
              checkedAt: "2026-01-01T00:01:00.000Z",
              workspaceSnapshots: [
                {
                  cwd: "/repo",
                  checkedAt: "2026-01-01T00:01:00.000Z",
                  slashCommands: [{ name: "compact" }],
                  skills: [],
                },
              ],
            },
          ],
          settings: { ...baseConfig.settings, defaultAutoPull: true },
        } as unknown as ServerConfig);
        yield* Effect.yieldNow;
        expect(toolsCalls).toBe(1);
        expect(gatewayCalls).toBe(1);

        // A skill toggle refetches only toolsList.
        registry.set(configAtom, {
          ...baseConfig,
          settings: { ...baseConfig.settings, disabledSkills: ["skill-a"] },
        } as unknown as ServerConfig);
        yield* AtomRegistry.getResult(registry, toolsAtom, { suspendOnWaiting: true });
        expect(toolsCalls).toBe(2);
        expect(gatewayCalls).toBe(1);

        // Toggling the MCP gateway refetches only mcpGatewayServers.
        registry.set(configAtom, {
          ...baseConfig,
          settings: {
            ...baseConfig.settings,
            disabledSkills: ["skill-a"],
            mcpGatewayEnabled: true,
          },
        } as unknown as ServerConfig);
        yield* AtomRegistry.getResult(registry, gatewayAtom, { suspendOnWaiting: true });
        expect(toolsCalls).toBe(2);
        expect(gatewayCalls).toBe(2);

        // Remounting while fresh after the projected trigger atom was disposed must not refetch.
        unmountGateway();
        yield* Effect.promise(() => Promise.resolve().then(() => Promise.resolve()));
        const remountGateway = registry.mount(gatewayAtom);
        yield* AtomRegistry.getResult(registry, gatewayAtom, { suspendOnWaiting: true });
        expect(gatewayCalls).toBe(2);

        // Changing a relevant field while unmounted stays silent until remount, then refetches once.
        remountGateway();
        yield* Effect.promise(() => Promise.resolve().then(() => Promise.resolve()));
        registry.set(configAtom, {
          ...baseConfig,
          settings: {
            ...baseConfig.settings,
            disabledSkills: ["skill-a"],
            mcpGatewayEnabled: false,
          },
        } as unknown as ServerConfig);
        yield* Effect.yieldNow;
        expect(gatewayCalls).toBe(2);

        const remountAfterChange = registry.mount(gatewayAtom);
        yield* Effect.addFinalizer(() => Effect.sync(remountAfterChange));
        yield* AtomRegistry.getResult(registry, gatewayAtom, { suspendOnWaiting: true });
        expect(gatewayCalls).toBe(3);
      }),
    ),
  );
});
