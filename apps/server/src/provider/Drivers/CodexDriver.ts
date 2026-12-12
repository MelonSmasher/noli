import { resolveProviderProbeTimeoutMs } from "@noli/provider-core/server/snapshotProbe";
import { CodexSettings, ProviderDriverKind } from "@noli/contracts";
import * as Digest from "effect/crypto/Digest";
import * as SecureRandom from "effect/crypto/SecureRandom";
import type * as Signature from "effect/crypto/Signature";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import type * as PlatformError from "effect/PlatformError";
import * as Schedule from "effect/Schedule";
import * as Scope from "effect/Scope";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { ChildProcessSpawner } from "effect/process";
import { HttpClient } from "effect/http";

import type * as CodexUsageHistory from "../../usage/CodexUsageHistory.ts";
import { makeCodexTextGeneration } from "../../textGeneration/CodexTextGeneration.ts";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as ServerConfig from "../../config.ts";
import * as ProviderEventLoggers from "@noli/provider-core/server/ProviderEventLoggers";
import {
  createCodexAdapterV2,
  type CodexAdapterV2DriverEnv,
} from "../../orchestration-v2/Adapters/CodexAdapterV2.ts";
import { ProviderDriverError } from "../Errors.ts";
import * as ResetCreditCoordinator from "../resetCreditCoordinator.ts";
import {
  checkCodexProviderStatus,
  makeCodexAppServerHelper,
  makePendingCodexProvider,
  makeCodexSkillsProbe,
  probeCodexUsageLimits,
  withCodexAppServerClient,
} from "../CodexProvider.ts";
import { resolveCodexLaunchArgs } from "../codexLaunchArgs.ts";
import {
  watchDirectoryEntry,
  watchDirectoryReplacements,
} from "../../watchDirectoryReplacements.ts";
import { makeManagedServerProvider } from "@noli/provider-core/server/managedProvider";
import * as ModelCatalog from "@noli/provider-core/server/ModelCatalog";
import { applyCodexModelCatalog } from "../codexModelCatalog.ts";
import type { ProviderDriver, ProviderInstance } from "@noli/provider-core/server/driver";
import { withInstanceIdentity } from "@noli/provider-core/server/instanceIdentity";
import { stripAppImageRuntimeEnv } from "@noli/shared/appImageRuntimeEnv";
import { makeManualOnlyProviderMaintenanceCapabilities } from "@noli/provider-core/server/maintenanceResolver";
import {
  CODEX_MANAGED_ARGS,
  type CodexRuntimeSettings,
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
  codexContinuationIdentity,
  codexHomeLaunchArgs,
  materializeCodexShadowHome,
  resolveCodexHomeLayout,
} from "./CodexHomeLayout.ts";
import { makeManagedCodexProvider } from "./CodexManagedProvider.ts";
import { makeCodexCliAuth } from "../CodexCliAuth.ts";
import { codexUsageReader } from "./codexUsage.ts";
import * as CodexInstallation from "../CodexInstallation.ts";
import * as CodexManagedTokenBroker from "../CodexManagedTokenBroker.ts";
import * as ServerSecretStore from "../../auth/ServerSecretStore.ts";
import { readAccountApiKey, writeCodexApiKeyAuth } from "../accountApiKey.ts";
import { CODEX_API_KEY_NAMESPACE } from "../ProviderCredentialStore.ts";
import * as ServerEnvironment from "../../environment/ServerEnvironment.ts";
import * as HostProcess from "@noli/shared/HostProcess";
const decodeCodexSettings = Schema.decodeSync(CodexSettings);

const DRIVER_KIND = ProviderDriverKind.make("codex");

export type CodexDriverEnv =
  | CodexAdapterV2DriverEnv
  | ProviderHost.ProviderHost
  | ChildProcessSpawner.ChildProcessSpawner
  | HttpClient.HttpClient
  | ResetCreditCoordinator.ResetCreditCoordinator
  | Digest.Digest
  | SecureRandom.SecureRandom
  | Signature.Signature
  | FileSystem.FileSystem
  | ModelCatalog.ModelCatalog
  | Path.Path
  | ProviderEventLoggers.ProviderEventLoggers
  | ServerConfig.ServerConfig
  | ServerSecretStore.ServerSecretStore
  | ServerEnvironment.ServerEnvironmentIdentity
  | CodexInstallation.CodexInstallation
  | CodexManagedTokenBroker.CodexManagedTokenBroker
  | ManagedToolStore.ManagedToolStore
  | ManagedToolsStateRef;

export const CodexDriver: ProviderDriver<
  CodexSettings,
  CodexDriverEnv,
  Path.Path | CodexUsageHistory.CodexUsageHistory
> = {
  driverKind: DRIVER_KIND,
  metadata: {
    displayName: "Codex",
    supportsMultipleInstances: true,
  },
  configSchema: CodexSettings,
  defaultConfig: (): CodexSettings => decodeCodexSettings({}),
  usage: codexUsageReader,
  create: Effect.fn("CodexDriver.create")(function* ({
    instanceId,
    displayName,
    accentColor,
    enabled,
    config,
  }) {
    if (config.setupMode === "managed")
      return yield* makeManagedCodexProvider({
        instanceId,
        displayName,
        accentColor,
        enabled,
        config,
      });
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
    const resetCreditCoordinator = yield* ResetCreditCoordinator.ResetCreditCoordinator;
    const fileSystem = yield* FileSystem.FileSystem;
    const pathService = yield* Path.Path;
    const providerScope = yield* Scope.Scope;
    const installation = yield* CodexInstallation.CodexInstallation;
    const store = yield* ManagedToolStore.ManagedToolStore;
    const stateRef = yield* ManagedToolsStateRef;
    const modelCatalog = yield* ModelCatalog.ModelCatalog;
    const currentCatalog = modelCatalog.current(DRIVER_KIND);
    // Commands the agent runs inherit this env; the AppImage mount's libraries would shadow the system's.
    const processEnv = stripAppImageRuntimeEnv(yield* HostProcess.Environment);
    const homeLayout = yield* resolveCodexHomeLayout(
      (yield* ServerConfig.ServerConfig).stateDir,
      instanceId,
    );
    const continuationIdentity = codexContinuationIdentity(homeLayout);
    const accountApiKey = yield* readAccountApiKey(CODEX_API_KEY_NAMESPACE, instanceId).pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail: "Could not read this account's Codex API key.",
            cause,
          }),
      ),
    );
    const stampInstance = withInstanceIdentity({
      instanceId,
      driverKind: DRIVER_KIND,
      displayName,
      accentColor,
      continuationGroupKey: continuationIdentity.continuationKey,
    });
    const stampIdentity: typeof stampInstance = (draft) => ({
      ...stampInstance(draft),
      // Settings → Tools installs Codex; there is no binary to set here. A key needs no sign-in.
      setup: { canAuthenticate: accountApiKey === undefined, canInstall: true },
    });
    yield* materializeCodexShadowHome(homeLayout).pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail: cause.message,
            cause,
          }),
      ),
    );
    // An API-key account runs on Codex's own API-key login: the key goes into the shadow home's
    // auth.json, which Codex reads, and never into the environment its tools inherit.
    if (accountApiKey !== undefined) {
      yield* writeCodexApiKeyAuth(homeLayout.effectiveHomePath, accountApiKey).pipe(
        Effect.mapError(
          (cause) =>
            new ProviderDriverError({
              driver: DRIVER_KIND,
              instanceId,
              detail: "Could not write the Codex API key into this account's home.",
              cause,
            }),
        ),
      );
    }
    const effectiveConfig: CodexRuntimeSettings = {
      ...config,
      enabled,
      binaryPath: currentExecutablePath(store, "codex"),
      homePath: homeLayout.effectiveHomePath,
      launchArgs: `${CODEX_MANAGED_ARGS} ${codexHomeLaunchArgs(pathService, homeLayout, config.launchArgs)}`,
    };
    const resolveMaintenance = () =>
      Effect.succeed(
        makeManualOnlyProviderMaintenanceCapabilities({ provider: DRIVER_KIND, packageName: null }),
      );

    const orchestrationAdapter = yield* createCodexAdapterV2(
      {
        instanceId,
        displayName,
        accentColor,
        enabled,
        config,
      },
      {
        onUsageLimits: (update) => snapshot.applyUsageLimits(update),
        models: Effect.suspend(() => snapshot.getSnapshot).pipe(
          Effect.map((value) => value.models),
        ),
        compatibility: installation.compatibility,
      },
    ).pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail: "Failed to build Codex orchestration adapter.",
            cause,
          }),
      ),
    );

    const probe = Effect.zipWith(
      checkCodexProviderStatus(effectiveConfig, undefined, processEnv).pipe(
        Effect.provideService(Scope.Scope, providerScope),
      ),
      currentCatalog,
      (draft, catalog) => stampIdentity(applyCodexModelCatalog(draft, catalog)),
      { concurrent: true },
    );
    // Without an active managed release there is nothing to probe: the status names the offer.
    const notInstalledProvider = Effect.fn("CodexDriver.notInstalledProvider")(function* (
      error: ManagedToolNotInstalledError,
    ) {
      const draft = yield* makePendingCodexProvider(effectiveConfig);
      const catalog = yield* currentCatalog;
      const message = yield* notInstalledMessage(error).pipe(
        Effect.provideService(ManagedToolsStateRef, stateRef),
      );
      return stampIdentity({
        ...applyCodexModelCatalog(draft, catalog),
        installed: false,
        version: null,
        status: "error" as const,
        message,
      });
    });
    const checkProvider = resolveManagedExecutable("codex").pipe(
      Effect.provideService(ManagedToolStore.ManagedToolStore, store),
      Effect.matchEffect({ onSuccess: () => probe, onFailure: notInstalledProvider }),
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(Path.Path, pathService),
    );
    const codexHelper = yield* makeCodexAppServerHelper().pipe(
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
    );
    const checkUsageLimits = probeCodexUsageLimits({
      helper: codexHelper,
      codexSettings: effectiveConfig,
      environment: processEnv,
    }).pipe(Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner));
    const snapshotSettings = yield* makeProviderSnapshotSettingsSource(effectiveConfig);
    const snapshot = yield* makeManagedServerProvider<ProviderSnapshotSettings<CodexSettings>>({
      resolveMaintenance,
      getSettings: snapshotSettings.getSettings,
      streamSettings: snapshotSettings.streamSettings,
      haveSettingsChanged: haveProviderSnapshotSettingsChanged,
      initialSnapshot: (settings) =>
        Effect.zipWith(
          makePendingCodexProvider(settings.provider),
          currentCatalog,
          (draft, catalog) => stampIdentity(applyCodexModelCatalog(draft, catalog)),
        ),
      checkProvider,
      checkUsageLimits,
    }).pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail: `Failed to build Codex snapshot: ${cause.message ?? String(cause)}`,
            cause,
          }),
      ),
    );
    // The auth.json directory: each instance's own shadow home.
    const accountKey = homeLayout.effectiveHomePath;
    const auth = yield* makeCodexCliAuth({
      instanceId,
      credentialKey: `codex:${accountKey}`,
      launch: {
        binaryPath: effectiveConfig.binaryPath,
        homePath: effectiveConfig.homePath,
        launchArgs: resolveCodexLaunchArgs(effectiveConfig.launchArgs, processEnv),
        environment: processEnv,
      },
      onChanged: codexHelper.invalidateAll.pipe(
        Effect.andThen(snapshot.refresh),
        Effect.ignoreCause({ log: true }),
      ),
    }).pipe(Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner));
    const textGeneration = yield* makeCodexTextGeneration(
      effectiveConfig,
      processEnv,
      snapshot.getSnapshot,
    );
    const probeSkills = yield* makeCodexSkillsProbe(codexHelper).pipe(
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
    );
    const snapshotForCwd = (cwd: string) =>
      !effectiveConfig.enabled
        ? snapshot.getSnapshot
        : Effect.all([
            snapshot.getSnapshot,
            probeSkills({
              binaryPath: effectiveConfig.binaryPath,
              homePath: effectiveConfig.homePath,
              launchArgs: resolveCodexLaunchArgs(effectiveConfig.launchArgs, processEnv),
              cwd,
              environment: processEnv,
            }).pipe(Effect.timeout(resolveProviderProbeTimeoutMs("codex", 20_000, processEnv))),
          ]).pipe(
            Effect.map(([machineSnapshot, skills]) => ({ ...machineSnapshot, skills })),
            Effect.mapError(
              (cause) =>
                new ProviderDriverError({
                  driver: DRIVER_KIND,
                  instanceId,
                  detail: `Failed to probe Codex skills for '${cwd}'`,
                  cause,
                }),
            ),
          );

    // Redemption spends account credit; serialize by the auth.json directory, keep one idempotency key
    // until the outcome, and bound the wait so a hung app-server cannot hold the account lock.
    const consumeResetCredit: NonNullable<ProviderInstance["consumeResetCredit"]> = () =>
      resetCreditCoordinator
        .redeem(accountKey, (idempotencyKey) =>
          Effect.gen(function* () {
            const { client } = yield* withCodexAppServerClient({
              binaryPath: effectiveConfig.binaryPath,
              homePath: effectiveConfig.homePath,
              launchArgs: resolveCodexLaunchArgs(effectiveConfig.launchArgs, processEnv),
              cwd: process.cwd(),
              environment: processEnv,
            });
            const response = yield* client.request("account/rateLimitResetCredit/consume", {
              idempotencyKey,
            });
            return response.outcome;
          }).pipe(Effect.scoped, Effect.timeout("20 seconds")),
        )
        .pipe(
          Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
          Effect.mapError(
            (cause) =>
              new ProviderDriverError({
                driver: DRIVER_KIND,
                instanceId,
                detail: "Codex could not redeem the reset credit.",
                cause,
              }),
          ),
          Effect.tap((outcome) =>
            ResetCreditCoordinator.refreshAfterRedemption({
              outcome,
              getSnapshot: snapshot.getSnapshot,
              refresh: snapshot.refresh,
            }).pipe(
              Effect.filterOrFail(
                (confirmed) => confirmed,
                () =>
                  new ProviderDriverError({
                    driver: DRIVER_KIND,
                    instanceId,
                    detail:
                      "The reset was applied, but Codex could not confirm the new limits. Refresh to check.",
                  }),
              ),
            ),
          ),
        );

    // `codex login` and `codex logout` rewrite auth.json outside Noli.
    // A missing home cannot be watched, so wait for it, watch it, and recheck once that watch
    // is ready: a login written before then produces no event.
    const authChanges = (
      recheckWhenReady: boolean,
    ): Stream.Stream<unknown, PlatformError.PlatformError> =>
      Stream.unwrap(
        Effect.gen(function* () {
          const ready = yield* Deferred.make<void>();
          const changes = fileSystem
            .watch(accountKey, { onReady: () => Deferred.doneUnsafe(ready, Exit.void) })
            .pipe(Stream.filter((event) => pathService.basename(event.path) === "auth.json"));
          return recheckWhenReady
            ? Stream.merge(changes, Stream.fromEffect(Deferred.await(ready)))
            : changes;
        }),
      ).pipe(
        Stream.catchReason("PlatformError", "NotFound", () =>
          Stream.fromEffect(
            fileSystem
              .exists(accountKey)
              .pipe(Effect.repeat({ until: Boolean, schedule: Schedule.spaced("1 second") })),
          ).pipe(Stream.drain, Stream.concat(Stream.suspend(() => authChanges(true)))),
        ),
      );
    // A watch follows the folder it opened, so when the home is replaced, watch the new one.
    let homeWatched = false;
    const homeChanges = watchDirectoryReplacements(
      (ready) => watchDirectoryEntry(pathService.resolve(accountKey), ready),
      Stream.suspend(() => {
        const replaced = homeWatched;
        homeWatched = true;
        return authChanges(replaced).pipe(Stream.as(undefined), Stream.ignoreCause({ log: true }));
      }),
    );
    if (effectiveConfig.enabled) {
      yield* homeChanges.pipe(
        Stream.debounce(Duration.millis(250)),
        Stream.runForEach(() =>
          codexHelper.invalidateAll.pipe(
            Effect.andThen(snapshot.refresh),
            Effect.ignoreCause({ log: true }),
          ),
        ),
        Effect.ignoreCause({ log: true }),
        Effect.forkScoped,
      );
    }
    return {
      instanceId,
      driverKind: DRIVER_KIND,
      continuationIdentity,
      displayName,
      accentColor,
      enabled,
      snapshot,
      snapshotForCwd,
      consumeResetCredit,
      auth,
      orchestrationAdapter,
      textGeneration,
      investigatesCheckout: true,
    } satisfies ProviderInstance;
  }),
};
