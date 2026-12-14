import { ClaudeSettings, ProviderDriverKind, type ServerProvider } from "@noli/contracts";
import * as Cache from "effect/Cache";
import type * as Cause from "effect/Cause";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { HttpClient } from "effect/http";
import { ChildProcessSpawner } from "effect/process";
import { makeUnavailableUsageLimits } from "@noli/provider-core/server/usageLimits";

import { makeClaudeTextGeneration } from "../../textGeneration/ClaudeTextGeneration.ts";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as ServerConfig from "../../config.ts";
import * as ProviderEventLoggers from "@noli/provider-core/server/ProviderEventLoggers";
import {
  createClaudeAdapterV2,
  resolveClaudeModeAvailability,
  type ClaudeAdapterV2DriverEnv,
} from "../../orchestration-v2/Adapters/ClaudeAdapterV2.ts";
import { ClaudeSignInUnreadableError } from "../../orchestration-v2/Adapters/claudeLaunchAccess.ts";
import { ProviderDriverError } from "../Errors.ts";
import { claudeUsageReader, type ClaudeUsageEnv } from "./claudeUsage.ts";
import { makeClaudeScopedLimitNames, recordClaudeUsageResponse } from "../claudeUsageLimits.ts";
import * as ClaudeResetCredits from "../claudeResetCredits.ts";
import * as ResetCreditCoordinator from "../resetCreditCoordinator.ts";
import {
  checkClaudeProviderStatus,
  makePendingClaudeProvider,
  probeClaudeCapabilities,
  probeClaudeWorkspaceSnapshot,
  type ClaudeCapabilitiesProbe,
  hasApiKey,
  resolveClaudeBaseUrl,
  withClaudeSignInIdentity,
} from "../ClaudeProvider.ts";
import { makeManagedServerProvider } from "@noli/provider-core/server/managedProvider";
import * as ModelCatalog from "@noli/provider-core/server/ModelCatalog";
import {
  resolveClaudeModelCatalog,
  scopeClaudeUpgradeMessageToChannel,
} from "../ClaudeModelCatalog.ts";
import {
  makeClaudeCodeModelRoutes,
  resolveClaudeModelSettingsKey,
} from "../ClaudeCodeModelRoutes.ts";
import {
  defaultProviderContinuationIdentity,
  type ProviderDriver,
  type ProviderInstance,
} from "@noli/provider-core/server/driver";
import { withInstanceIdentity } from "@noli/provider-core/server/instanceIdentity";
import { makeManualOnlyProviderMaintenanceCapabilities } from "@noli/provider-core/server/maintenanceResolver";
import {
  type ClaudeRuntimeSettings,
  currentExecutablePath,
  type ManagedToolNotInstalledError,
  ManagedToolsStateRef,
  notInstalledMessage,
  resolveManagedExecutable,
} from "../../managedTools/managedExecutable.ts";
import * as ManagedToolStore from "../../managedTools/ManagedToolStore.ts";
import {
  haveProviderSnapshotSettingsChanged,
  makeProviderSnapshotSettingsSource,
  type ProviderSnapshotSettings,
} from "@noli/provider-core/server/snapshotSettings";
import {
  CLAUDE_SIGNED_OUT_MESSAGE,
  claudeLaunchAccess,
  makeClaudeCapabilitiesCacheKey,
  makeClaudeContinuationGroupKey,
  mergeClaudeProcessEnvironment,
  readClaudeCredential,
  removeSharedClaudeCredentials,
  withClaudeLaunchAccess,
} from "./ClaudeHome.ts";
import { claudeManagedHome } from "../managedHomes.ts";
import { makeClaudeAuth } from "../ClaudeAuth.ts";
import { readAccountApiKey } from "../accountApiKey.ts";
import {
  CLAUDE_API_KEY_NAMESPACE,
  CLAUDE_CREDENTIAL_NAMESPACE,
} from "../ProviderCredentialStore.ts";
import * as HostProcess from "@noli/shared/HostProcess";
const decodeClaudeSettings = Schema.decodeSync(ClaudeSettings);

const DRIVER_KIND = ProviderDriverKind.make("claudeAgent");
const CAPABILITIES_PROBE_TTL = Duration.minutes(5);

const withoutUsage = (capabilities: ClaudeCapabilitiesProbe): ClaudeCapabilitiesProbe => {
  const result = { ...capabilities };
  delete result.usage;
  return result;
};

export type ClaudeDriverEnv =
  | ClaudeAdapterV2DriverEnv
  | ProviderHost.ProviderHost
  | ChildProcessSpawner.ChildProcessSpawner
  | ResetCreditCoordinator.ResetCreditCoordinator
  | SecureRandom.SecureRandom
  | FileSystem.FileSystem
  | HttpClient.HttpClient
  | ManagedToolStore.ManagedToolStore
  | ManagedToolsStateRef
  | ModelCatalog.ModelCatalog
  | Path.Path
  | ProviderEventLoggers.ProviderEventLoggers
  | ServerConfig.ServerConfig;

export const ClaudeDriver: ProviderDriver<ClaudeSettings, ClaudeDriverEnv, ClaudeUsageEnv> = {
  driverKind: DRIVER_KIND,
  metadata: {
    displayName: "Claude",
    supportsMultipleInstances: true,
  },
  configSchema: ClaudeSettings,
  defaultConfig: (): ClaudeSettings => decodeClaudeSettings({}),
  usage: claudeUsageReader,
  create: Effect.fn("ClaudeDriver.create")(function* ({
    instanceId,
    displayName,
    accentColor,
    enabled,
    usageAccess = Effect.succeed(false),
    config,
  }) {
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
    const fileSystem = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    // The server cwd is $HOME in packaged desktop builds, and `claude`
    // wrappers that scope themselves to their cwd refuse to run there.
    const { stateDir } = yield* ServerConfig.ServerConfig;
    const httpClient = yield* HttpClient.HttpClient;
    const store = yield* ManagedToolStore.ManagedToolStore;
    const stateRef = yield* ManagedToolsStateRef;
    const resetCreditCoordinator = yield* ResetCreditCoordinator.ResetCreditCoordinator;
    const catalogService = yield* ModelCatalog.ModelCatalog;
    const modelCatalog = catalogService
      .current(DRIVER_KIND)
      .pipe(Effect.map(resolveClaudeModelCatalog));
    const effectiveConfig: ClaudeRuntimeSettings = {
      ...config,
      enabled,
      binaryPath: currentExecutablePath(store, "claude-code"),
      homePath: claudeManagedHome(path, stateDir),
    };
    const accountApiKey = yield* readAccountApiKey(CLAUDE_API_KEY_NAMESPACE, instanceId).pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail: "Could not read this account's Claude API key.",
            cause,
          }),
      ),
    );
    const processEnv = yield* mergeClaudeProcessEnvironment(
      effectiveConfig,
      yield* HostProcess.Environment,
      accountApiKey,
    );
    const host = yield* ProviderHost.ProviderHost;
    const signInCredentials = yield* host.credentials(CLAUDE_CREDENTIAL_NAMESPACE, instanceId);
    // A subscription account's sign-in comes from the vault at each launch; an API-key account
    // has none.
    const readCredential =
      accountApiKey === undefined
        ? readClaudeCredential(instanceId).pipe(
            Effect.provideService(ProviderHost.ProviderHost, host),
          )
        : Effect.undefined;
    const launchAccess = readCredential.pipe(
      Effect.map((credential) =>
        credential === undefined ? undefined : claudeLaunchAccess(credential),
      ),
      Effect.mapError((cause) => new ClaudeSignInUnreadableError({ cause })),
    );
    // Probes, usage reads and text generation start Claude too. There an unreadable vault reads
    // as signed out; a turn fails with its own error instead.
    const readableLaunchAccess = launchAccess.pipe(Effect.orElseSucceed(() => undefined));
    const launchEnvironment = readableLaunchAccess.pipe(
      Effect.map((access) => withClaudeLaunchAccess(processEnv, access)),
    );
    // A sign-in file in the shared home would belong to no account in particular: sessions run on
    // the vault's tokens alone.
    yield* removeSharedClaudeCredentials(effectiveConfig.homePath).pipe(
      Effect.catch((cause) =>
        Effect.logWarning("Could not remove a sign-in file from Claude's shared home", cause),
      ),
    );
    const fallbackContinuationIdentity = defaultProviderContinuationIdentity({
      driverKind: DRIVER_KIND,
      instanceId,
    });
    const homeDirectory = yield* HostProcess.HomeDirectory;
    const resolveMaintenance = () =>
      Effect.succeed(
        makeManualOnlyProviderMaintenanceCapabilities({ provider: DRIVER_KIND, packageName: null }),
      );
    const continuationGroupKey = yield* makeClaudeContinuationGroupKey(effectiveConfig);
    const configDir = effectiveConfig.homePath;
    const stampInstanceIdentity = withInstanceIdentity({
      instanceId,
      driverKind: DRIVER_KIND,
      displayName,
      accentColor,
      continuationGroupKey,
    });
    // Settings → About → Tools installs Claude Code, so no binary to set. A key needs no sign-in.
    const stampIdentity = (provider: Parameters<typeof stampInstanceIdentity>[0]) => ({
      ...stampInstanceIdentity(provider),
      setup: { canAuthenticate: accountApiKey === undefined, canInstall: true },
    });

    const scopedLimitNames = yield* makeClaudeScopedLimitNames;
    // Claude runs in Noli's home, so the SDK's user source (the host's home) is not its own.
    // Only a successful probe records routes, so a failed one never sends turns back to slugs
    // the backend rejects.
    const modelRoutes = yield* makeClaudeCodeModelRoutes(
      (cwd) =>
        resolveClaudeModelSettingsKey(["project", "local"], cwd).pipe(
          Effect.provideService(FileSystem.FileSystem, fileSystem),
          Effect.provideService(Path.Path, path),
        ),
      stateDir,
    );
    // Retain reports until the registry subscribes; end its listener on teardown.
    const workspaceRescans = yield* Queue.unbounded<string, Cause.Done>();
    yield* Effect.addFinalizer(() => Queue.end(workspaceRescans));
    const orchestrationAdapter = yield* createClaudeAdapterV2(
      {
        instanceId,
        displayName,
        accentColor,
        environment: [],
        enabled,
        config,
      },
      {
        scopedLimitNames,
        onUsageLimits: (update) => snapshot.applyUsageLimits(update),
        onSessionInit: (cwd) => Queue.offer(workspaceRescans, cwd).pipe(Effect.asVoid),
        modelCatalog,
        routeModelCatalog: modelRoutes.route,
        apiKey: accountApiKey,
        ...(accountApiKey === undefined ? { launchAccess } : {}),
      },
    ).pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail: "Failed to build Claude orchestration adapter.",
            cause,
          }),
      ),
    );
    const textGeneration = yield* makeClaudeTextGeneration(
      effectiveConfig,
      processEnv,
      modelCatalog,
      modelRoutes.route,
      readableLaunchAccess,
    );

    // The organization ID is kept with the account's sign-in; Noli reads it only with usage access.
    const readOrganizationId = usageAccess.pipe(
      Effect.flatMap((allowed) => (allowed ? readCredential : Effect.undefined)),
      Effect.map((credential) => credential?.account?.organizationUuid?.trim() || undefined),
      Effect.orElseSucceed(() => undefined),
    );
    const withSignInIdentity = Effect.fn("ClaudeDriver.withSignInIdentity")(function* (
      capabilities: ClaudeCapabilitiesProbe,
    ) {
      if (capabilities.email !== undefined && capabilities.subscriptionType !== undefined) {
        return capabilities;
      }
      const credential = yield* readCredential.pipe(Effect.orElseSucceed(() => undefined));
      if (credential === undefined) return capabilities;
      // A usage-only probe skips Claude's merged settings, so the settings files are read here.
      const baseUrl = yield* resolveClaudeBaseUrl(effectiveConfig, capabilities, processEnv).pipe(
        Effect.provideService(FileSystem.FileSystem, fileSystem),
        Effect.provideService(Path.Path, path),
      );
      return withClaudeSignInIdentity(capabilities, credential, baseUrl);
    });
    // Reset credits need the account's access token, which Noli lends only with usage access.
    const readResetCredits = (version: string) =>
      usageAccess.pipe(
        Effect.flatMap((allowed) => (allowed ? readCredential : Effect.undefined)),
        Effect.orElseSucceed(() => undefined),
        Effect.flatMap((credential) =>
          credential === undefined
            ? Effect.undefined
            : ClaudeResetCredits.readClaudeResetCredits(credential.oauth.accessToken, version),
        ),
        Effect.provideService(HttpClient.HttpClient, httpClient),
      );
    // Per-instance capabilities cache: keyed on binary + resolved HOME so
    // account-specific probes never share auth metadata across instances.
    // A transient miss may reuse the last account once, but its usage windows keep their age.
    const lastGoodCapabilities = yield* Ref.make<ClaudeCapabilitiesProbe | undefined>(undefined);
    const capabilitiesProbeCache = yield* Cache.makeWith(
      () =>
        launchEnvironment.pipe(
          Effect.flatMap((environment) =>
            probeClaudeCapabilities(effectiveConfig, environment, stateDir),
          ),
          Effect.flatMap(withSignInIdentity),
          Effect.zipWith(readOrganizationId, (capabilities, workspaceId) => ({
            _tag: "fresh" as const,
            capabilities:
              workspaceId === undefined ? capabilities : { ...capabilities, workspaceId },
          })),
          Effect.tap(({ capabilities }) =>
            Ref.set(lastGoodCapabilities, capabilities).pipe(
              Effect.andThen(modelRoutes.record(capabilities.models ?? [])),
            ),
          ),
          Effect.ensuring(modelRoutes.settle),
          Effect.catch((error) =>
            Ref.getAndSet(lastGoodCapabilities, undefined).pipe(
              Effect.flatMap((capabilities) =>
                capabilities === undefined
                  ? Effect.fail(error)
                  : readOrganizationId.pipe(
                      Effect.flatMap((workspaceId) =>
                        workspaceId === capabilities.workspaceId
                          ? Effect.succeed({
                              _tag: "fallback" as const,
                              capabilities: withoutUsage(capabilities),
                            })
                          : Effect.fail(error),
                      ),
                    ),
              ),
            ),
          ),
          Effect.provideService(FileSystem.FileSystem, fileSystem),
          Effect.provideService(Path.Path, path),
        ),
      {
        capacity: 1,
        timeToLive: (exit) =>
          // Only fresh usage earns the TTL; failures, fallbacks and usage-less probes retry.
          Exit.isSuccess(exit) &&
          exit.value._tag === "fresh" &&
          exit.value.capabilities.usage !== undefined
            ? CAPABILITIES_PROBE_TTL
            : Duration.zero,
      },
    );
    const capabilitiesCacheKey = makeClaudeCapabilitiesCacheKey(effectiveConfig, stateDir);
    // A probe holds the organization ID only if access was allowed, so a changed answer probes again.
    const resolveCapabilities = usageAccess.pipe(
      Effect.flatMap((allowed) =>
        Cache.get(capabilitiesProbeCache, `${capabilitiesCacheKey}\0${allowed}`),
      ),
      Effect.map((result) => result.capabilities),
    );

    const probeProvider = Effect.all([modelCatalog, launchEnvironment]).pipe(
      Effect.flatMap(([catalog, environment]) =>
        checkClaudeProviderStatus(
          effectiveConfig,
          () => resolveCapabilities,
          environment,
          stateDir,
          catalog,
          scopedLimitNames,
          readResetCredits,
        ),
      ),
      // With no sign-in in the vault the account is signed out, whatever an older sign-in left
      // behind for the shared home (the macOS Keychain item Claude names after it).
      Effect.filterOrElse(
        (provider) => provider.auth.status !== "authenticated" || accountApiKey !== undefined,
        (provider) =>
          readCredential.pipe(
            Effect.option,
            Effect.map((credential) =>
              Option.isSome(credential) && credential.value === undefined
                ? {
                    ...provider,
                    status: "error" as const,
                    auth: { status: "unauthenticated" as const },
                    message: CLAUDE_SIGNED_OUT_MESSAGE,
                  }
                : provider,
            ),
          ),
      ),
      Effect.tap((provider) =>
        provider.auth.status === "unauthenticated"
          ? Cache.invalidateAll(capabilitiesProbeCache)
          : Effect.void,
      ),
      Effect.map(stampIdentity),
      // Disabled, failed version checks and interruption never reach the probe.
      Effect.ensuring(modelRoutes.settle),
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(Path.Path, path),
    );
    // Without an active managed release there is nothing to probe: the status names the offer.
    const notInstalledProvider = Effect.fn("ClaudeDriver.notInstalledProvider")(function* (
      error: ManagedToolNotInstalledError,
    ) {
      const draft = yield* makePendingClaudeProvider(effectiveConfig, yield* modelCatalog);
      const message = yield* notInstalledMessage(error).pipe(
        Effect.provideService(ManagedToolsStateRef, stateRef),
      );
      return stampIdentity({
        ...draft,
        installed: false,
        version: null,
        status: "error" as const,
        message,
      });
    });
    const checkProvider = resolveManagedExecutable("claude-code").pipe(
      Effect.provideService(ManagedToolStore.ManagedToolStore, store),
      Effect.matchEffect({ onSuccess: () => probeProvider, onFailure: notInstalledProvider }),
    );

    let readCurrentSnapshot: Effect.Effect<ServerProvider | undefined> = Effect.undefined;
    const checkUsageLimits = Effect.gen(function* () {
      if (!effectiveConfig.enabled) return undefined;
      const current = yield* readCurrentSnapshot;
      const version = current?.version ?? undefined;
      const checkedAt = DateTime.formatIso(yield* DateTime.now);
      const access = yield* readableLaunchAccess;
      const probed = yield* probeClaudeCapabilities(
        effectiveConfig,
        withClaudeLaunchAccess(processEnv, access),
        stateDir,
        "usageOnly",
      ).pipe(Effect.result);
      if (probed._tag === "Failure") {
        return makeUnavailableUsageLimits({ checkedAt, reason: "probeFailed" });
      }
      const capabilities = yield* withSignInIdentity(probed.success);
      const usesSubscription =
        access !== undefined &&
        Boolean(capabilities.subscriptionType) &&
        !hasApiKey(capabilities.apiKeySource);
      const workspaceId = usesSubscription ? yield* readOrganizationId : undefined;
      const auth =
        capabilities.email || workspaceId
          ? {
              ...(capabilities.email ? { email: capabilities.email } : {}),
              ...(workspaceId ? { workspaceId } : {}),
            }
          : undefined;
      const switchedAccount =
        (capabilities.email !== undefined &&
          current?.auth.email !== undefined &&
          capabilities.email.toLowerCase() !== current.auth.email.toLowerCase()) ||
        (workspaceId !== undefined &&
          current?.auth.workspaceId !== undefined &&
          workspaceId !== current.auth.workspaceId);
      if (switchedAccount) {
        yield* Ref.set(lastGoodCapabilities, undefined);
        yield* Cache.invalidateAll(capabilitiesProbeCache);
      }
      if (!capabilities.usage) {
        return {
          usageLimits: makeUnavailableUsageLimits({ checkedAt, reason: "probeFailed" }),
          ...(auth ? { auth } : {}),
        };
      }
      const usageLimits = yield* recordClaudeUsageResponse(scopedLimitNames, {
        response: capabilities.usage,
        checkedAt: capabilities.usageCheckedAt ?? checkedAt,
      });
      const resetCredits =
        usesSubscription && !usageLimits.unavailable && version
          ? yield* readResetCredits(version)
          : undefined;
      return {
        usageLimits: resetCredits ? { ...usageLimits, resetCredits } : usageLimits,
        ...(auth ? { auth } : {}),
      };
    }).pipe(
      Effect.provideService(HttpClient.HttpClient, httpClient),
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(Path.Path, path),
    );

    const snapshotSettings = yield* makeProviderSnapshotSettingsSource(effectiveConfig);
    const snapshot = yield* makeManagedServerProvider<
      ProviderSnapshotSettings<ClaudeRuntimeSettings>
    >({
      resolveMaintenance,
      getSettings: snapshotSettings.getSettings,
      streamSettings: snapshotSettings.streamSettings,
      haveSettingsChanged: haveProviderSnapshotSettingsChanged,
      initialSnapshot: (settings) =>
        modelCatalog.pipe(
          Effect.flatMap((catalog) => makePendingClaudeProvider(settings.provider, catalog)),
          Effect.map(stampIdentity),
        ),
      checkProvider,
      checkUsageLimits,
      invalidateUsageCache: Cache.invalidateAll(capabilitiesProbeCache),
      enrichSnapshot: ({ snapshot, publishSnapshot }) =>
        modelCatalog.pipe(
          Effect.map((catalog) => scopeClaudeUpgradeMessageToChannel(catalog, snapshot)),
          Effect.flatMap((enrichedSnapshot) => publishSnapshot(enrichedSnapshot)),
        ),
    }).pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail: `Failed to build Claude snapshot: ${cause.message ?? String(cause)}`,
            cause,
          }),
      ),
    );
    readCurrentSnapshot = snapshot.getSnapshot;

    const auth = yield* makeClaudeAuth({
      instanceId,
      binaryPath: effectiveConfig.binaryPath,
      environment: processEnv,
      credentials: signInCredentials,
      sharedHomePath: configDir,
      onChanged: Cache.invalidateAll(capabilitiesProbeCache).pipe(
        Effect.andThen(snapshot.refresh),
        Effect.ignore,
      ),
    });

    // Same rules as Codex: serialised per account, one request id kept until
    // Claude answers (a cooldown or rate limit is an answer), then a re-probe.
    const consumeResetCredit: NonNullable<ProviderInstance["consumeResetCredit"]> = Effect.fn(
      "ClaudeDriver.consumeResetCredit",
    )(
      function* (creditId) {
        const current = yield* snapshot.getSnapshot;
        const credits = current.usageLimits?.resetCredits;
        const grantId =
          creditId === undefined
            ? credits?.nextCreditId
            : credits?.options?.some((option) => option.creditId === creditId)
              ? creditId
              : undefined;
        if (!grantId || !current.version) return "noCredit" as const;
        const version = current.version;
        return yield* resetCreditCoordinator.redeem(
          instanceId,
          (requestId) =>
            ClaudeResetCredits.consumeClaudeResetCredit({
              login: readCredential.pipe(
                Effect.map((credential) =>
                  credential === undefined
                    ? undefined
                    : {
                        accessToken: credential.oauth.accessToken,
                        organizationUuid: credential.account?.organizationUuid,
                      },
                ),
              ),
              version,
              grantId,
              requestId,
            }),
          ClaudeResetCredits.isSettledClaudeResetCreditFailure,
        );
      },
      Effect.provideService(HttpClient.HttpClient, httpClient),
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail:
              cause._tag === "ClaudeResetCreditError"
                ? cause.message
                : "Claude could not redeem the reset.",
            cause,
          }),
      ),
      Effect.tap((outcome) =>
        ResetCreditCoordinator.refreshAfterRedemption({
          outcome,
          getSnapshot: snapshot.getSnapshot,
          refresh: Cache.invalidateAll(capabilitiesProbeCache).pipe(
            Effect.andThen(snapshot.refresh),
          ),
        }).pipe(
          Effect.filterOrFail(
            (confirmed) => confirmed,
            () =>
              new ProviderDriverError({
                driver: DRIVER_KIND,
                instanceId,
                detail:
                  "The reset was applied, but Claude could not confirm the new limits. Refresh to check.",
              }),
          ),
        ),
      ),
    );

    return {
      instanceId,
      driverKind: DRIVER_KIND,
      continuationIdentity: {
        ...fallbackContinuationIdentity,
        continuationKey: continuationGroupKey,
      },
      displayName,
      accentColor,
      enabled,
      snapshot,
      invalidateCaches: Cache.invalidateAll(capabilitiesProbeCache),
      workspaceRescans: Stream.fromQueue(workspaceRescans),
      // Unreadable settings report no limit; the thread's own notice covers a refused mode.
      runtimeModeLimitsForCwd: (cwd: string) =>
        resolveClaudeModeAvailability({
          settings: effectiveConfig,
          homePath: configDir,
          cwd,
          fileSystem,
          path,
        }).pipe(
          Effect.map((availability) =>
            availability.autoDisabledBy === undefined
              ? []
              : [{ mode: "auto" as const, reason: availability.autoDisabledBy }],
          ),
          Effect.orElseSucceed(() => []),
          Effect.provideService(HostProcess.HomeDirectory, homeDirectory),
        ),
      snapshotForCwd: (cwd: string) =>
        Effect.all([snapshot.getSnapshot, launchEnvironment]).pipe(
          Effect.flatMap(([machineSnapshot, environment]) =>
            probeClaudeWorkspaceSnapshot(effectiveConfig, machineSnapshot, cwd, environment),
          ),
          Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
          Effect.provideService(FileSystem.FileSystem, fileSystem),
          Effect.provideService(Path.Path, path),
        ),
      orchestrationAdapter,
      textGeneration,
      // An idle warm judge session keeps the old binary running.
      beforeUpdate: textGeneration.closeJudgeSessions,
      investigatesCheckout: true,
      consumeResetCredit,
      auth,
    } satisfies ProviderInstance;
  }),
};
