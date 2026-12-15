import {
  type AccountKind,
  type AccountRecord,
  accountDriverKind,
  accountInstanceId,
  ANY_ACCOUNT_DRIVERS,
  isAccountApiKeyKind,
  isQualifiedDriver,
  ProviderDriverKind,
  ProviderInstanceId,
  providerInstanceConfigEnabledFlag,
  resolveProviderInstanceEnabled,
  type ProviderInstanceConfig,
  type ProviderInstanceConfigMap,
  ServerSettings,
} from "@noli/contracts";
import * as NodeUtil from "node:util";

import * as HostProcess from "@noli/shared/HostProcess";
import type * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import type * as SqlClient from "effect/sql/SqlClient";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ManagedProviders from "../policy/managedProviders.ts";
import * as Settings from "../serverSettings.ts";
import * as SecretResolver from "../secrets/SecretResolver.ts";
import { BUILT_IN_DRIVERS, type BuiltInDriversEnv } from "./builtInDrivers.ts";
import * as ProviderInstanceRegistry from "./ProviderInstanceRegistry.ts";
import * as ProviderInstanceRegistryMutator from "./ProviderInstanceRegistryMutator.ts";
import * as ProviderOrchestrationAdapterInfrastructure from "./ProviderOrchestrationAdapterInfrastructure.ts";
import { TEST_DRIVERS, testDriversEnabled, type TestDriversEnv } from "./testDrivers.ts";
import { DEV_REPLAY_INSTANCE_ID as DEV_REPLAY_ACP_INSTANCE_ID } from "@noli/provider-acp/server/adapter";
import type * as AcpRegistrySupport from "@noli/provider-acp-registry/server/AcpRegistrySupport";
import { acpRegistryCatalogLayer } from "./qualifiedDrivers.ts";
import * as ProviderHostLive from "./ProviderHostLive.ts";
import type * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import type * as BackgroundPolicy from "../background/BackgroundPolicy.ts";
import * as ServerConfig from "../config.ts";
import type * as PortScanner from "../preview/PortScanner.ts";

type ProviderInstanceRegistryHydrationEnv =
  | Exclude<
      BuiltInDriversEnv | TestDriversEnv,
      | ProviderOrchestrationAdapterInfrastructure.ProviderOrchestrationAdapterInfrastructure
      | AcpRegistrySupport.AcpRegistryCatalog
      | ProviderHost.ProviderHost
    >
  | Settings.ServerSettingsService
  | AccountStore.AccountStore
  | BackgroundPolicy.BackgroundPolicy
  | ServerConfig.ServerConfig
  | Path.Path
  | FileSystem.FileSystem
  // Secret provider reads.
  | SecureRandom.SecureRandom
  // The Claude runner counts its CLIs as running agents for port discovery.
  | PortScanner.PortDiscovery
  // Adapter ids read which subagent threads predate short ids.
  | SqlClient.SqlClient;

/** Harnesses whose accounts each pin an endpoint of their own, so none is "any account". */
const PINNED_ACCOUNT_DRIVERS = ["opencode"];

const HARNESS_DRIVERS = new Set<string>([...ANY_ACCOUNT_DRIVERS, ...PINNED_ACCOUNT_DRIVERS]);

/**
 * Accounts that hold a provider instance: one waiting for its sign-in signs in through it. An
 * API-key account cannot sign in; it waits only on a machine its key has not reached, where an
 * instance would run on whatever sign-in the harness's shared home holds.
 */
const accountHasInstance = (account: AccountRecord) =>
  account.state === "ready" ||
  (account.state === "needs_sign_in" && !isAccountApiKeyKind(account.kind));

/**
 * Driver options an account's kind fixes. An API-key account runs the driver's API-key method; the
 * driver reads the key from the account's vault entry, so it is never in settings.
 */
const ACCOUNT_KIND_CONFIG: Partial<Record<AccountKind, Record<string, unknown>>> = {
  "antigravity-api-key": { authMethod: "gemini-api-key" },
};

/**
 * Harness instances come only from accounts, one per account, under an id derived from the
 * account's. A settings entry under that id still carries the instance's driver options; every
 * other settings entry, such as a local ACP agent, stands on its own.
 */
export const deriveProviderInstanceConfigMap = (
  settings: ServerSettings,
  accounts: ReadonlyArray<AccountRecord>,
  // An unqualified harness's accounts hold no instance until a qualification run names it.
  qualified: (driver: ProviderDriverKind) => boolean = isQualifiedDriver,
): ProviderInstanceConfigMap => {
  const merged: Record<string, ProviderInstanceConfig> = Object.fromEntries(
    Object.entries(settings.providerInstances).filter(
      ([, instance]) => !HARNESS_DRIVERS.has(instance.driver),
    ),
  );

  for (const account of accounts) {
    const driver = accountDriverKind(account.kind);
    if (driver === undefined || !qualified(driver) || !accountHasInstance(account)) continue;
    // An endpoint account's driver reads its endpoint from the instance's options.
    if (account.kind === "opencode-api-key" && account.endpoint === undefined) continue;
    const instanceId = accountInstanceId(account.id);
    const stored = settings.providerInstances[instanceId];
    const options = stored?.driver === driver ? stored : undefined;
    const kindConfig =
      account.kind === "opencode-api-key"
        ? { endpoint: account.endpoint }
        : ACCOUNT_KIND_CONFIG[account.kind];
    const reenabled =
      account.enabled && providerInstanceConfigEnabledFlag(options?.config) === false;
    merged[instanceId] = {
      ...options,
      driver,
      displayName: account.label,
      enabled: account.enabled,
      ...(kindConfig !== undefined || reenabled
        ? {
            config: {
              ...(options?.config as Record<string, unknown> | undefined),
              ...kindConfig,
              ...(reenabled ? { enabled: true } : {}),
            },
          }
        : {}),
    };
  }

  // Probe project-enabled instances even if disabled machine-wide; project threads can still route to them.
  for (const overrides of Object.values(settings.projectSettingsOverrides)) {
    for (const [rawInstanceId, projectOverride] of Object.entries(
      overrides?.providerInstances ?? {},
    )) {
      if (projectOverride.enabled !== true) continue;
      const instanceId = rawInstanceId as ProviderInstanceId;
      const existing = merged[instanceId];
      if (existing === undefined || resolveProviderInstanceEnabled(existing)) continue;
      merged[instanceId] = {
        ...existing,
        enabled: true,
        ...(providerInstanceConfigEnabledFlag(existing.config) === false
          ? { config: { ...(existing.config as Record<string, unknown>), enabled: true } }
          : {}),
      };
    }
  }

  return merged as ProviderInstanceConfigMap;
};

const DEV_REPLAY_INSTANCE_ID = ProviderInstanceId.make(DEV_REPLAY_ACP_INSTANCE_ID);

/**
 * Dev servers run from source keep a free ACP agent that replays recorded turns, so UI checks
 * need no paid model. Bundled servers, such as desktop dev, have no agent script and skip it.
 */
const seedDevReplayInstance = Effect.fn("ProviderInstanceRegistryHydration.seedDevReplayInstance")(
  function* () {
    const config = yield* ServerConfig.ServerConfig;
    if (config.devUrl === undefined) return;
    const path = yield* Path.Path;
    const agentPath = yield* path.fromFileUrl(
      new URL("../../scripts/dev-replay-agent.ts", import.meta.url),
    );
    if (!(yield* (yield* FileSystem.FileSystem).exists(agentPath))) return;
    const commandPath = yield* HostProcess.ExecutablePath;
    const serverSettings = yield* Settings.ServerSettingsService;
    const existing = (yield* serverSettings.getSettings).providerInstances[DEV_REPLAY_INSTANCE_ID];
    const existingConfig = existing?.config as Record<string, unknown> | undefined;
    // Rewritten only when stale: the node and checkout paths can move.
    if (
      existing?.driver === "localAcp" &&
      existingConfig?.commandPath === commandPath &&
      (existingConfig.commandArgs as ReadonlyArray<unknown> | undefined)?.[0] === agentPath
    ) {
      return;
    }
    // Keeps user edits, such as turning the provider off, but not the config of an older driver.
    const instance: ProviderInstanceConfig = {
      displayName: "Replay (dev)",
      ...existing,
      driver: ProviderDriverKind.make("localAcp"),
      config: { commandPath, commandArgs: [agentPath] },
    };
    yield* serverSettings.updateProviderInstance({
      operation: "upsert",
      instanceId: DEV_REPLAY_INSTANCE_ID,
      instance,
    });
  },
);

// A label is display-only, so only kind and config can change what a vault returns.
const vaultConfigs = (settings: ServerSettings) =>
  Object.entries(settings.secretProviders).map(([id, { kind, config }]) => [id, kind, config]);

// A host built earlier (for the ACP registry) lacks PortDiscovery; build this one fresh.
const providerHostLayer = Layer.fresh(ProviderHostLive.layer);

export const layerSettingsWatcher = (
  settingsChanges: Stream.Stream<ServerSettings>,
  // The settings the registry was built from: a change queued during startup differs from these.
  initialSettings: ServerSettings | undefined,
) =>
  Layer.effectDiscard(
    Effect.gen(function* () {
      const mutator = yield* ProviderInstanceRegistryMutator.ProviderInstanceRegistryMutator;
      const serverSettings = yield* Settings.ServerSettingsService;
      const accountStore = yield* AccountStore.AccountStore;
      let secretProviders = initialSettings && vaultConfigs(initialSettings);
      // The account stream opens with the current list, so an account saved during startup counts.
      yield* Stream.merge(settingsChanges, accountStore.changes).pipe(
        Stream.runForEach(() =>
          // The subscription predates the seed read, so a queued change can be
          // older than the seed. A failed current read must leave the registry intact.
          serverSettings.getSettings.pipe(
            Effect.flatMap((current) =>
              Effect.gen(function* () {
                yield* mutator.reconcile(
                  deriveProviderInstanceConfigMap(current, yield* accountStore.list),
                );
                // Reconcile leaves instances parked on an unreadable secret alone,
                // and a corrected secret provider is what can make them readable.
                const next = vaultConfigs(current);
                if (!NodeUtil.isDeepStrictEqual(secretProviders, next)) {
                  secretProviders = next;
                  yield* mutator.reloadSecrets();
                }
              }),
            ),
            Effect.catchCause((cause) =>
              Effect.logError("ProviderInstanceRegistry reconcile failed", cause),
            ),
          ),
        ),
        Effect.forkScoped,
      );
    }),
  );

export const layer: Layer.Layer<
  | ProviderInstanceRegistry.ProviderInstanceRegistry
  | ProviderInstanceRegistryMutator.ProviderInstanceRegistryMutator,
  never,
  ProviderInstanceRegistryHydrationEnv
> = Layer.unwrap(
  Effect.gen(function* () {
    const serverSettings = yield* Settings.ServerSettingsService;
    const accountStore = yield* AccountStore.AccountStore;
    yield* seedDevReplayInstance().pipe(
      Effect.catchCause((cause) => Effect.logWarning("Dev replay agent unavailable", cause)),
    );
    // Subscribe before the seed read so saves during registry construction are queued.
    const settingsChanges = yield* serverSettings.subscribeChanges;
    const initialSettings: ServerSettings | undefined = yield* serverSettings.getSettings.pipe(
      Effect.orElseSucceed(() => undefined),
    );
    const initialConfigMap =
      initialSettings === undefined
        ? ({} as ProviderInstanceConfigMap)
        : deriveProviderInstanceConfigMap(initialSettings, yield* accountStore.list);

    // Drivers launch from the host environment, minus launch overrides a policy ignores.
    const hostEnvironment = ManagedProviders.providerHostEnvironment(
      serverSettings.managedPolicy,
      yield* HostProcess.Environment,
    );
    // Instances of drivers the policy leaves out stay listed, as unavailable, so their threads
    // explain why instead of losing their provider.
    const layerMutable = ProviderInstanceRegistry.layer({
      drivers: (yield* testDriversEnabled)
        ? [...BUILT_IN_DRIVERS, ...TEST_DRIVERS]
        : BUILT_IN_DRIVERS,
      configMap: initialConfigMap,
      blockedReason: (driver) =>
        ManagedProviders.disallowedDriverReason(serverSettings.managedPolicy, driver),
    }).pipe(
      Layer.provide(ProviderOrchestrationAdapterInfrastructure.layer),
      Layer.provide(acpRegistryCatalogLayer),
      Layer.provide(providerHostLayer),
      Layer.provide(Layer.succeed(HostProcess.Environment, hostEnvironment)),
      Layer.provide(SecretResolver.layer),
    );

    return layerSettingsWatcher(settingsChanges, initialSettings).pipe(
      Layer.provideMerge(layerMutable),
    );
  }),
) as Layer.Layer<
  | ProviderInstanceRegistry.ProviderInstanceRegistry
  | ProviderInstanceRegistryMutator.ProviderInstanceRegistryMutator,
  never,
  ProviderInstanceRegistryHydrationEnv
>;
