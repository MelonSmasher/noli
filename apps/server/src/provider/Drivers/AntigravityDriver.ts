import * as McpProviderSessions from "@noli/provider-core/server/McpProviderSessions";
import {
  accountIdOfInstance,
  ANTIGRAVITY_DEFAULT_MODEL,
  AntigravitySettings,
  ProviderDriverKind,
  ProviderSetupError,
  RuntimeMode,
  type ServerProviderUsageLimits,
  settingsSecretLiteral,
} from "@noli/contracts";
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as HostProcess from "@noli/shared/HostProcess";
import { resolveSelfInvocation } from "@noli/shared/nodeRuntime";
import * as Digest from "effect/crypto/Digest";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Clock from "effect/Clock";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Option from "effect/Option";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import * as AcpErrors from "effect-acp/errors";

import {
  makeLazyProviderAdapter,
  makeLazyProviderTextGeneration,
} from "@noli/provider-core/server/lazyAdapter";
import { acpSelectionTransition } from "@noli/provider-core/server/selectionTransition";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import { makeUnavailableUsageLimits } from "@noli/provider-core/server/usageLimits";
import {
  antigravityModelOptions,
  AntigravityProviderCapabilities,
  antigravityServesNoli,
  antigravitySessionMode,
  isAntigravityTextGenerationAvailable,
  legacyAntigravityFamily,
  OPEN_MODEL_ACCESS_RELEASE,
} from "../acp/AntigravityConfig.ts";
import { makeAntigravityAuth, type AntigravityAuth } from "../AntigravityAuth.ts";
import * as AntigravityInstallation from "../AntigravityInstallation.ts";
import {
  ANTIGRAVITY_MANAGED_ENVIRONMENT,
  isManagedToolNotInstalledError,
  ManagedToolsStateRef,
  notInstalledMessage,
} from "../../managedTools/managedExecutable.ts";
import { brokenRuntimeError } from "../providerCompatibility.ts";
import * as AntigravityUsage from "./AntigravityUsage.ts";
import {
  antigravityAuthConfigIssue,
  antigravityAuthLabel,
  antigravityAuthUsesBrowser,
  antigravityCliEnvironment,
  buildAntigravityAcpSpawnInput,
  isAntigravitySignInRequiredError,
  prepareAntigravityProfile,
  resolveAntigravityCaBundle,
  resolveAntigravityInstanceDirectories,
  type AntigravityAuthConfig,
} from "../antigravityAuthSupport.ts";
import {
  antigravityHomeTokenPath,
  antigravityLaunchTokenPath,
  decodeAntigravityCredential,
  startAntigravityCodeLogin,
  writeAntigravityAccessToken,
} from "../antigravitySignIn.ts";
import {
  ANTIGRAVITY_API_KEY_NAMESPACE,
  ANTIGRAVITY_CREDENTIAL_NAMESPACE,
} from "../ProviderCredentialStore.ts";
import type * as AcpSessionRuntime from "@noli/provider-acp/server/AcpSessionRuntime";
import type { ServerProviderDraft } from "@noli/provider-core/server/snapshotProbe";
import {
  removeAntigravitySessionFiles,
  retireAntigravityRuntimeTempDirs,
} from "../acp/AntigravitySessionFiles.ts";
import * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import * as ProviderContinuationRequests from "@noli/provider-core/server/ProviderContinuationRequests";
import type { AntigravityAdapterRuntimeInput } from "../../orchestration-v2/Adapters/AntigravityAdapter.ts";
import { ProviderDriverError } from "../Errors.ts";
import {
  AntigravityProbeIncompatibility,
  type AntigravityUsageResult,
  makeAntigravityProvider,
} from "../AntigravityProvider.ts";
import { antigravityUnreadableHere, makeAntigravityUsageProbe } from "../antigravityUsageLimits.ts";
import { quotaSpentFromUsage } from "../acp/AntigravityTurnOutcome.ts";
import * as ProviderEventLoggers from "@noli/provider-core/server/ProviderEventLoggers";
import * as ModelCatalog from "@noli/provider-core/server/ModelCatalog";
import {
  defaultProviderContinuationIdentity,
  type ProviderDriver,
  type ProviderInstance,
} from "@noli/provider-core/server/driver";
import { stripAppImageRuntimeEnv } from "@noli/shared/appImageRuntimeEnv";
import { withInstanceIdentity } from "@noli/provider-core/server/instanceIdentity";
import { readProviderStatusCache, resolveProviderStatusCachePath } from "../providerStatusCache.ts";
import { discoverAntigravitySkills } from "./AntigravitySkills.ts";
import * as ForgeAgentReach from "../ForgeAgentReach.ts";

const DRIVER = ProviderDriverKind.make("antigravity");
// A fleet account's reader answers ordinary demand with a reading this young; its own refreshes
// only coalesce, and urgent demand always reads.
const FLEET_READ_INTERVAL_MS = 5 * 60_000;
const FLEET_READ_COALESCE_MS = 10_000;
const decodeSettings = Schema.decodeSync(AntigravitySettings);
const isAcpRequestError = Schema.is(AcpErrors.AcpRequestError);
const isProviderSetupError = Schema.is(ProviderSetupError);
const isAcpErrorDetails = Schema.is(Schema.Struct({ details: Schema.String }));
const RememberedRuntimeModes = Schema.fromJsonString(
  Schema.Struct({ authMethod: Schema.String, modes: Schema.Array(RuntimeMode) }),
);
const decodeRememberedRuntimeModes = Schema.decodeUnknownOption(RememberedRuntimeModes);
const encodeRememberedRuntimeModes = Schema.encodeSync(RememberedRuntimeModes);
const REFRESH_FAILED =
  "Could not refresh Antigravity models. The previous model list is unchanged.";
const PYTHON_SOCKS_REQUIRED = "python-socks is required to use a SOCKS proxy";

// Keep upstream diagnostics in cause; only recognized, fixed text reaches clients.
function refreshFailureDetail(cause: unknown) {
  return isAcpRequestError(cause) &&
    cause.operation === "receive-response" &&
    isAcpErrorDetails(cause.data) &&
    cause.data.details.includes(PYTHON_SOCKS_REQUIRED)
    ? `${REFRESH_FAILED} Antigravity reported: ${PYTHON_SOCKS_REQUIRED}`
    : REFRESH_FAILED;
}

export type AntigravityDriverEnv =
  | AntigravityInstallation.AntigravityInstallation
  | ProviderHost.ProviderHost
  | ChildProcessSpawner.ChildProcessSpawner
  | Digest.Digest
  | SecureRandom.SecureRandom
  | FileSystem.FileSystem
  | IdAllocator.IdAllocatorV2
  | McpProviderSessions.McpProviderSessions
  | ModelCatalog.ModelCatalog
  | Path.Path
  | ProviderEventLoggers.ProviderEventLoggers
  | ManagedToolsStateRef
  | ForgeAgentReach.ForgeAgentReach;

export const AntigravityDriver: ProviderDriver<
  AntigravitySettings,
  AntigravityDriverEnv,
  AntigravityUsage.AntigravityUsage
> = {
  driverKind: DRIVER,
  metadata: { displayName: "Antigravity", supportsMultipleInstances: true },
  configSchema: AntigravitySettings,
  defaultConfig: () => decodeSettings({}),
  usage: AntigravityUsage.antigravityUsageReader,
  create: Effect.fn("AntigravityDriver.create")(function* ({
    instanceId,
    displayName,
    accentColor,
    enabled,
    usageAccess = Effect.succeed(false),
    config,
  }) {
    const digest = yield* Digest.Digest;
    const random = yield* SecureRandom.SecureRandom;
    const fileSystem = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
    const host = yield* ProviderHost.ProviderHost;
    const selfInvocation = yield* resolveSelfInvocation();
    const installation = yield* AntigravityInstallation.AntigravityInstallation;
    const managedToolsState = yield* ManagedToolsStateRef;
    const loggers = yield* ProviderEventLoggers.ProviderEventLoggers;
    const forgeReach = yield* ForgeAgentReach.ForgeAgentReach;
    const modelCatalog = yield* ModelCatalog.ModelCatalog;
    const currentCatalog = modelCatalog.current(DRIVER);
    const continuationRequests = yield* ProviderContinuationRequests.ProviderContinuationRequests;
    const settings = { ...config, enabled } satisfies AntigravitySettings;
    const accountBound = accountIdOfInstance(instanceId) !== undefined;
    // An API-key account's key lives only in the vault, under the account.
    const accountApiKey =
      settings.authMethod === "gemini-api-key" && accountBound
        ? yield* host.credentials(ANTIGRAVITY_API_KEY_NAMESPACE, instanceId).pipe(
            Effect.flatMap((credentials) => credentials.get),
            Effect.map((key) => (Option.isSome(key) ? new TextDecoder().decode(key.value) : "")),
            Effect.catch((cause) =>
              Effect.logWarning("Could not read the Antigravity API key.", cause).pipe(
                Effect.as(""),
              ),
            ),
          )
        : "";
    const auth: AntigravityAuthConfig = {
      authMethod: settings.authMethod,
      // The instance registry has already read a referenced key from its secret provider.
      apiKey: accountApiKey || settingsSecretLiteral(settings.apiKey),
      gcpProject: settings.gcpProject,
      gcpLocation: settings.gcpLocation,
    };
    const authConfigIssue = antigravityAuthConfigIssue(auth);
    // Commands the agent runs inherit this env; the AppImage mount's libraries would shadow the system's.
    const processEnvironment = {
      ...stripAppImageRuntimeEnv(yield* HostProcess.Environment),
      ...ANTIGRAVITY_MANAGED_ENVIRONMENT,
    };
    const hostPlatform = yield* HostProcess.Platform;
    const directories = yield* resolveAntigravityInstanceDirectories(
      host.paths.stateDir,
      instanceId,
    ).pipe(
      Effect.provideService(Digest.Digest, digest),
      Effect.provideService(Path.Path, path),
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER,
            instanceId,
            detail: "Could not resolve the Antigravity profile directory.",
            cause,
          }),
      ),
    );
    const profileDirectory = directories.profile;
    // The client's own CLI home for this account: `login` and the account check run in it.
    const signInHome = path.join(profileDirectory, "home");
    const launchTokenPath = antigravityLaunchTokenPath(path, profileDirectory);
    const signInVault = accountBound
      ? yield* host.credentials(ANTIGRAVITY_CREDENTIAL_NAMESPACE, instanceId)
      : undefined;
    const vaultCredential = signInVault
      ? signInVault.get.pipe(Effect.map(Option.getOrUndefined))
      : Effect.undefined;
    const vaultToken = vaultCredential.pipe(
      Effect.map((credential) =>
        credential === undefined ? undefined : decodeAntigravityCredential(credential),
      ),
    );
    // Sessions launch from the vault's sign-in without its refresh token (plan §6.1, S9).
    const writeLaunchToken = Effect.gen(function* () {
      const token = yield* vaultToken;
      if (token === undefined) return false;
      yield* writeAntigravityAccessToken(launchTokenPath, token);
      return true;
    }).pipe(
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(Path.Path, path),
    );
    // Profiles from before the vault held the sign-in keep full token files; strip them. A Google
    // account the vault holds no sign-in for has none: one left by agy's own browser sign-in, as
    // Gemini Enterprise used, goes too, and the account asks for a sign-in.
    const homeTokens = [signInHome, path.join(profileDirectory, "usage-home")].map((home) =>
      antigravityHomeTokenPath(path, home),
    );
    const unsignedAccount = yield* writeLaunchToken.pipe(
      Effect.flatMap((vaulted) => {
        const unsigned = !vaulted && accountBound && auth.authMethod === "oauth-personal";
        return Effect.forEach(
          vaulted ? homeTokens : unsigned ? [launchTokenPath, ...homeTokens] : [],
          (file) => fileSystem.remove(file, { force: true }),
          { discard: true },
        ).pipe(Effect.as(unsigned));
      }),
      Effect.catch((cause) =>
        Effect.logWarning("Could not strip Antigravity profile token files.", cause).pipe(
          Effect.as(false),
        ),
      ),
    );
    // A running client keeps the token it started with (S9), so a session reports a changed
    // vault sign-in and the session manager reopens it between turns.
    const credentialWatch = signInVault
      ? vaultCredential.pipe(
          Effect.orElseSucceed(() => undefined),
          Effect.map((launched) =>
            vaultCredential.pipe(
              Effect.map((current) =>
                launched === undefined || current === undefined
                  ? launched !== current
                  : launched.length !== current.length ||
                    launched.some((byte, index) => byte !== current[index]),
              ),
              Effect.orElseSucceed(() => false),
            ),
          ),
        )
      : undefined;
    // Only a session reports whether agy offers Auto, so keep the last answer across restarts.
    const runtimeModesPath = path.join(profileDirectory, "noli-runtime-modes.json");
    const rememberedRuntimeModes = yield* fileSystem.readFileString(runtimeModesPath).pipe(
      Effect.map((contents) =>
        decodeRememberedRuntimeModes(contents).pipe(
          Option.filter((saved) => saved.authMethod === auth.authMethod),
          Option.map((saved) => saved.modes),
          Option.getOrUndefined,
        ),
      ),
      Effect.orElseSucceed(() => undefined),
    );
    // The health check does not run a PATH agy, so start from the version and commands last saved.
    const cachedStatus = yield* resolveProviderStatusCachePath({
      cacheDir: host.paths.providerStatusCacheDir,
      instanceId,
    }).pipe(
      Effect.flatMap(readProviderStatusCache),
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(Path.Path, path),
    );
    const rememberedMetadata =
      cachedStatus?.instanceId === instanceId &&
      cachedStatus.driver === DRIVER &&
      cachedStatus.auth.type === auth.authMethod
        ? { version: cachedStatus.version, slashCommands: cachedStatus.slashCommands }
        : undefined;
    for (const directory of [
      directories.runtimeTemp,
      path.join(profileDirectory, "antigravity-acp", "tmp"),
    ]) {
      const removeRetired = yield* retireAntigravityRuntimeTempDirs(directory).pipe(
        Effect.provideService(FileSystem.FileSystem, fileSystem),
        Effect.provideService(Path.Path, path),
      );
      yield* Effect.forkScoped(removeRetired);
    }
    const continuationIdentity = defaultProviderContinuationIdentity({
      driverKind: DRIVER,
      instanceId,
    });
    const stampIdentity = withInstanceIdentity({
      instanceId,
      driverKind: DRIVER,
      displayName,
      accentColor,
      continuationGroupKey: continuationIdentity.continuationKey,
    });
    // A missing release names the version Settings → About → Tools would install.
    const installationSetupError = (cause: AntigravityInstallation.AntigravityInstallationError) =>
      (isManagedToolNotInstalledError(cause.cause)
        ? notInstalledMessage(cause.cause)
        : Effect.succeed(cause.detail)
      ).pipe(
        Effect.provideService(ManagedToolsStateRef, managedToolsState),
        Effect.map(
          (detail) => new ProviderSetupError({ instanceId, operation: "resolve", detail, cause }),
        ),
      );
    const classifyModels = (draft: ServerProviderDraft) =>
      currentCatalog.pipe(
        Effect.map((catalog) => {
          const listed = draft.models.map((model) => model.slug);
          const snapshot = stampIdentity(
            // The manifest default can be a runtime 1.3 ID; it marks the listed model it belongs to.
            ModelCatalog.applyModelCatalog(draft, catalog, {
              family: (slug) =>
                listed.includes(slug) ? slug : (legacyAntigravityFamily(listed, slug) ?? slug),
            }),
          );
          return {
            ...snapshot,
            setup: {
              ...snapshot.setup,
              canAuthenticate: snapshot.setup?.canAuthenticate ?? true,
              canInstall: true,
            },
          };
        }),
      );

    const loadAcpSupport = Effect.tryPromise({
      try: () => import("../acp/AntigravityAcpSupport.ts"),
      catch: (cause) =>
        new ProviderSetupError({
          instanceId,
          operation: "start",
          detail: "Could not load Antigravity's ACP support.",
          cause,
        }),
    });

    const prepareSpawn = Effect.fn("AntigravityDriver.prepareSpawn")(function* (
      cwd: string,
      baseEnv: NodeJS.ProcessEnv,
      profileMcpLogFile?: string,
    ): Effect.fn.Return<
      {
        readonly spawn: AcpSessionRuntime.AcpSpawnInput;
        readonly profileMcpNames: ReadonlyArray<string>;
      },
      AcpErrors.AcpError | ProviderSetupError,
      Scope.Scope
    > {
      if (authConfigIssue !== null) {
        return yield* new ProviderSetupError({
          instanceId,
          operation: "configure",
          detail: authConfigIssue,
        });
      }
      // Thread variables affect the child environment; the session holds this release until it ends.
      const executable = yield* installation
        .acquire()
        .pipe(Effect.catch((cause) => Effect.flatMap(installationSetupError(cause), Effect.fail)));
      const refused = yield* runtimeIncompatibility(executable.version);
      if (refused) return yield* refused;
      // An unreadable settings file leaves the profile's last instructions and skills in place.
      const settings = yield* host.settings.get.pipe(Effect.orElseSucceed(() => undefined));
      const profile = yield* prepareAntigravityProfile({
        profileDirectory,
        baseEnv: processEnvironment,
        auth,
        ...(settings === undefined
          ? {}
          : { instructions: settings.agentInstructions, disabledSkills: settings.disabledSkills }),
      }).pipe(
        Effect.provideService(FileSystem.FileSystem, fileSystem),
        Effect.provideService(Path.Path, path),
        Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
      );
      yield* writeLaunchToken.pipe(
        Effect.mapError(
          (cause) =>
            new ProviderSetupError({
              instanceId,
              operation: "start",
              detail: "Could not prepare the Antigravity sign-in for this session.",
              cause,
            }),
        ),
      );
      const { readAntigravityProfileMcpNames } = yield* loadAcpSupport;
      const profileMcpNames = yield* readAntigravityProfileMcpNames(profileDirectory).pipe(
        Effect.provideService(FileSystem.FileSystem, fileSystem),
        Effect.provideService(Path.Path, path),
        Effect.orElseSucceed((): ReadonlyArray<string> => []),
      );
      const logFile =
        profileMcpLogFile === undefined
          ? undefined
          : yield* fileSystem
              .makeDirectory(path.dirname(profileMcpLogFile), { recursive: true })
              .pipe(
                Effect.as(profileMcpLogFile),
                Effect.orElseSucceed(() => undefined),
              );
      return {
        profileMcpNames,
        spawn: buildAntigravityAcpSpawnInput({
          installation: executable,
          profile,
          cwd,
          baseEnv,
          auth,
          logFile,
        }),
      };
    });

    // A release upstream's manifest withdraws is never offered, and one installed before then is
    // refused here, before launch and again at the handshake. The fork's tool table only withholds
    // offers.
    const runtimeIncompatibility = Effect.fn("AntigravityDriver.runtimeIncompatibility")(function* (
      version: string | null | undefined,
    ) {
      if (!version) return;
      const advisory = yield* installation.compatibility(version);
      const action = "Update it in Settings → About → Tools";
      const refused = brokenRuntimeError({
        instanceId,
        name: "Antigravity",
        version,
        advisory,
        action,
      });
      if (refused) return refused;
      if (!antigravityServesNoli(version)) {
        return new ProviderSetupError({
          instanceId,
          operation: "runtime",
          detail: `Antigravity ${version} only serves allowlisted editors, not Noli. ${action} to ${OPEN_MODEL_ACCESS_RELEASE.join(".")} or newer, then retry.`,
        });
      }
    });

    const makeRuntime = Effect.fn("AntigravityDriver.makeRuntime")(function* (
      input: AntigravityAdapterRuntimeInput,
    ): Effect.fn.Return<
      AcpSessionRuntime.AcpSessionRuntime["Service"],
      AcpErrors.AcpError | ProviderSetupError,
      Scope.Scope
    > {
      // `buildAntigravityAcpSpawnInput` sets `extendEnv: false`, so thread variables only reach the
      // agent's shell through `baseEnv`.
      const { processEnvironment: threadEnvironment, profileMcpLogFile, ...runtimeInput } = input;
      const { spawn, profileMcpNames } = yield* prepareSpawn(
        runtimeInput.cwd,
        yield* forgeReach.environment(
          runtimeInput.cwd,
          threadEnvironment === undefined
            ? processEnvironment
            : { ...processEnvironment, ...threadEnvironment },
        ),
        profileMcpLogFile,
      );
      const { makeAntigravityAcpRuntime } = yield* loadAcpSupport;
      const runtime = yield* makeAntigravityAcpRuntime({
        ...runtimeInput,
        authMethod: auth.authMethod,
        childProcessSpawner: spawner,
        spawn,
        profileMcpNames,
      }).pipe(Effect.provideService(SecureRandom.SecureRandom, random));
      const startCompatible = Effect.fn("AntigravityDriver.startCompatible")(function* () {
        const refused = yield* runtimeIncompatibility(
          (yield* runtime.initialize()).agentInfo?.version,
        );
        if (refused) {
          return yield* new AcpErrors.AcpTransportError({ detail: refused.detail, cause: refused });
        }
        return yield* runtime.start();
      });
      return {
        ...runtime,
        setMode: (modeId: string) =>
          runtime.getModeState.pipe(
            Effect.flatMap((modeState) =>
              runtime.setMode(antigravitySessionMode(modeId, modeState)),
            ),
          ),
        start: () =>
          startCompatible().pipe(
            Effect.tapError((cause): Effect.Effect<void> =>
              isAntigravitySignInRequiredError(cause) ? provider.onAuthRequired : Effect.void,
            ),
          ),
      };
    });

    const makeDisposableRuntime = Effect.fn("AntigravityDriver.makeDisposableRuntime")(
      function* () {
        const cwd = yield* fileSystem
          .makeTempDirectoryScoped({ prefix: "noli-antigravity-setup-" })
          .pipe(
            Effect.mapError(
              (cause) =>
                new ProviderSetupError({
                  instanceId,
                  operation: "start",
                  detail: "Could not create an Antigravity setup workspace.",
                  cause,
                }),
            ),
          );
        let sessionId: string | undefined;
        yield* Effect.addFinalizer(() =>
          removeAntigravitySessionFiles({
            profileDirectory,
            sessionId,
            cwd,
          }).pipe(
            Effect.provideService(FileSystem.FileSystem, fileSystem),
            Effect.provideService(Path.Path, path),
          ),
        );
        const runtime = yield* makeRuntime({ cwd, mcpServers: [] });
        return {
          ...runtime,
          start: () =>
            runtime.start().pipe(
              Effect.tap((started) =>
                Effect.sync(() => {
                  sessionId = started.sessionId;
                }),
              ),
            ),
        };
      },
    );

    // Google sign-in runs the client's own `login --no-browser` in the account's private home, then
    // checks the account with `usage --json` before Noli keeps the sign-in.
    const codeLogin = Effect.fn("AntigravityDriver.codeLogin")(function* (input: {
      readonly onAuthorizationUrl: (url: string) => Effect.Effect<void, AcpErrors.AcpError>;
      readonly onVerificationUrl: (url: string, expiresAtMillis: number) => Effect.Effect<void>;
    }) {
      if (auth.authMethod !== "oauth-personal") return undefined;
      const executable = yield* installation
        .acquire()
        .pipe(Effect.catch((cause) => Effect.flatMap(installationSetupError(cause), Effect.fail)));
      const refused = yield* runtimeIncompatibility(executable.version);
      if (refused) return yield* refused;
      const caBundlePath = yield* resolveAntigravityCaBundle(hostPlatform, processEnvironment).pipe(
        Effect.provideService(FileSystem.FileSystem, fileSystem),
        Effect.provideService(Path.Path, path),
      );
      return yield* startAntigravityCodeLogin({
        instanceId,
        executablePath: executable.executablePath,
        home: signInHome,
        environment: antigravityCliEnvironment(path, processEnvironment, signInHome, caBundlePath),
        launchTokenPath,
        vault: signInVault,
        onAuthorizationUrl: input.onAuthorizationUrl,
        onVerificationUrl: input.onVerificationUrl,
      }).pipe(
        Effect.provideService(FileSystem.FileSystem, fileSystem),
        Effect.provideService(Path.Path, path),
        Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
        Effect.provideService(HostProcess.Platform, hostPlatform),
      );
    });

    const publishCatalog = Effect.fn("AntigravityDriver.publishCatalog")(function* (
      started: AcpSessionRuntime.AcpSessionRuntimeStartResult,
      runtime: Pick<
        AcpSessionRuntime.AcpSessionRuntime["Service"],
        "getEvents" | "drainEvents" | "setModel"
      >,
    ) {
      yield* provider.onSessionStarted(started);
      yield* authFlow.onSignedInElsewhere;
      yield* Stream.runForEach(runtime.getEvents(), (event) => {
        if (event._tag === "EventStreamBarrier") {
          return Deferred.succeed(event.acknowledge, undefined).pipe(Effect.asVoid);
        }
        if (event._tag === "ConfigOptionsUpdated") {
          return provider.onConfigOptionsUpdated(event.configOptions, { fromCatalogProbe: true });
        }
        return event._tag === "AvailableCommandsUpdated"
          ? provider.onAvailableCommands(event.availableCommands)
          : Effect.void;
      }).pipe(Effect.forkScoped);
      // Thinking levels differ per model and are reported only for the selected one.
      const configOptions = started.sessionSetupResult.configOptions ?? [];
      const current = configOptions.find((option) => option.id === "model")?.currentValue;
      const otherModels = antigravityModelOptions(configOptions).filter(
        (model) => model.value !== current,
      );
      if (typeof current === "string" && otherModels.length > 0) {
        for (const model of otherModels) {
          yield* runtime.setModel(model.value).pipe(Effect.ignore);
        }
        yield* runtime.setModel(current).pipe(Effect.ignore);
      }
      yield* runtime.drainEvents;
    }, Effect.scoped);

    const authFlow: AntigravityAuth = yield* makeAntigravityAuth({
      instanceId,
      makeRuntime: makeDisposableRuntime,
      // A new sign-in may be another account; drop any in-flight quota read first.
      onAuthenticated: (started, runtime) =>
        Effect.suspend(() => provider.onSignedIn).pipe(
          Effect.andThen(publishCatalog(started, runtime)),
        ),
      // A sign-out leaves neither the client's CLI home nor the vault holding the old sign-in.
      // The vault goes first: a quota read begun after usage clears must find no sign-in to read.
      onSignedOut: (signInVault
        ? signInVault.remove.pipe(
            Effect.mapError(
              (cause) =>
                new ProviderSetupError({
                  instanceId,
                  operation: "logout",
                  detail: "Could not remove the Antigravity sign-in.",
                  cause,
                }),
            ),
          )
        : Effect.void
      ).pipe(
        Effect.andThen(Effect.suspend(() => provider.onSignedOut)),
        Effect.andThen(
          fileSystem
            .remove(antigravityHomeTokenPath(path, signInHome), { force: true })
            .pipe(Effect.ignore),
        ),
      ),
      usesBrowser: antigravityAuthUsesBrowser(auth.authMethod),
      codeLogin,
    });

    // Health checks must not open an ACP session; they read the installed release's version.
    const probe = Effect.gen(function* () {
      if (authConfigIssue !== null) {
        return yield* new ProviderSetupError({
          instanceId,
          operation: "configure",
          detail: authConfigIssue,
        });
      }
      const executable = yield* installation
        .resolve()
        .pipe(Effect.catch((cause) => Effect.flatMap(installationSetupError(cause), Effect.fail)));
      const version = executable.version;
      const refused = yield* runtimeIncompatibility(version);
      if (refused) {
        return yield* new AntigravityProbeIncompatibility({ version, detail: refused.detail });
      }
      return {
        protocolVersion: 1,
        agentCapabilities: {
          loadSession: true,
          promptCapabilities: { image: true, audio: true, embeddedContext: true },
          sessionCapabilities: { list: {}, resume: {} },
        },
        authMethods: [{ id: "oauth-personal", name: "Log in with Google" }],
        agentInfo: {
          name: "antigravity-acp",
          title: "Google Antigravity",
          version,
        },
      };
    });

    const usage = yield* makeAntigravityUsageProbe({
      profileDirectory,
      authMethod: auth.authMethod,
      environment: processEnvironment,
      executable: installation.acquire(),
      models: Effect.suspend((): Effect.Effect<ReadonlyArray<string>> =>
        provider.snapshot.getSnapshot.pipe(
          Effect.map((snapshot) => snapshot.models.map((model) => model.slug)),
        ),
      ),
      ...(signInVault ? { readToken: vaultToken } : {}),
    }).pipe(
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(Path.Path, path),
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
    );
    // One machine reads a fleet account's limits with `agy usage`; the others show its readings.
    const fleet = host.fleetUsage;
    const followedLimits = yield* Ref.make<ServerProviderUsageLimits | undefined>(undefined);
    const lastRead = yield* Ref.make<
      { readonly at: number; readonly limits: ServerProviderUsageLimits } | undefined
    >(undefined);
    const readLock = yield* Semaphore.make(1);
    // Said once when limits start reading "sign in" here, not on every read after.
    const saidSignInNeeded = yield* Ref.make(false);
    // Raised when a sign-in change clears usage, so a read begun before it is not kept or shared.
    const signInGeneration = yield* Ref.make(0);
    const canRead = settings.enabled ? usage.canRead : Effect.succeed(false);
    const unreadable = Effect.map(DateTime.now, (now) =>
      makeUnavailableUsageLimits({ checkedAt: DateTime.formatIso(now), reason: "probeFailed" }),
    );
    // The reader's read: one at a time, a good read younger than `maxAgeMs` answering instead, and
    // shared with the fleet. A machine that cannot read says so, so another machine may. Undefined
    // once the account was handed over while this waited.
    const readForFleet = (fleetUsage: ProviderHost.ProviderFleetUsage, maxAgeMs: number) =>
      readLock.withPermits(1)(
        Effect.gen(function* () {
          if ((yield* fleetUsage.role(instanceId)) !== "read") return undefined;
          const generation = yield* Ref.get(signInGeneration);
          const ticket = yield* fleetUsage.begin(instanceId);
          const last = yield* Ref.get(lastRead);
          // An urgent ask among the ones answered, even one queued behind this read, needs a new read.
          if (
            !ticket.urgent &&
            last !== undefined &&
            (yield* Clock.currentTimeMillis) - last.at < maxAgeMs
          ) {
            yield* fleetUsage.publish(instanceId, { limits: last.limits }, ticket);
            return last.limits;
          }
          if (!settings.enabled) {
            yield* fleetUsage.attempt(instanceId, "incapable");
            return yield* unreadable;
          }
          // A sign-in can land between the capability check and the probe: a probe that read counts.
          const limits = (yield* canRead) ? yield* usage.probe : undefined;
          const probed = limits ?? (yield* usage.probe);
          if ((yield* Ref.get(signInGeneration)) !== generation) return probed;
          const here =
            antigravityUnreadableHere(probed) ??
            (limits || probed.unavailable === undefined ? undefined : "incapable");
          const wasSaid = yield* Ref.getAndSet(saidSignInNeeded, here === "needs_sign_in");
          if (here === "needs_sign_in" && !wasSaid) {
            yield* Effect.logWarning("antigravity.limits.sign-in-required", { instanceId });
          }
          if (here !== undefined || probed.unavailable?.reason === "probeFailed") {
            // Only a good read answers from the cache: a refusal lets another machine take over.
            yield* Ref.set(lastRead, undefined);
            yield* fleetUsage.attempt(instanceId, here ?? "failed");
          } else {
            const { cliEmail: _cliEmail, ...limits }: AntigravityUsageResult = probed;
            yield* Ref.set(lastRead, { at: yield* Clock.currentTimeMillis, limits });
            yield* fleetUsage.publish(instanceId, { limits }, ticket);
          }
          return probed;
        }),
      );
    const probeUsage =
      fleet === undefined
        ? usage.probe
        : Effect.gen(function* () {
            const role = yield* fleet.role(instanceId);
            if (role === "local") return yield* usage.probe;
            const read =
              role === "read" ? yield* readForFleet(fleet, FLEET_READ_COALESCE_MS) : undefined;
            if (read !== undefined) return read;
            const answered = yield* fleet.request(instanceId, {
              urgent: false,
              capable: yield* canRead,
            });
            return answered?.limits ?? (yield* Ref.get(followedLimits)) ?? (yield* unreadable);
          });
    // A quota failure asks whether the quota is spent: only a reading made after it can say, so a
    // follower asks urgently and, without an answer, leaves the usage limit standing.
    const quotaProbe =
      fleet === undefined
        ? usage.probe
        : Effect.gen(function* () {
            const role = yield* fleet.role(instanceId);
            if (role === "local") return yield* usage.probe;
            // A read of its own made now, never one from before the failure.
            if (role === "read") return (yield* readForFleet(fleet, 0)) ?? (yield* unreadable);
            const answered = yield* fleet.request(instanceId, {
              urgent: true,
              capable: yield* canRead,
            });
            return answered?.limits ?? (yield* unreadable);
          });
    const provider = yield* makeAntigravityProvider(settings, {
      environment: processEnvironment,
      stampIdentity: classifyModels,
      canInstall: true,
      probe,
      probeUsage,
      showsFleetReadings: fleet !== undefined,
      ...(fleet === undefined
        ? {}
        : {
            followsFleet: fleet.role(instanceId).pipe(Effect.map((role) => role === "follow")),
          }),
      // A fleet account's sign-in is Noli's own, from its vault: reading its limits needs no
      // usage access, which covers the files of a sign-in Noli doesn't hold.
      usageAccess: accountBound ? Effect.succeed(true) : usageAccess,
      // A sign-in that changed leaves no reading of the previous one to answer the fleet with.
      clearUsage: usage.clear.pipe(
        Effect.andThen(Ref.update(signInGeneration, (generation) => generation + 1)),
        Effect.andThen(Ref.set(lastRead, undefined)),
      ),
      readAccountEmail: usage.accountEmail,
      auth: { type: auth.authMethod, label: antigravityAuthLabel(auth.authMethod) },
      ...(auth.authMethod === "oauth-personal"
        ? {
            accountEmail: usage.accountEmail,
          }
        : {}),
      ...(rememberedRuntimeModes ? { rememberedRuntimeModes } : {}),
      rememberRuntimeModes: (modes) =>
        writeFileStringAtomically({
          filePath: runtimeModesPath,
          contents: encodeRememberedRuntimeModes({ authMethod: auth.authMethod, modes }),
        }).pipe(
          Effect.provideService(FileSystem.FileSystem, fileSystem),
          Effect.provideService(Path.Path, path),
          Effect.catch(() => Effect.logWarning("Could not save Antigravity permission modes.")),
        ),
      ...(rememberedMetadata ? { rememberedMetadata } : {}),
      supportsTextGeneration: isAntigravityTextGenerationAvailable(profileDirectory).pipe(
        Effect.provideService(FileSystem.FileSystem, fileSystem),
        Effect.provideService(Path.Path, path),
        Effect.orElseSucceed(() => false),
      ),
    }).pipe(
      Effect.mapError(
        (cause) =>
          new ProviderDriverError({
            driver: DRIVER,
            instanceId,
            detail: "Could not prepare the Antigravity provider status.",
            cause,
          }),
      ),
    );
    if (unsignedAccount) yield* provider.onAuthRequired;
    // The alias requests the model the picker shows as the default. The manifest default covers a
    // snapshot that has no default yet.
    const defaultModel = Effect.all([provider.snapshot.getSnapshot, currentCatalog]).pipe(
      Effect.map(
        ([snapshot, catalog]) =>
          snapshot.models.find((model) => model.aliases?.includes(ANTIGRAVITY_DEFAULT_MODEL))
            ?.slug ?? catalog?.defaultChatModel,
      ),
    );
    const supportsNativeGoals = provider.snapshot.getSnapshot.pipe(
      Effect.map(
        (snapshot) => snapshot.slashCommands?.some((command) => command.name === "goal") === true,
      ),
    );
    const orchestrationAdapter = yield* makeLazyProviderAdapter({
      instanceId,
      driver: DRIVER,
      checksVersionAtHandshake: true,
      getCapabilities: () =>
        supportsNativeGoals.pipe(
          Effect.map((nativeGoals) => ({
            ...AntigravityProviderCapabilities,
            turns: {
              ...AntigravityProviderCapabilities.turns,
              supportsNativeGoals: nativeGoals,
            },
          })),
        ),
      planSelectionTransition: (transition) => Effect.succeed(acpSelectionTransition(transition)),
      loadModule: () =>
        Promise.all([
          import("../../orchestration-v2/Adapters/AntigravityAdapter.ts"),
          import("@noli/provider-acp/server/nativeLogging"),
        ]),
      create: Effect.fn("AntigravityDriver.createAdapter")(function* ([
        { makeAntigravityAdapter },
        { makeAcpNativeLoggerFactory },
      ]) {
        const makeNativeLogger = yield* makeAcpNativeLoggerFactory();
        return yield* makeAntigravityAdapter({
          instanceId,
          selfInvocation,
          makeRuntime,
          withProcess: authFlow.withProcess,
          defaultModel,
          supportsNativeGoals,
          profileDirectory,
          // Only a quota failure reads usage, so a refused prompt does not cool the account.
          quotaSpent: (model) => quotaSpentFromUsage(quotaProbe, model),
          ...(credentialWatch === undefined ? {} : { credentialWatch }),
          onSessionStarted: (started, cwd, session) =>
            provider
              .onSessionStarted(started, cwd, session)
              .pipe(Effect.andThen(authFlow.onSignedInElsewhere)),
          onSessionEvent: (event, cwd) => {
            if (event._tag === "ConfigOptionsUpdated") {
              return provider.onConfigOptionsUpdated(event.configOptions);
            }
            return event._tag === "AvailableCommandsUpdated"
              ? provider.onAvailableCommands(event.availableCommands, cwd)
              : Effect.void;
          },
          continuationRequests,
          nativeLogging: (threadId) =>
            makeNativeLogger({
              nativeEventLogger: loggers.native,
              provider: DRIVER,
              threadId,
            }),
        });
      }),
    });
    const closeJudgeSessions = yield* Ref.make<Effect.Effect<void>>(Effect.void);
    const textGeneration = yield* makeLazyProviderTextGeneration({
      driver: DRIVER,
      judges: true,
      load: Effect.promise(() => import("../../textGeneration/AntigravityTextGeneration.ts")).pipe(
        Effect.flatMap(({ makeAntigravityTextGeneration }) =>
          makeAntigravityTextGeneration({
            profileDirectory,
            defaultModel,
            withProcess: authFlow.withProcess,
            makeRuntime: (cwd) =>
              makeRuntime({
                cwd,
                mcpServers: [],
              }),
          }),
        ),
        Effect.tap((loaded) => Ref.set(closeJudgeSessions, loaded.closeJudgeSessions)),
      ),
    });

    const refreshModels = Effect.fn("AntigravityDriver.refreshModels")(
      function* () {
        const processScope = yield* Scope.make();
        yield* Effect.addFinalizer((exit) => Scope.close(processScope, exit));
        yield* authFlow
          .withProcess(
            Scope.close(processScope, Exit.void),
            Effect.gen(function* () {
              const runtime = yield* makeDisposableRuntime();
              const started = yield* runtime.start();
              yield* publishCatalog(started, runtime);
            }),
          )
          .pipe(Effect.provideService(Scope.Scope, processScope));
      },
      Effect.scoped,
      Effect.timeoutOrElse({
        duration: "90 seconds",
        orElse: () =>
          Effect.fail(
            new ProviderDriverError({
              driver: DRIVER,
              instanceId,
              detail: "Antigravity model refresh timed out. Try again or check Google sign-in.",
            }),
          ),
      }),
      Effect.tapError((cause) =>
        isAntigravitySignInRequiredError(cause)
          ? provider.onAuthRequired
          : // The health check reports setup failures too, so re-run it to put this one on the card.
            cause._tag === "ProviderSetupError"
            ? provider.snapshot.refresh
            : Effect.void,
      ),
      Effect.mapError((cause) =>
        cause._tag === "ProviderDriverError"
          ? cause
          : new ProviderDriverError({
              driver: DRIVER,
              instanceId,
              detail: isAntigravitySignInRequiredError(cause)
                ? "Sign in to Antigravity in provider settings before refreshing models."
                : cause._tag === "ProviderSetupError" &&
                    (cause.operation === "configure" ||
                      cause.operation === "resolve" ||
                      cause.operation === "runtime" ||
                      cause.operation === "start")
                  ? cause.detail
                  : cause._tag === "AcpTransportError" &&
                      isProviderSetupError(cause.cause) &&
                      cause.cause.operation === "runtime"
                    ? cause.cause.detail
                    : refreshFailureDetail(cause),
              cause,
            }),
      ),
    );

    if (fleet !== undefined) {
      // The fleet's readings show here as this machine's own reads would; the latest also answers
      // the next follower probe.
      yield* fleet.followed(instanceId).pipe(
        Stream.runForEach((reading) =>
          Ref.set(followedLimits, reading.limits).pipe(
            Effect.andThen(provider.showFleetReading(reading.limits)),
          ),
        ),
        Effect.ignoreCause({ log: true }),
        Effect.forkScoped,
      );
      // Fleet demand on the reader: within the read interval its latest reading answers.
      yield* fleet.demands(instanceId).pipe(
        Stream.runForEach((urgent) => readForFleet(fleet, urgent ? 0 : FLEET_READ_INTERVAL_MS)),
        Effect.ignoreCause({ log: true }),
        Effect.forkScoped,
      );
    }

    return {
      instanceId,
      driverKind: DRIVER,
      continuationIdentity,
      displayName,
      accentColor,
      enabled,
      snapshot:
        fleet === undefined
          ? provider.snapshot
          : {
              ...provider.snapshot,
              // A user's refresh on a follower asks the reader urgently and shows its answer.
              refreshUsage: Effect.fn("AntigravityDriver.refreshUsage")(function* (options?: {
                readonly fresh?: boolean;
              }) {
                if (
                  settings.enabled &&
                  options?.fresh === true &&
                  (yield* fleet.role(instanceId)) === "follow"
                ) {
                  const answered = yield* fleet.request(instanceId, {
                    urgent: true,
                    capable: yield* canRead,
                  });
                  if (answered !== undefined) yield* provider.showFleetReading(answered.limits);
                  return;
                }
                yield* provider.snapshot.refreshUsage?.(options) ?? Effect.void;
              }),
            },
      snapshotForCwd: (cwd) =>
        !enabled
          ? provider.snapshot.getSnapshot
          : discoverAntigravitySkills({ cwd, profileDirectory }).pipe(
              Effect.provideService(FileSystem.FileSystem, fileSystem),
              Effect.provideService(Path.Path, path),
              Effect.flatMap((skills) => provider.snapshotForCwd(cwd, skills)),
              Effect.mapError(
                (cause) =>
                  new ProviderDriverError({
                    driver: DRIVER,
                    instanceId,
                    detail: "Could not read Antigravity workspace skills.",
                    cause,
                  }),
              ),
            ),
      orchestrationAdapter,
      textGeneration,
      // An idle warm judge session keeps the old binary running.
      beforeUpdate: Effect.flatten(Ref.get(closeJudgeSessions)),
      auth: authFlow.controller,
      refreshModels,
    } satisfies ProviderInstance;
  }),
};
