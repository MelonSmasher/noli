import { resolveProviderProbeTimeoutMs } from "@noli/provider-core/server/snapshotProbe";
import {
  CodexSettings,
  ProviderDriverKind,
  ProviderSetupError,
  TextGenerationError,
} from "@noli/contracts";
import * as Context from "effect/Context";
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
import { makeLazyProviderAdapter } from "@noli/provider-core/server/lazyAdapter";
import { turnScopedSelectionTransition } from "@noli/provider-core/server/selectionTransition";
import {
  codexViewedIdlePolicy,
  CodexProviderCapabilities,
  type CodexAdapterDriverEnv,
} from "../../orchestration-v2/Adapters/CodexAdapterSupport.ts";
import { ProviderDriverError } from "../Errors.ts";
import * as ResetCreditCoordinator from "../resetCreditCoordinator.ts";
import {
  checkCodexProviderStatus,
  makeCodexAppServerHelper,
  makePendingCodexProvider,
  makeCodexSkillsProbe,
  probeCodexUsageLimits,
  shouldRefreshCodexProviderOnInterval,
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
import { makeCodexCliAuth } from "../CodexCliAuth.ts";
import { codexUsageReader } from "./codexUsage.ts";
import * as CodexInstallation from "../CodexInstallation.ts";
import * as ServerSecretStore from "../../auth/ServerSecretStore.ts";
import { readAccountApiKey, syncCodexAccountAuth, writeCodexApiKeyAuth } from "../accountApiKey.ts";
import { codexSignInHomes } from "../managedHomes.ts";
import { CODEX_API_KEY_NAMESPACE } from "../ProviderCredentialStore.ts";
import * as ServerEnvironment from "../../environment/ServerEnvironment.ts";
import * as HostProcess from "@noli/shared/HostProcess";
const decodeCodexSettings = Schema.decodeSync(CodexSettings);

const DRIVER_KIND = ProviderDriverKind.make("codex");
// As Claude's: until one machine reads each fleet account, reads stay as far apart as probes were.
const USAGE_READ_MIN_INTERVAL = Duration.minutes(5);

export type CodexDriverEnv =
  | CodexAdapterDriverEnv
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
  | ManagedToolStore.ManagedToolStore
  | ManagedToolsStateRef;

export const CodexHomeParentWatcher = Context.Reference<
  (path: string, ready: Deferred.Deferred<void>) => Stream.Stream<unknown, unknown>
>("noli/provider/Drivers/CodexDriver/CodexHomeParentWatcher", {
  defaultValue: () => watchDirectoryEntry,
});

export const CodexDriver: ProviderDriver<
  CodexSettings,
  CodexDriverEnv,
  Path.Path | ServerConfig.ServerConfig | CodexUsageHistory.CodexUsageHistory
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
    const stateDir = (yield* ServerConfig.ServerConfig).stateDir;
    const homeLayout = yield* resolveCodexHomeLayout(stateDir, instanceId);
    let login = { changed: Deferred.makeUnsafe<void>(), account: "" };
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
      // Settings → About → Tools installs Codex, so no binary to set. A key needs no sign-in.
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
    const host = yield* ProviderHost.ProviderHost;
    // A ChatGPT account's home holds the vault's sign-in without its refresh token, written again
    // before anything runs Codex in it (rule: the vault is the sign-in's only durable home).
    const syncAccess =
      accountApiKey !== undefined
        ? Effect.undefined
        : syncCodexAccountAuth(instanceId, homeLayout.effectiveHomePath).pipe(
            Effect.provideService(ProviderHost.ProviderHost, host),
            Effect.provideService(FileSystem.FileSystem, fileSystem),
            Effect.provideService(Path.Path, pathService),
          );
    const refreshAccess = syncAccess.pipe(Effect.asVoid, Effect.ignoreCause({ log: true }));
    // Also imports a full auth.json an older sign-in left in the home, once.
    yield* syncAccess.pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER_KIND,
            instanceId,
            detail: "Could not prepare this account's Codex sign-in.",
            cause,
          }),
      ),
    );
    const effectiveConfig: CodexRuntimeSettings = {
      ...config,
      enabled,
      binaryPath: currentExecutablePath(store, "codex", yield* HostProcess.Platform),
      homePath: homeLayout.effectiveHomePath,
      launchArgs: `${CODEX_MANAGED_ARGS} ${codexHomeLaunchArgs(pathService, homeLayout, config.launchArgs)}`,
    };
    const resolveMaintenance = () =>
      Effect.succeed(
        makeManualOnlyProviderMaintenanceCapabilities({ provider: DRIVER_KIND, packageName: null }),
      );

    const orchestrationAdapter = yield* makeLazyProviderAdapter({
      instanceId,
      driver: DRIVER_KIND,
      checksVersionAtHandshake: true,
      viewedIdlePolicy: () => codexViewedIdlePolicy(Deferred.await(login.changed)),
      getCapabilities: () => Effect.succeed(CodexProviderCapabilities),
      planSelectionTransition: () => Effect.succeed(turnScopedSelectionTransition()),
      loadModule: () => import("../../orchestration-v2/Adapters/CodexAdapter.ts"),
      create: ({ createCodexAdapter }) =>
        createCodexAdapter(
          {
            instanceId,
            displayName,
            accentColor,
            environment: [],
            enabled,
            config,
          },
          {
            onUsageLimits: (update) => snapshot.applyUsageLimits(update),
            usageLogin: () => login,
            models: Effect.suspend(() => snapshot.getSnapshot).pipe(
              Effect.map((value) => value.models),
            ),
            compatibility: installation.compatibility,
            ...(accountApiKey === undefined
              ? {
                  launchCredential: syncAccess.pipe(
                    Effect.mapError(
                      (cause) =>
                        new ProviderSetupError({
                          instanceId,
                          operation: "launch",
                          detail: "Could not read this account's Codex sign-in.",
                          cause,
                        }),
                    ),
                  ),
                }
              : {}),
          },
        ),
    });

    const probe = Effect.zipWith(
      refreshAccess.pipe(
        // Limits are the usage read's alone, on its own schedule and only on the account's reader.
        Effect.andThen(
          checkCodexProviderStatus(effectiveConfig, undefined, processEnv, undefined, {
            skipUsage: true,
          }),
        ),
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
    const checkUsageLimits = refreshAccess.pipe(
      Effect.andThen(
        probeCodexUsageLimits({
          helper: codexHelper,
          codexSettings: effectiveConfig,
          environment: processEnv,
        }),
      ),
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
    );
    const snapshotSettings = yield* makeProviderSnapshotSettingsSource(effectiveConfig);
    const snapshot = yield* makeManagedServerProvider<ProviderSnapshotSettings<CodexSettings>>({
      resolveMaintenance,
      getSettings: snapshotSettings.getSettings,
      streamSettings: snapshotSettings.streamSettings,
      haveSettingsChanged: haveProviderSnapshotSettingsChanged,
      refreshOnInterval: shouldRefreshCodexProviderOnInterval,
      initialSnapshot: (settings) =>
        Effect.zipWith(
          makePendingCodexProvider(settings.provider),
          currentCatalog,
          (draft, catalog) => stampIdentity(applyCodexModelCatalog(draft, catalog)),
        ),
      checkProvider: Effect.gen(function* () {
        const checked = login;
        const provider = yield* checkProvider;
        const { email, workspaceId } = provider.auth;
        // An auth.json rewrite can renew the same login. Only trust a probe from this generation.
        if (checked === login && email && workspaceId) {
          login.account = `${email}\0${workspaceId}`;
        }
        return provider;
      }),
      checkUsageLimits,
      usageReads: { minInterval: USAGE_READ_MIN_INTERVAL },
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
        homePath: homeLayout.effectiveHomePath,
        launchArgs: resolveCodexLaunchArgs(effectiveConfig.launchArgs, processEnv),
        environment: processEnv,
      },
      signInHomes: codexSignInHomes(pathService, stateDir),
      onChanged: codexHelper.invalidateAll.pipe(
        Effect.andThen(snapshot.refresh),
        Effect.ignoreCause({ log: true }),
      ),
    }).pipe(Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner));
    const textGeneration = yield* makeCodexTextGeneration(
      effectiveConfig,
      processEnv,
      snapshot.getSnapshot,
      syncAccess.pipe(
        Effect.asVoid,
        Effect.mapError(
          (cause) =>
            new TextGenerationError({
              operation: "launch",
              detail: "Could not read this account's Codex sign-in.",
              cause,
            }),
        ),
      ),
    );
    const probeSkills = yield* makeCodexSkillsProbe(codexHelper).pipe(
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
    );
    const snapshotForCwd = (cwd: string) =>
      !effectiveConfig.enabled
        ? snapshot.getSnapshot
        : Effect.all([
            snapshot.getSnapshot,
            refreshAccess.pipe(
              Effect.andThen(
                probeSkills({
                  binaryPath: effectiveConfig.binaryPath,
                  homePath: effectiveConfig.homePath,
                  launchArgs: resolveCodexLaunchArgs(effectiveConfig.launchArgs, processEnv),
                  cwd,
                  environment: processEnv,
                }),
              ),
              Effect.timeout(resolveProviderProbeTimeoutMs("codex", 20_000, processEnv)),
            ),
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
            yield* refreshAccess;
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

    // `codex login` and `codex logout` rewrite auth.json outside Noli; the probe that follows
    // moves a new login into the vault.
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
    const watchHomeParent = yield* CodexHomeParentWatcher;
    // A watch follows the folder it opened, so when the home is replaced, watch the new one.
    let homeWatched = false;
    const homeChanges = watchDirectoryReplacements(
      (ready) => watchHomeParent(pathService.resolve(accountKey), ready),
      Stream.suspend(() => {
        const replaced = homeWatched;
        homeWatched = true;
        return authChanges(replaced).pipe(Stream.as(undefined), Stream.ignoreCause({ log: true }));
      }),
    );
    if (effectiveConfig.enabled) {
      yield* homeChanges.pipe(
        // A running app-server can keep using the previous login after auth.json changes.
        Stream.tap(() =>
          Effect.sync(() => {
            const previous = login.changed;
            login = { changed: Deferred.makeUnsafe<void>(), account: "" };
            Deferred.doneUnsafe(previous, Exit.void);
          }),
        ),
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
      invalidateCaches: codexHelper.invalidateAll,
      // On Windows the idle helper locks the executable the updater must replace, and an idle
      // warm judge session keeps the old binary running everywhere.
      beforeUpdate: Effect.all([codexHelper.invalidateAll, textGeneration.closeJudgeSessions], {
        discard: true,
      }),
      orchestrationAdapter,
      textGeneration,
      investigatesCheckout: true,
    } satisfies ProviderInstance;
  }),
};
