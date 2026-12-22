import {
  ProviderDriverKind,
  ProviderInstanceId,
  ServerLifecycleStreamEvent,
  ServerSettings,
  USAGE_CONTRACT_VERSION,
  UsageDay,
  UsagePricing,
  UsageReadError,
  UsageSummary,
  UsageSummaryInput,
  WS_METHODS,
  type EnvironmentId,
  type ExecutionEnvironmentDescriptor,
  type ServerConfig,
  type ServerLifecycleStreamEvent as ServerLifecycleStreamEventType,
  type UsageSource,
} from "@noli/contracts";
import { expect } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Schema from "effect/Schema";
import { AsyncResult, Atom, AtomRegistry } from "effect/reactivity";
import { vi } from "vite-plus/test";

import { bumpMcpGatewayRevision } from "../../src/state/mcpGatewayRevision.ts";
import { runAtomCommand } from "../../src/state/runtime.ts";
import { refreshUsage } from "../../src/state/usage.ts";
import * as EnvironmentServers from "../../src/state/environmentServers.ts";
import { createServerEnvironmentAtoms } from "../../src/state/server.ts";
import { createEnvironmentSessionAtoms } from "../../src/state/session.ts";
import { makeDefaultServerConfig, type FakeHostOptions } from "../FakeHost.ts";
import { Client, Host, doStep, expectStep } from "./Actors.ts";
import {
  ClientStoryStepError,
  atomRegistry,
  awaitAtom,
  awaitAtomSuccess,
  createStoryStore,
  loopbackOrigin,
  makeAtomRuntime,
  reconnectHost,
  recordRpcStream,
  useFakePollingTimers,
  type ClientStoryState,
  type HostRef,
  type RpcStreamRecorder,
  type StoryStep,
} from "./Runner.ts";

const encodeLifecycleEvent = Schema.encodeSync(ServerLifecycleStreamEvent);
// Story hosts stay connected while a manual Usage refresh runs.
const connectedPresentation = Atom.make({
  connection: { phase: "connected" as const, error: null, traceId: null },
});
const connectedPresentations = { presentationAtom: () => connectedPresentation };
const encodeUsageSummary = Schema.encodeSync(UsageSummary);
const decodeUsageSummaryInput = Schema.decodeUnknownSync(UsageSummaryInput);
const sameServerSettings = Schema.toEquivalence(ServerSettings);

const TEST_PRICING: UsagePricing = {
  status: "unavailable",
  source: "test",
  fetchedAt: null,
  knownModels: 0,
};

type ServerAtoms = ReturnType<typeof createServerEnvironmentAtoms>;
type ServerAtomOptions = Omit<
  Parameters<typeof createServerEnvironmentAtoms>[1],
  "initialConfigValueAtom"
> &
  EnvironmentServers.ServerConfigSubscriptionOptions;
type ServerQueryKey =
  | "liveHostResources"
  | "toolsList"
  | "mcpGatewayServers"
  | "mcpServerIcons"
  | "resourceTelemetryHistory"
  | "processResourceHistory"
  | "welcome"
  | "legacyThreadMigration";

type ServerCommandKey = "refreshProviders" | "mcpGatewaySignInComplete";

type ServerQueryInput<K extends ServerQueryKey> = Parameters<ServerAtoms[K]>[0]["input"];
type ServerQueryValue<K extends ServerQueryKey> =
  ReturnType<ServerAtoms[K]> extends Atom.Atom<AsyncResult.AsyncResult<infer A, unknown>>
    ? A
    : never;
type ServerCommandInput<K extends ServerCommandKey> = Parameters<ServerAtoms[K]["run"]>[1] extends {
  readonly input: infer I;
}
  ? I
  : never;

const STREAM_ATOM_KEYS = new Set<ServerQueryKey>(["welcome", "legacyThreadMigration"]);

interface ServerBootOptions {
  readonly atomOptions?: ServerAtomOptions;
  readonly microtaskScheduler?: boolean;
}

interface ServerHostContext {
  readonly rpcLogs: Map<string, Array<unknown>>;
  readonly mountedAtoms: Map<
    ServerQueryKey,
    { readonly atom: Atom.Atom<AsyncResult.AsyncResult<unknown, unknown>>; detach: () => void }
  >;
  configGate?: Deferred.Deferred<void> | null;
  lifecycle?: {
    readonly stream: RpcStreamRecorder<ServerLifecycleStreamEventType>;
    welcomeNotifications: number;
    welcomeSnapshot: number;
  };
  usage?: {
    readonly requests: Array<UsageSummaryInput>;
    readonly input: UsageSummaryInput;
    readonly queryAtom: ReturnType<ServerAtoms["usageSummary"]>;
    readonly unmount: () => void;
    readonly started: Deferred.Deferred<void>;
    readonly release: Deferred.Deferred<void>;
    readonly interruptedObserved: Deferred.Deferred<void>;
    requestCountSnapshot: number;
    readonly queryCacheSizeSnapshot: number;
  };
}

interface ServerStoryContext {
  registry: AtomRegistry.AtomRegistry | null;
  atoms: ServerAtoms | null;
  readonly hosts: Map<EnvironmentId, ServerHostContext>;
}

const storyStore = createStoryStore<ServerStoryContext>(() => ({
  registry: null,
  atoms: null,
  hosts: new Map(),
}));

const hostCtx = (state: ClientStoryState, host: HostRef): ServerHostContext => {
  const { hosts } = storyStore.get(state);
  let ctx = hosts.get(host.environmentId);
  if (ctx === undefined) {
    ctx = { rpcLogs: new Map(), mountedAtoms: new Map() };
    hosts.set(host.environmentId, ctx);
  }
  return ctx;
};

const booted = (state: ClientStoryState) => {
  const { atoms, registry } = storyStore.get(state);
  if (atoms === null || registry === null) {
    throw new Error("Server atoms have not been booted yet. Call Server.connect(...) first.");
  }
  return { atoms, registry };
};

// Streaming atoms keep `result.waiting === true` while subscribed, so match `isSuccess` directly.
const awaitStreamValue = <A, E>(
  registry: AtomRegistry.AtomRegistry,
  atom: Atom.Atom<AsyncResult.AsyncResult<A, E>>,
  predicate: (value: A) => boolean = () => true,
): Effect.Effect<A> =>
  awaitAtom(registry, atom, (r) => AsyncResult.isSuccess(r) && predicate(r.value)).pipe(
    Effect.map(AsyncResult.getOrThrow),
  );

const resolveQueryAtom = <K extends ServerQueryKey>(
  atoms: ServerAtoms,
  environmentId: EnvironmentId,
  key: K,
  input: ServerQueryInput<K>,
): Atom.Atom<AsyncResult.AsyncResult<ServerQueryValue<K>, unknown>> => {
  const factory = atoms[key] as (arg: {
    readonly environmentId: EnvironmentId;
    readonly input: ServerQueryInput<K>;
  }) => Atom.Atom<AsyncResult.AsyncResult<ServerQueryValue<K>, unknown>>;
  return factory({ environmentId, input });
};

const bootAtomsImpl = Effect.fn("ServerStory.bootAtoms")(function* (
  state: ClientStoryState,
  options?: ServerBootOptions,
) {
  const story = storyStore.get(state);
  story.registry?.dispose();
  story.registry = null;
  story.atoms = null;

  const { omitRefreshedProviders, ...subscription } = options?.atomOptions ?? {};
  // The config subscription opens with these options, as an app's EnvironmentServers layer does.
  const atomRuntime = yield* makeAtomRuntime(state, EnvironmentServers.layer(subscription));
  const sessions = createEnvironmentSessionAtoms(atomRuntime);
  const atoms = createServerEnvironmentAtoms(atomRuntime, {
    ...(omitRefreshedProviders === undefined ? {} : { omitRefreshedProviders }),
    initialConfigValueAtom: sessions.initialConfigValueAtom,
  });
  const registry = yield* atomRegistry(
    options?.microtaskScheduler === true
      ? {
          scheduleTask: (task) => {
            let cancelled = false;
            queueMicrotask(() => !cancelled && task());
            return () => {
              cancelled = true;
            };
          },
        }
      : undefined,
  );
  story.atoms = atoms;
  story.registry = registry;
  return { atoms, registry };
});

const mountLiveConfigImpl = Effect.fn("ServerStory.mountLiveConfig")(function* (
  registry: AtomRegistry.AtomRegistry,
  atoms: ServerAtoms,
  environmentId: EnvironmentId,
  awaitLive: boolean,
) {
  const projection = atoms.configProjection({ environmentId, input: {} });
  yield* AtomRegistry.mount(registry, projection);
  yield* AtomRegistry.mount(registry, atoms.configValueAtom(environmentId));
  if (!awaitLive) return;
  yield* awaitStreamValue(registry, projection, (v) => v.source === "live");
  yield* awaitAtom(registry, atoms.configValueAtom(environmentId), (cfg) => cfg !== null);
});

const cursorSource = (refreshing: boolean): UsageSource => ({
  fingerprint: {
    hostId: "cursor.com",
    provider: "cursor",
    resolvedHomePath: "cursor-account:abc",
    volumeId: "abc",
  },
  status: "ok",
  scannedFiles: 1,
  skippedFiles: 0,
  malformedRecords: 0,
  distinctSessions: 1,
  message: null,
  ...(refreshing ? { refreshing: true as const } : {}),
});

const makeUsageSummary = (
  input: UsageSummaryInput,
  price: number,
  overrides: Partial<UsageSummary> = {},
): UsageSummary => ({
  contractVersion: USAGE_CONTRACT_VERSION,
  readAt: "2026-09-04T12:00:00Z",
  ...input,
  buckets: [
    {
      day: input.sinceDay,
      provider: "codex",
      model: "custom-model",
      totals: {
        uncachedInputTokens: 1_000_000,
        cachedInputTokens: 0,
        cacheCreationTokens: 0,
        outputTokens: 0,
        reasoningTokens: 0,
      },
      costUsd: price,
      cacheSavingsUsd: 0,
      costSource: price === 0 ? "unpriced" : "modelPriced",
      records: 1,
      unpricedRecords: price === 0 ? 1 : 0,
      sessions: 1,
    },
  ],
  sources: [],
  pricing: TEST_PRICING,
  scanDurationMs: 0,
  ...overrides,
});

const runCommandImpl = <Payload, A, E>(
  label: string,
  registry: AtomRegistry.AtomRegistry,
  command: Parameters<typeof runAtomCommand<Payload, A, E>>[1],
  payload: Payload,
): Effect.Effect<void, ClientStoryStepError> =>
  Effect.promise((signal) =>
    runAtomCommand(registry, command, payload, {
      reportFailure: false,
      reportDefect: false,
      signal,
    }),
  ).pipe(
    Effect.flatMap((result) => {
      if (AsyncResult.isSuccess(result)) return Effect.void;
      const cause = Cause.squash(result.cause);
      return Effect.fail(
        new ClientStoryStepError({
          message: `${label} failed: ${cause instanceof Error ? cause.message : String(cause)}`,
          cause,
        }),
      );
    }),
  );

export const Server = {
  host(id: string, extra?: Partial<Omit<FakeHostOptions, "environmentId">>): HostRef {
    return Host.define(id, { label: id, httpBaseUrl: loopbackOrigin(id), ...extra });
  },

  provider(
    instanceId: string,
    driver: string,
    overrides: Partial<ServerConfig["providers"][number]> = {},
  ): ServerConfig["providers"][number] {
    return {
      instanceId: ProviderInstanceId.make(instanceId),
      driver: ProviderDriverKind.make(driver),
      enabled: true,
      installed: true,
      version: "1.0.0",
      status: "ready",
      auth: { status: "authenticated" },
      checkedAt: "2026-04-10T00:00:00.000Z",
      models: [{ slug: "model-a", name: "Model A", isCustom: false, capabilities: null }],
      slashCommands: [],
      skills: [],
      ...overrides,
    };
  },

  usageInput(overrides: Partial<UsageSummaryInput> = {}): UsageSummaryInput {
    return {
      sinceDay: UsageDay.make("2026-09-01"),
      untilDay: UsageDay.make("2026-09-04"),
      timeZone: "UTC",
      ...overrides,
    };
  },

  cursorSource,
  usageSummary: makeUsageSummary,

  connect(
    host: HostRef,
    options?: ServerBootOptions & {
      readonly mountLiveConfig?: boolean;
      readonly seedCache?: Partial<ServerConfig>;
      readonly holdConfig?: boolean;
    },
  ): StoryStep {
    return doStep(`connect server atoms on ${host.environmentId}`, (state) =>
      Effect.gen(function* () {
        const h = state.host(host);
        const hold = options?.holdConfig === true;
        if (options?.seedCache !== undefined) {
          state.storage.serverConfigCache.set(
            host.environmentId,
            makeDefaultServerConfig(h.descriptor, options.seedCache),
          );
        }
        if (hold) {
          const gate = yield* Deferred.make<void>();
          hostCtx(state, host).configGate = gate;
          h.setDeferInitialConfig(gate);
        }
        yield* Client.registerBearer(host).run(state);
        if (!hold) yield* Client.awaitConnected(host, { minGeneration: 1 }).run(state);
        const { atoms, registry } = yield* bootAtomsImpl(state, options);
        if (hold || options?.mountLiveConfig !== false) {
          yield* mountLiveConfigImpl(registry, atoms, host.environmentId, !hold);
        }
      }),
    );
  },

  restart(host: HostRef, options?: ServerBootOptions): StoryStep {
    return doStep(`restart client runtime and reconnect ${host.environmentId}`, (state) =>
      Effect.gen(function* () {
        const story = storyStore.get(state);
        story.registry?.dispose();
        story.registry = null;
        story.atoms = null;
        yield* state.restart();
        yield* state.awaitState(
          host.environmentId,
          (s) => s.phase === "connected" && s.generation >= 1,
        );
        const { atoms, registry } = yield* bootAtomsImpl(state, options);
        yield* mountLiveConfigImpl(registry, atoms, host.environmentId, true);
      }),
    );
  },

  reconnect(host: HostRef, options?: { readonly awaitWelcomeReset?: boolean }): StoryStep {
    return doStep(`reconnect ${host.environmentId}`, (state) =>
      Effect.gen(function* () {
        const welcomeCleared =
          options?.awaitWelcomeReset === true
            ? yield* awaitAtom(
                booted(state).registry,
                booted(state).atoms.welcome({ environmentId: host.environmentId, input: {} }),
                AsyncResult.isInitial,
              ).pipe(Effect.forkChild)
            : undefined;
        yield* reconnectHost(state, host);
        if (welcomeCleared !== undefined) yield* Fiber.join(welcomeCleared);
      }),
    );
  },

  useFakePollingTimers(): StoryStep {
    return doStep("enable fake setTimeout polling timers", () => useFakePollingTimers());
  },

  advancePollingTimers(ms: number): StoryStep {
    return doStep(`advance polling timers by ${ms}ms`, () =>
      Effect.promise(() => vi.advanceTimersByTimeAsync(ms)),
    );
  },

  replyRpc<S extends Schema.Encoder<unknown>, Input = unknown>(
    host: HostRef,
    method: string,
    schema: S,
    reply: (ctx: { readonly input: Input; readonly count: number }) => S["Type"],
    options?: { readonly decodeInput?: (payload: unknown) => Input },
  ): StoryStep {
    const encode = Schema.encodeSync(schema);
    return doStep(`stub RPC ${method} on ${host.environmentId}`, (state) => {
      const log: Array<unknown> = [];
      hostCtx(state, host).rpcLogs.set(method, log);
      state.host(host).setRpcHandler(method, ({ socket, request }) =>
        Effect.sync(() => {
          const input = (
            options?.decodeInput ? options.decodeInput(request.payload) : request.payload
          ) as Input;
          log.push(input);
          socket.sendExitSuccess(request.id, encode(reply({ input, count: log.length })));
        }),
      );
    });
  },

  expectRpc(
    host: HostRef,
    expected:
      | Readonly<Record<string, number>>
      | { readonly method: string; readonly requests: ReadonlyArray<unknown> },
  ): StoryStep {
    return expectStep(`${host.environmentId} RPC calls`, (state) => {
      const { rpcLogs } = hostCtx(state, host);
      if (
        "method" in expected &&
        typeof expected.method === "string" &&
        "requests" in expected &&
        Array.isArray(expected.requests)
      ) {
        expect(rpcLogs.get(expected.method) ?? []).toEqual(expected.requests);
        return;
      }
      for (const [method, count] of Object.entries(expected)) {
        expect(rpcLogs.get(method)?.length ?? 0).toBe(count);
      }
    });
  },

  mountAtom<K extends ServerQueryKey>(
    host: HostRef,
    key: K,
    input?: ServerQueryInput<K>,
    options?: { readonly await?: boolean },
  ): StoryStep {
    return doStep(`mount ${key} on ${host.environmentId}`, (state) =>
      Effect.gen(function* () {
        const { atoms, registry } = booted(state);
        const atom = resolveQueryAtom(
          atoms,
          host.environmentId,
          key,
          (input ?? {}) as ServerQueryInput<K>,
        );
        let unmount: (() => void) | null = registry.mount(atom);
        const detach = () => {
          unmount?.();
          unmount = null;
        };
        yield* Effect.addFinalizer(() => Effect.sync(detach));
        hostCtx(state, host).mountedAtoms.set(key, {
          atom: atom as Atom.Atom<AsyncResult.AsyncResult<unknown, unknown>>,
          detach,
        });
        if (options?.await === true) {
          yield* STREAM_ATOM_KEYS.has(key)
            ? awaitStreamValue(registry, atom)
            : awaitAtomSuccess(registry, atom);
        }
      }),
    );
  },

  unmountAtom(host: HostRef, key: ServerQueryKey): StoryStep {
    return doStep(`unmount ${key} on ${host.environmentId}`, (state) => {
      const entry = hostCtx(state, host).mountedAtoms.get(key);
      entry?.detach();
      return Effect.promise(() => Promise.resolve().then(() => Promise.resolve()));
    });
  },

  expectAtom<K extends ServerQueryKey>(
    host: HostRef,
    key: K,
    options?: {
      readonly predicate?: (value: ServerQueryValue<K>) => boolean;
      readonly check?: (
        value: ServerQueryValue<K>,
        descriptor: ExecutionEnvironmentDescriptor,
      ) => void;
    },
  ): StoryStep {
    return expectStep(`${host.environmentId} atom ${key}`, (state) =>
      Effect.gen(function* () {
        const { atoms, registry } = booted(state);
        const mounted = hostCtx(state, host).mountedAtoms.get(key);
        const atom = (mounted?.atom ??
          resolveQueryAtom(atoms, host.environmentId, key, {} as ServerQueryInput<K>)) as Atom.Atom<
          AsyncResult.AsyncResult<ServerQueryValue<K>, unknown>
        >;
        const value = STREAM_ATOM_KEYS.has(key)
          ? yield* awaitStreamValue(registry, atom, options?.predicate)
          : yield* awaitAtomSuccess(registry, atom, options?.predicate);
        options?.check?.(value, state.host(host).descriptor);
        if (key === "welcome") {
          const lifecycle = hostCtx(state, host).lifecycle;
          if (lifecycle !== undefined) lifecycle.welcomeSnapshot = lifecycle.welcomeNotifications;
        }
      }),
    );
  },

  runCommand<K extends ServerCommandKey>(
    host: HostRef,
    key: K,
    input: ServerCommandInput<K>,
  ): StoryStep {
    return doStep(`run ${key} on ${host.environmentId}`, (state) => {
      const { atoms, registry } = booted(state);
      return runCommandImpl(
        key,
        registry,
        atoms[key] as Parameters<
          typeof runAtomCommand<
            { readonly environmentId: EnvironmentId; readonly input: ServerCommandInput<K> },
            unknown,
            unknown
          >
        >[1],
        { environmentId: host.environmentId, input },
      );
    });
  },

  bumpMcpGatewayRevision(host: HostRef): StoryStep {
    return doStep(`bump MCP gateway revision on ${host.environmentId}`, (state) => {
      bumpMcpGatewayRevision(booted(state).registry, host.environmentId);
    });
  },

  releaseConfig(host: HostRef): StoryStep {
    return doStep(`release initialConfig on ${host.environmentId}`, (state) =>
      Effect.gen(function* () {
        const ctx = hostCtx(state, host);
        state.host(host).setDeferInitialConfig(null);
        if (ctx.configGate != null) {
          yield* Deferred.succeed(ctx.configGate, undefined);
          ctx.configGate = null;
        }
        yield* state.awaitState(host.environmentId, (s) => s.phase === "connected");
      }),
    );
  },

  expectConfigProjection(
    host: HostRef,
    expected: { readonly source: "cache" | "live"; readonly keybindingsConfigPath?: string },
  ): StoryStep {
    return expectStep(`${host.environmentId} config projection is ${expected.source}`, (state) =>
      awaitStreamValue(
        booted(state).registry,
        booted(state).atoms.configProjection({ environmentId: host.environmentId, input: {} }),
        (v) => v.source === expected.source,
      ).pipe(
        Effect.map((p) => {
          if (expected.keybindingsConfigPath !== undefined) {
            expect(p.config.keybindingsConfigPath).toBe(expected.keybindingsConfigPath);
          }
        }),
      ),
    );
  },

  expectConfigCache(
    host: HostRef,
    expected: {
      readonly saves?: number;
      readonly keybindingsConfigPath?: string;
      readonly check?: (cached: ServerConfig | undefined) => void;
    },
  ): StoryStep {
    return expectStep(`${host.environmentId} config cache`, (state) => {
      if (expected.saves !== undefined) {
        expect(state.storage.counters.serverConfigSaves).toBe(expected.saves);
      }
      const cached = state.storage.serverConfigCache.get(host.environmentId);
      if (expected.keybindingsConfigPath !== undefined) {
        expect(cached?.keybindingsConfigPath).toBe(expected.keybindingsConfigPath);
      }
      expected.check?.(cached);
    });
  },

  expectSkillMentions(
    host: HostRef,
    expected: ReadonlyArray<{
      readonly instanceId: string;
      readonly skills: ReadonlyArray<string>;
    }>,
  ): StoryStep {
    const names = (
      mentions: ReadonlyArray<{
        readonly instanceId: string;
        readonly skills: ReadonlyArray<{ readonly name: string }>;
      }>,
    ) =>
      JSON.stringify(
        mentions.map((entry) => [entry.instanceId, entry.skills.map((skill) => skill.name)]),
      );
    const wanted = JSON.stringify(expected.map((entry) => [entry.instanceId, entry.skills]));
    return expectStep(`${host.environmentId} retained skill mentions`, (state) =>
      awaitAtom(
        booted(state).registry,
        booted(state).atoms.skillMentionsAtom(host.environmentId),
        (mentions) => names(mentions) === wanted,
      ),
    );
  },

  pushConfigSnapshot(host: HostRef, update: (current: ServerConfig) => ServerConfig): StoryStep {
    return doStep(`push ServerConfig snapshot on ${host.environmentId}`, (state) => {
      const h = state.host(host);
      h.serverConfig = update(h.serverConfig);
      h.pushServerConfig({ version: 1, type: "snapshot", config: h.serverConfig });
    });
  },

  pushSettings(
    host: HostRef,
    nextOrUpdate: ServerSettings | ((current: ServerSettings) => ServerSettings),
  ): StoryStep {
    return doStep(`push settingsUpdated on ${host.environmentId}`, (state) => {
      const { atoms, registry } = booted(state);
      const h = state.host(host);
      const next =
        typeof nextOrUpdate === "function" ? nextOrUpdate(h.serverConfig.settings) : nextOrUpdate;
      h.serverConfig = { ...h.serverConfig, settings: next };
      h.pushServerConfig({ version: 1, type: "settingsUpdated", payload: { settings: next } });
      return awaitAtom(
        registry,
        atoms.settingsValueAtom(host.environmentId),
        (current) => current !== null && sameServerSettings(current, next),
      ).pipe(Effect.asVoid);
    });
  },

  expectConfig(
    host: HostRef,
    label: string,
    check: (config: ServerConfig) => void,
    options?: { readonly awaitPredicate?: (config: ServerConfig) => boolean },
  ): StoryStep {
    return expectStep(`${host.environmentId} config: ${label}`, (state) =>
      awaitAtom(
        booted(state).registry,
        booted(state).atoms.configValueAtom(host.environmentId),
        (cfg) =>
          cfg !== null && (options?.awaitPredicate === undefined || options.awaitPredicate(cfg)),
      ).pipe(Effect.map((cfg) => check(cfg!))),
    );
  },

  mountLifecycle(host: HostRef): StoryStep {
    return doStep(`mount lifecycle stream atoms on ${host.environmentId}`, (state) =>
      Effect.gen(function* () {
        const { atoms, registry } = booted(state);
        const stream = yield* recordRpcStream<ServerLifecycleStreamEventType>(
          state.host(host),
          WS_METHODS.subscribeServerLifecycle,
          { encode: encodeLifecycleEvent },
        );
        const lifecycle = { stream, welcomeNotifications: 0, welcomeSnapshot: 0 };
        hostCtx(state, host).lifecycle = lifecycle;
        const target = { environmentId: host.environmentId, input: {} };
        const welcomeAtom = atoms.welcome(target);
        yield* AtomRegistry.mount(registry, welcomeAtom);
        yield* AtomRegistry.mount(registry, atoms.legacyThreadMigration(target));
        const unwatch = registry.subscribe(welcomeAtom, () => {
          lifecycle.welcomeNotifications += 1;
        });
        yield* Effect.addFinalizer(() => Effect.sync(unwatch));
      }),
    );
  },

  awaitLifecycleSub(host: HostRef, subNumber: number): StoryStep {
    return expectStep(`${host.environmentId} lifecycle subscription #${subNumber}`, (state) =>
      Effect.gen(function* () {
        const { stream } = hostCtx(state, host).lifecycle!;
        while (stream.all.length < subNumber) yield* stream.take();
        expect(stream.all.length).toBe(subNumber);
      }),
    );
  },

  pushLifecycleEvent(
    host: HostRef,
    subNumber: number,
    build: (descriptor: ExecutionEnvironmentDescriptor) => ServerLifecycleStreamEventType,
  ): StoryStep {
    return doStep(`push lifecycle event on ${host.environmentId} sub #${subNumber}`, (state) => {
      hostCtx(state, host).lifecycle!.stream.all[subNumber - 1]!.send(
        build(state.host(host).descriptor),
      );
    });
  },

  expectLifecycleQuiet(host: HostRef, expected: { readonly subscribeCalls: number }): StoryStep {
    return expectStep(`${host.environmentId} welcome quiet and subscribeCalls`, (state) => {
      const lifecycle = hostCtx(state, host).lifecycle!;
      expect(lifecycle.welcomeNotifications).toBe(lifecycle.welcomeSnapshot);
      expect(lifecycle.stream.all.length).toBe(expected.subscribeCalls);
    });
  },

  mountUsageSummary(
    host: HostRef,
    input: UsageSummaryInput,
    options: {
      readonly respond?: (input: UsageSummaryInput, requestIndex: number) => UsageSummary;
      readonly interruptFirst?: boolean;
      readonly gateFirst?: boolean;
      readonly failAwaitRefresh?: boolean;
      readonly refreshingSource?: boolean | "always";
    } = {},
  ): StoryStep {
    const encodeReadError = Schema.encodeSync(UsageReadError);
    return doStep(`configure and mount usageSummary on ${host.environmentId}`, (state) =>
      Effect.gen(function* () {
        const { atoms, registry } = booted(state);
        const h = state.host(host);
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        const interruptedObserved = yield* Deferred.make<void>();
        const requests: Array<UsageSummaryInput> = [];
        const queryAtom = atoms.usageSummary({ environmentId: host.environmentId, input });

        h.setRpcHandler(WS_METHODS.serverGetUsageSummary, ({ socket, request, interrupted }) =>
          Effect.gen(function* () {
            const req = decodeUsageSummaryInput(request.payload);
            requests.push(req);
            const index = requests.length;

            if (options.interruptFirst === true && index === 1) {
              yield* Deferred.succeed(started, undefined);
              yield* Deferred.await(interrupted).pipe(
                Effect.ensuring(Deferred.succeed(interruptedObserved, undefined)),
              );
              return;
            }
            if (options.gateFirst === true && index === 1) {
              yield* Deferred.succeed(started, undefined);
              yield* Deferred.await(release);
            }
            if (options.failAwaitRefresh === true && req.awaitRefresh === true) {
              return socket.sendExitFail(
                request.id,
                encodeReadError(
                  new UsageReadError({ reason: "scanFailed", detail: "Cursor is down" }),
                ),
              );
            }
            if (options.respond !== undefined) {
              return socket.sendExitSuccess(
                request.id,
                encodeUsageSummary(options.respond(req, index)),
              );
            }
            const price =
              h.serverConfig.settings.usagePriceOverrides["custom-model"]
                ?.inputCostPerMillionTokens ?? 0;
            const sources =
              options.refreshingSource !== undefined && options.refreshingSource !== false
                ? [
                    {
                      ...cursorSource(
                        options.refreshingSource === "always" || req.awaitRefresh !== true,
                      ),
                      ...(req.provisional === true ? { scannedFiles: 0 } : {}),
                    },
                  ]
                : [];
            socket.sendExitSuccess(
              request.id,
              encodeUsageSummary(makeUsageSummary(req, price, { sources })),
            );
          }),
        );

        const unmount = registry.mount(queryAtom);
        yield* Effect.addFinalizer(() => Effect.sync(() => hostCtx(state, host).usage?.unmount()));
        hostCtx(state, host).usage = {
          requests,
          input,
          queryAtom,
          unmount,
          started,
          release,
          interruptedObserved,
          requestCountSnapshot: 0,
          queryCacheSizeSnapshot: state.storage.queryCache.size,
        };
      }),
    );
  },

  /** With `manual`, runs the Usage tab's Refresh; without, an automatic refetch. */
  refreshUsageSummary(host: HostRef, options?: { readonly manual?: boolean }): StoryStep {
    return doStep(`refresh usageSummary on ${host.environmentId}`, (state) =>
      Effect.gen(function* () {
        const { atoms, registry } = booted(state);
        const usage = hostCtx(state, host).usage!;
        usage.requestCountSnapshot = usage.requests.length;
        if (options?.manual !== true) {
          registry.refresh(usage.queryAtom);
          return;
        }
        yield* Effect.promise(() =>
          refreshUsage({
            registry,
            server: atoms,
            presentations: connectedPresentations,
            environmentIds: [host.environmentId],
            input: usage.input,
          }),
        );
      }),
    );
  },

  awaitUsageRequestStarted(
    host: HostRef,
    checkRequests?: (requests: ReadonlyArray<UsageSummaryInput>) => void,
  ): StoryStep {
    return doStep(`await usage RPC started on ${host.environmentId}`, (state) => {
      const usage = hostCtx(state, host).usage!;
      return Deferred.await(usage.started).pipe(Effect.map(() => checkRequests?.(usage.requests)));
    });
  },

  releaseUsageRequest(host: HostRef): StoryStep {
    return doStep(`release gated usage RPC on ${host.environmentId}`, (state) =>
      Deferred.succeed(hostCtx(state, host).usage!.release, undefined).pipe(Effect.asVoid),
    );
  },

  awaitUsageInterrupted(
    host: HostRef,
    options?: { readonly expectedRequests?: number },
  ): StoryStep {
    return expectStep(`usage RPC interrupted on ${host.environmentId}`, (state) => {
      const usage = hostCtx(state, host).usage!;
      return Deferred.await(usage.interruptedObserved).pipe(
        Effect.map(() => {
          if (options?.expectedRequests !== undefined) {
            expect(usage.requests.length).toBe(options.expectedRequests);
          }
        }),
      );
    });
  },

  expectUsageSummary(
    host: HostRef,
    label: string,
    check: (
      summary: UsageSummary,
      helpers: {
        readonly requests: ReadonlyArray<UsageSummaryInput>;
        readonly newRequests: ReadonlyArray<UsageSummaryInput>;
        readonly queryCacheDelta: number;
        readonly isSuccess: boolean;
      },
    ) => void,
    options?: {
      readonly awaitCached?: boolean;
      readonly awaitMinRequests?: number;
      readonly awaitAdditionalRequests?: number;
      readonly awaitPredicate?: (summary: UsageSummary) => boolean;
      readonly yieldAfter?: boolean;
    },
  ): StoryStep {
    return expectStep(`${host.environmentId} usage summary: ${label}`, (state) =>
      Effect.gen(function* () {
        const { registry } = booted(state);
        const usage = hostCtx(state, host).usage!;
        const minReqs =
          options?.awaitMinRequests ??
          (options?.awaitAdditionalRequests === undefined
            ? undefined
            : usage.requestCountSnapshot + options.awaitAdditionalRequests);
        const summary =
          options?.awaitCached === true
            ? yield* awaitStreamValue(registry, usage.queryAtom)
            : yield* awaitAtomSuccess(
                registry,
                usage.queryAtom,
                (v) =>
                  (minReqs === undefined || usage.requests.length >= minReqs) &&
                  (options?.awaitPredicate === undefined || options.awaitPredicate(v)),
              );
        if (options?.yieldAfter === true) yield* Effect.yieldNow;
        check(summary, {
          requests: usage.requests,
          newRequests: usage.requests.slice(usage.requestCountSnapshot),
          queryCacheDelta: state.storage.queryCache.size - usage.queryCacheSizeSnapshot,
          isSuccess: AsyncResult.isSuccess(registry.get(usage.queryAtom)),
        });
      }),
    );
  },
};
