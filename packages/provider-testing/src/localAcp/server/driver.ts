import {
  ProviderDriverKind,
  type AcpOperationError,
  type AcpProbeModel,
  type CustomModelSetting,
  type ServerProvider,
  type ServerProviderModel,
} from "@t3tools/contracts";
import * as HostProcess from "@t3tools/shared/HostProcess";
import { createModelCapabilities } from "@t3tools/shared/model";
import * as Clock from "effect/Clock";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as PubSub from "effect/PubSub";
import * as Ref from "effect/Ref";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import * as ProviderHost from "@t3tools/provider-core/server/ProviderHost";
import { ProviderDriverError } from "@t3tools/provider-core/server/errors";
import { makeManagedServerProvider } from "@t3tools/provider-core/server/managedProvider";
import { mergeProviderInstanceEnvironment } from "@t3tools/provider-core/server/instanceEnvironment";
import {
  defaultProviderContinuationIdentity,
  type ProviderDriver,
  type ProviderInstance,
} from "@t3tools/provider-core/server/driver";
import {
  providerModelsFromSettings,
  providerProbeEnvironment,
} from "@t3tools/provider-core/server/snapshotProbe";
import { makeManualOnlyProviderMaintenanceCapabilities } from "@t3tools/provider-core/server/maintenanceResolver";
import {
  haveProviderSnapshotSettingsChanged,
  makeProviderSnapshotSettingsSource,
  type ProviderSnapshotSettings,
} from "@t3tools/provider-core/server/snapshotSettings";

import { LocalAcpSettings } from "../settings.ts";
import { createLocalAcpAdapterV2, type LocalAcpAdapterV2DriverEnv } from "./adapter.ts";
import { makeLocalAcpAuth } from "./auth.ts";
import { inspectLocalAcp, type LocalAcpInspection } from "./launch.ts";
import {
  deleteLocalAcpSession,
  disableLocalAcpProvider,
  listLocalAcpProviders,
  listLocalAcpSessions,
  logoutLocalAcp,
  probeLocalAcpConfiguration,
  setLocalAcpProvider,
  type LocalAcpAvailableCommands,
  type LocalAcpConfigurationProbeResult,
  type LocalAcpLiveConfiguration,
} from "./probe.ts";
import { makeLocalAcpSessionPages } from "./sessionPages.ts";
import { makeLocalAcpTextGeneration } from "./textGeneration.ts";

const DRIVER_KIND = ProviderDriverKind.make("localAcp");
const decodeSettings = Schema.decodeSync(LocalAcpSettings);
// Reuse a probe that found a catalog; one with at most a placeholder model is retried sooner.
const PROBE_SUCCESS_TTL_MS = 15 * 60 * 1_000;
const PROBE_PROVISIONAL_TTL_MS = 30 * 1_000;
const EMPTY_CAPABILITIES = createModelCapabilities({ optionDescriptors: [] });
const MAINTENANCE = makeManualOnlyProviderMaintenanceCapabilities({
  provider: DRIVER_KIND,
  packageName: null,
});

function probeTtlMs(provider: ServerProvider): number {
  const discoveredModels = provider.models.filter((model) => !model.isCustom);
  return discoveredModels.length <= 1 ? PROBE_PROVISIONAL_TTL_MS : PROBE_SUCCESS_TTL_MS;
}

function modelsFromDiscovery(
  discovery:
    | Pick<
        LocalAcpLiveConfiguration,
        "models" | "currentModelId" | "configOptions" | "modelOptionIds"
      >
    | undefined,
  customModels: ReadonlyArray<CustomModelSetting>,
  previousModels: ReadonlyArray<ServerProviderModel> = [],
): ReadonlyArray<ServerProviderModel> {
  const discovered = discovery?.models ?? [];
  const capabilities =
    discovery === undefined || discovery.configOptions.length === 0
      ? EMPTY_CAPABILITIES
      : createModelCapabilities({ optionDescriptors: discovery.configOptions });
  // Model-specific options describe only the session's current model; other
  // models keep the shared ones plus what an earlier session reported for them.
  const modelOptionIds = new Set(discovery?.modelOptionIds ?? []);
  const shared = (discovery?.configOptions ?? []).filter(
    (descriptor) => !modelOptionIds.has(descriptor.id),
  );
  const sharedIds = new Set(shared.map((descriptor) => descriptor.id));
  const capabilitiesFor = ({ id: slug, reasoningEffort }: AcpProbeModel) => {
    if (slug === discovery?.currentModelId) return capabilities;
    // The levels a model advertises replace the ones an earlier session reported.
    const own = (
      previousModels.find((model) => model.slug === slug)?.capabilities?.optionDescriptors ?? []
    ).filter(
      (descriptor) =>
        !sharedIds.has(descriptor.id) &&
        (reasoningEffort === undefined ||
          descriptor.type !== "select" ||
          descriptor.role !== "reasoning"),
    );
    const optionDescriptors = [...shared, ...own, ...(reasoningEffort ? [reasoningEffort] : [])];
    return optionDescriptors.length === 0
      ? EMPTY_CAPABILITIES
      : createModelCapabilities({ optionDescriptors });
  };
  const builtInModels: ReadonlyArray<ServerProviderModel> =
    discovered.length === 0
      ? [{ slug: "default", name: "Default", isCustom: false, isDefault: true, capabilities }]
      : discovered.map((model) => ({
          slug: model.id,
          name: model.name,
          isCustom: false,
          ...(model.id === discovery?.currentModelId ? { isDefault: true } : {}),
          capabilities: capabilitiesFor(model),
        }));
  return providerModelsFromSettings(builtInModels, customModels, capabilities);
}

interface SnapshotIdentity {
  readonly instanceId: ProviderInstance["instanceId"];
  readonly displayName: string | undefined;
  readonly accentColor: string | undefined;
  readonly continuationKey: string;
}

type SnapshotInspection =
  | LocalAcpInspection
  | { readonly status: "failed"; readonly message: string };

function readiness(
  inspection: SnapshotInspection,
): Pick<ServerProvider, "installed" | "status"> & { readonly message?: string } {
  switch (inspection.status) {
    case "ready":
      return { installed: true, status: "ready" };
    case "unconfigured":
      return {
        installed: false,
        status: "warning",
        message: "Configure a local ACP executable before starting a thread.",
      };
    case "missing_runner":
      return {
        installed: false,
        status: "error",
        message: "Local ACP executable is not available on this environment's PATH.",
      };
    case "failed":
      return { installed: false, status: "error", message: inspection.message };
  }
}

function initialSnapshot(
  input: SnapshotIdentity & { readonly settings: LocalAcpSettings; readonly checkedAt: string },
): ServerProvider {
  return {
    instanceId: input.instanceId,
    driver: DRIVER_KIND,
    ...(input.displayName ? { displayName: input.displayName } : {}),
    ...(input.accentColor ? { accentColor: input.accentColor } : {}),
    continuation: { groupKey: input.continuationKey },
    enabled: input.settings.enabled,
    installed: false,
    version: null,
    status: input.settings.enabled ? "warning" : "disabled",
    auth: { status: "unknown", canLogout: false },
    checkedAt: input.checkedAt,
    setup: { canInstall: false, canAuthenticate: false },
    message: input.settings.enabled
      ? "Checking local ACP agent readiness..."
      : "Local ACP is disabled in T3 Code settings.",
    models: modelsFromDiscovery(undefined, input.settings.customModels),
    slashCommands: [],
    skills: [],
  };
}

/** The snapshot an inspection and, when the agent started, its probe describe. */
export function buildLocalAcpSnapshot(
  input: SnapshotIdentity & {
    readonly settings: LocalAcpSettings;
    readonly checkedAt: string;
    readonly inspection: SnapshotInspection;
    readonly probe?: LocalAcpConfigurationProbeResult;
    readonly probeError?: AcpOperationError;
  },
): ServerProvider {
  if (!input.settings.enabled) return initialSnapshot(input);
  const ready = readiness(input.inspection);
  const advertisedAuthMethod =
    input.probeError?.reason === "authentication_failed"
      ? (input.probeError.authMethods?.find(
          (method) => method.id === input.settings.authMethodId,
        ) ?? input.probeError.authMethods?.[0])
      : undefined;
  const authenticationMessage = advertisedAuthMethod
    ? advertisedAuthMethod.type === "env_var" && (advertisedAuthMethod.envVarNames?.length ?? 0) > 0
      ? `Set ${advertisedAuthMethod.envVarNames!.join(", ")} under this instance's environment variables in provider settings. T3 Code will detect it on the next provider refresh.`
      : `Sign in in provider settings using "${advertisedAuthMethod.name}".`
    : undefined;
  const message = input.probeError
    ? (authenticationMessage ?? input.probeError.message)
    : ready.message;
  const { message: _checking, ...base } = initialSnapshot(input);
  return {
    ...base,
    installed: ready.installed,
    version: input.probe?.probe.agentVersion ?? null,
    // Failed discovery is a warning: an installed agent may still run real turns.
    status: input.probeError ? "warning" : ready.status,
    auth: input.probe
      ? // Discovery sessions and an empty auth-method list do not prove sign-in.
        { status: "unknown", canLogout: input.probe.probe.sessionManagement.canLogout }
      : input.probeError?.reason === "authentication_failed"
        ? {
            status: "unauthenticated",
            canLogout: false,
            ...(advertisedAuthMethod
              ? { type: advertisedAuthMethod.type, label: advertisedAuthMethod.name }
              : {}),
          }
        : { status: "unknown", canLogout: false },
    setup: {
      canInstall: false,
      canAuthenticate:
        ready.installed &&
        (input.probe
          ? input.probe.probe.authMethods.length > 0
          : (input.probeError?.authMethods?.length ?? 0) > 0),
    },
    ...(message === undefined ? {} : { message }),
    models: modelsFromDiscovery(input.probe?.probe, input.settings.customModels),
    ...(input.probe === undefined
      ? {}
      : {
          nativeSessions: {
            canList: input.probe.probe.sessionManagement.canList,
            canLoad: input.probe.probe.sessionManagement.canLoad,
            canResume: input.probe.probe.sessionManagement.canResume,
            canDelete: input.probe.probe.sessionManagement.canDelete,
          },
          configurableProviders: input.probe.probe.sessionManagement.canConfigureProviders,
        }),
    slashCommands: input.probe?.slashCommands ?? [],
    skills: input.probe?.skills ?? [],
  };
}

function withDefaultModel(
  models: ReadonlyArray<ServerProviderModel>,
  currentModelId: string | null,
): ReadonlyArray<ServerProviderModel> {
  if (currentModelId === null) return models;
  let changed = false;
  const next = models.map((model) => {
    if (model.isCustom) return model;
    const isDefault = model.slug === currentModelId;
    if ((model.isDefault ?? false) === isDefault) return model;
    changed = true;
    const { isDefault: _previous, ...rest } = model;
    return isDefault ? { ...rest, isDefault: true } : rest;
  });
  return changed ? next : models;
}

/** Overlays what a live session reported on the probed snapshot. */
export function applyLocalAcpLiveConfiguration(
  provider: ServerProvider,
  configuration: LocalAcpLiveConfiguration,
  customModels: ReadonlyArray<CustomModelSetting>,
): ServerProvider {
  const { message: _staleProbeMessage, ...snapshot } = provider;
  // session/load may omit models; keep the probed list and apply any live option descriptors to it.
  const probedModels = provider.models.filter((model) => !model.isCustom);
  // A cold-start session can report one placeholder model before its catalog settles, while the
  // probe may already have observed the full catalog. A single model enumerated by an explicit
  // select is not that fallback but the agent's deliberate statement, so it wins.
  const liveCatalogIsProvisional =
    configuration.models.length === 1 &&
    !configuration.modelsFromModelSelect &&
    probedModels.length > 1;
  const useLiveCatalog =
    configuration.models.length > 1 ||
    (configuration.models.length === 1 && !liveCatalogIsProvisional);
  const selectedProbedModelId =
    configuration.currentModelId !== null &&
    probedModels.some((model) => model.slug === configuration.currentModelId)
      ? configuration.currentModelId
      : (probedModels.find((model) => model.isDefault)?.slug ?? null);
  const discovery = useLiveCatalog
    ? configuration
    : {
        ...configuration,
        models: probedModels.map((model) => ({
          id: model.slug,
          name: model.name,
          description: null,
        })),
        currentModelId: selectedProbedModelId,
      };
  return {
    ...snapshot,
    status: provider.enabled ? "ready" : provider.status,
    models:
      !useLiveCatalog && configuration.configOptions.length === 0
        ? withDefaultModel(provider.models, selectedProbedModelId)
        : modelsFromDiscovery(discovery, customModels, probedModels),
  };
}

export type LocalAcpDriverEnv = LocalAcpAdapterV2DriverEnv | ProviderHost.ProviderHost;

export const LocalAcpDriver: ProviderDriver<LocalAcpSettings, LocalAcpDriverEnv> = {
  driverKind: DRIVER_KIND,
  metadata: {
    displayName: "Local ACP (test)",
    snapshotOmitsDisplayName: true,
    supportsMultipleInstances: true,
    hasDefaultInstance: false,
  },
  configSchema: LocalAcpSettings,
  defaultConfig: () => decodeSettings({}),
  create: Effect.fn("LocalAcpDriver.create")(function* ({
    instanceId,
    displayName,
    accentColor,
    environment,
    enabled,
    config,
  }) {
    const random = yield* SecureRandom.SecureRandom;
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
    const path = yield* Path.Path;
    const host = yield* ProviderHost.ProviderHost;
    const continuationIdentity = defaultProviderContinuationIdentity({
      driverKind: DRIVER_KIND,
      instanceId,
    });
    const identity = {
      instanceId,
      displayName,
      accentColor,
      continuationKey: continuationIdentity.continuationKey,
    };
    const settings = { ...config, enabled } satisfies LocalAcpSettings;
    const processEnvironment = yield* mergeProviderInstanceEnvironment(
      environment,
      yield* HostProcess.Environment,
    );
    const operationInput = { instanceId, settings, environment: processEnvironment };
    const provideOperationServices = <A, E>(
      effect: Effect.Effect<
        A,
        E,
        ChildProcessSpawner.ChildProcessSpawner | SecureRandom.SecureRandom | Path.Path
      >,
    ): Effect.Effect<A, E> =>
      effect.pipe(
        Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
        Effect.provideService(SecureRandom.SecureRandom, random),
        Effect.provideService(Path.Path, path),
      );

    // What this instance's sessions last reported. A fresh probe drops a configuration no
    // session has updated since it started, so the newer catalog wins.
    const liveCommands = yield* Ref.make(Option.none<LocalAcpAvailableCommands>());
    const liveConfiguration = yield* Ref.make(Option.none<LocalAcpLiveConfiguration>());
    const liveRevision = yield* Ref.make(0);
    const liveUpdates = yield* PubSub.unbounded<void>();
    const confirmedAuthentication = yield* Ref.make(false);
    // The last probed snapshot; readiness checks reuse it so the catalog stays put between probes.
    const probed = yield* Ref.make<{
      readonly provider: ServerProvider;
      readonly expiresAt: number;
    } | null>(null);
    const clearLiveState = Ref.set(liveCommands, Option.none()).pipe(
      Effect.andThen(Ref.set(liveConfiguration, Option.none())),
    );
    const invalidateProbe = Ref.set(probed, null);

    const orchestrationAdapter = yield* createLocalAcpAdapterV2(
      { instanceId, displayName, accentColor, environment, enabled, config },
      {
        onAvailableCommands: (commands) =>
          Ref.set(liveCommands, Option.some(commands)).pipe(
            Effect.andThen(PubSub.publish(liveUpdates, undefined)),
            Effect.asVoid,
          ),
        onLiveConfiguration: (configuration) =>
          Ref.set(liveConfiguration, Option.some(configuration)).pipe(
            Effect.andThen(Ref.update(liveRevision, (revision) => revision + 1)),
            Effect.andThen(PubSub.publish(liveUpdates, undefined)),
            Effect.asVoid,
          ),
      },
    ).pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail: "Failed to build the local ACP orchestration adapter.",
            cause,
          }),
      ),
    );

    const withLiveState = Effect.fn("LocalAcpDriver.withLiveState")(function* (
      provider: ServerProvider,
    ) {
      const authenticated =
        provider.enabled &&
        provider.installed &&
        provider.auth.status === "unknown" &&
        (yield* Ref.get(confirmedAuthentication));
      const base = authenticated
        ? { ...provider, auth: { ...provider.auth, status: "authenticated" as const } }
        : provider;
      const withCommands = Option.match(yield* Ref.get(liveCommands), {
        onNone: () => base,
        onSome: ({ slashCommands, skills }) => ({ ...base, slashCommands, skills }),
      });
      return Option.match(yield* Ref.get(liveConfiguration), {
        onNone: () => withCommands,
        onSome: (configuration) =>
          applyLocalAcpLiveConfiguration(withCommands, configuration, settings.customModels),
      });
    });

    const checkProvider = Effect.gen(function* () {
      const checkedAt = DateTime.formatIso(yield* DateTime.now);
      const inspected = yield* Effect.result(inspectLocalAcp(settings, processEnvironment));
      const inspection: SnapshotInspection = Result.isFailure(inspected)
        ? {
            status: "failed",
            message: `Could not inspect the local ACP agent: ${inspected.failure.message}`,
          }
        : inspected.success;
      const last = yield* Ref.get(probed);
      const provider =
        inspection.status === "ready" && last !== null
          ? { ...last.provider, checkedAt }
          : {
              ...buildLocalAcpSnapshot({ ...identity, settings, checkedAt, inspection }),
              ...(inspection.status === "ready"
                ? {
                    message:
                      "Checking ACP authentication, models, and commands in the background...",
                  }
                : {}),
            };
      return yield* withLiveState(provider);
    });

    const probeProvider = Effect.fn("LocalAcpDriver.probeProvider")(function* (checkedAt: string) {
      const now = yield* Clock.currentTimeMillis;
      const last = yield* Ref.get(probed);
      if (last !== null && last.expiresAt > now) return { ...last.provider, checkedAt };
      const revisionAtStart = yield* Ref.get(liveRevision);
      const result = yield* Effect.result(
        provideOperationServices(
          probeLocalAcpConfiguration({
            ...operationInput,
            cwd: host.paths.cwd,
            environment: providerProbeEnvironment(processEnvironment),
          }),
        ),
      );
      const provider = buildLocalAcpSnapshot({
        ...identity,
        settings,
        checkedAt,
        inspection: { status: "ready" },
        ...(Result.isFailure(result) ? { probeError: result.failure } : { probe: result.success }),
      });
      if (provider.status === "ready") {
        const completedAt = yield* Clock.currentTimeMillis;
        yield* Ref.set(probed, { provider, expiresAt: completedAt + probeTtlMs(provider) });
        if ((yield* Ref.get(liveRevision)) === revisionAtStart) {
          yield* Ref.set(liveConfiguration, Option.none());
        }
      }
      if (provider.auth.status === "unauthenticated") {
        yield* Ref.set(confirmedAuthentication, false);
      }
      return provider;
    });

    const publishPermit = yield* Semaphore.make(1);
    const snapshotSettings = yield* makeProviderSnapshotSettingsSource(settings);
    const snapshot = yield* makeManagedServerProvider<ProviderSnapshotSettings<LocalAcpSettings>>({
      resolveMaintenance: () => Effect.succeed(MAINTENANCE),
      getSettings: snapshotSettings.getSettings,
      streamSettings: snapshotSettings.streamSettings,
      haveSettingsChanged: haveProviderSnapshotSettingsChanged,
      initialSnapshot: () =>
        DateTime.now.pipe(
          Effect.map((now) =>
            initialSnapshot({ ...identity, settings, checkedAt: DateTime.formatIso(now) }),
          ),
        ),
      checkProvider,
      enrichSnapshot: Effect.fn("LocalAcpDriver.enrichSnapshot")(function* ({
        snapshot,
        publishSnapshot,
      }) {
        if (!snapshot.installed) return;
        // Subscribe first so a session report during the probe is not missed.
        const updates = yield* PubSub.subscribe(liveUpdates);
        const provider = yield* probeProvider(snapshot.checkedAt);
        const publish = publishPermit.withPermit(
          withLiveState(provider).pipe(Effect.flatMap(publishSnapshot)),
        );
        yield* publish;
        yield* Stream.fromSubscription(updates).pipe(Stream.runForEach(() => publish));
      }, Effect.scoped),
    }).pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail: "Failed to build the local ACP provider snapshot.",
            cause,
          }),
      ),
    );

    const forgetProbe = publishPermit.withPermit(
      clearLiveState.pipe(Effect.andThen(invalidateProbe)),
    );
    const controller = yield* makeLocalAcpAuth({
      instanceId,
      settings,
      cwd: host.paths.cwd,
      environment: processEnvironment,
      onChanged: (authenticated) =>
        Ref.set(confirmedAuthentication, authenticated).pipe(
          Effect.andThen(forgetProbe),
          Effect.andThen(snapshot.refresh),
          Effect.asVoid,
        ),
    });
    const auth = {
      ...controller,
      invalidate: (controller.invalidate ?? Effect.void).pipe(
        Effect.andThen(Ref.set(confirmedAuthentication, false)),
        Effect.andThen(forgetProbe),
        Effect.andThen(snapshot.refresh),
        Effect.asVoid,
      ),
    };

    const sessionPages = yield* makeLocalAcpSessionPages;
    const invalidateAfterProviderChange = publishPermit.withPermit(
      Ref.set(liveConfiguration, Option.none()).pipe(Effect.andThen(invalidateProbe)),
    );

    return {
      instanceId,
      driverKind: DRIVER_KIND,
      continuationIdentity,
      displayName,
      accentColor,
      enabled,
      auth,
      snapshot: {
        ...snapshot,
        refresh: snapshot.refresh.pipe(Effect.tap(() => controller.refreshMethods ?? Effect.void)),
      },
      invalidateCaches: forgetProbe,
      orchestrationAdapter,
      textGeneration: yield* makeLocalAcpTextGeneration(operationInput),
      acpSessionManagement: {
        listSessions: (input) =>
          provideOperationServices(
            sessionPages.list(input, (cursor) =>
              listLocalAcpSessions({
                ...operationInput,
                cwd: input.cwd,
                ...(cursor === undefined ? {} : { cursor }),
              }),
            ),
          ),
        deleteSession: ({ cwd, sessionId }) =>
          provideOperationServices(
            deleteLocalAcpSession({ ...operationInput, cwd, sessionId }),
          ).pipe(Effect.tap(() => sessionPages.forgetSession(sessionId))),
        listProviders: (cwd) =>
          provideOperationServices(listLocalAcpProviders({ ...operationInput, cwd })),
        setProvider: ({ cwd, providerId, apiType, baseUrl, headers }) =>
          provideOperationServices(
            setLocalAcpProvider({
              ...operationInput,
              cwd,
              providerId,
              apiType,
              baseUrl,
              ...(headers === undefined ? {} : { headers }),
            }),
          ).pipe(Effect.tap(() => invalidateAfterProviderChange)),
        disableProvider: ({ cwd, providerId }) =>
          provideOperationServices(
            disableLocalAcpProvider({ ...operationInput, cwd, providerId }),
          ).pipe(Effect.tap(() => invalidateAfterProviderChange)),
        logout: (cwd) =>
          provideOperationServices(logoutLocalAcp({ ...operationInput, cwd })).pipe(
            Effect.tap(() => Ref.set(confirmedAuthentication, false)),
            Effect.tap(() => forgetProbe),
          ),
      },
    } satisfies ProviderInstance;
  }),
};
