import { ProviderDriverKind } from "@t3tools/contracts";
import { readCustomModelEntries } from "@t3tools/shared/model";
import * as HostProcess from "@t3tools/shared/HostProcess";
import { resolveSelfInvocation, type SelfInvocation } from "@t3tools/shared/nodeRuntime";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import type * as EffectAcpSchema from "effect-acp/compat";
import * as EffectAcpErrors from "effect-acp/errors";

import * as McpProviderSessions from "@t3tools/provider-core/server/McpProviderSessions";
import * as ProviderContinuationRequests from "@t3tools/provider-core/server/ProviderContinuationRequests";
import * as ProviderHost from "@t3tools/provider-core/server/ProviderHost";
import * as ProviderEventLoggers from "@t3tools/provider-core/server/ProviderEventLoggers";
import { mergeProviderInstanceEnvironment } from "@t3tools/provider-core/server/instanceEnvironment";
import * as IdAllocator from "@t3tools/provider-core/server/IdAllocator";
import { makeProviderFailure } from "@t3tools/provider-core/server/failure";
import {
  ProviderAdapterDriverCreateError,
  type ProviderAdapterDriver,
  type ProviderAdapterDriverCreateInput,
} from "@t3tools/provider-core/server/adapterDriver";
import type * as AcpSessionRuntime from "@t3tools/provider-acp/server/AcpSessionRuntime";
import { makeAcpNativeLoggerFactory } from "@t3tools/provider-acp/server/nativeLogging";
import {
  AcpProviderCapabilitiesV2,
  makeAcpAdapterV2,
  type AcpAdapterV2Flavor,
  type AcpAdapterV2RuntimeInput,
} from "@t3tools/provider-acp/server/adapter";

import { LocalAcpSettings } from "../settings.ts";
import { makeLocalAcpRuntime, resolveLocalAcpSpawn } from "./launch.ts";
import {
  localAcpLiveCatalogKey,
  normalizeLocalAcpCommands,
  normalizeLocalAcpLiveConfiguration,
  type LocalAcpAvailableCommands,
  type LocalAcpLiveConfiguration,
} from "./probe.ts";

const LOCAL_ACP_PROVIDER = ProviderDriverKind.make("localAcp");

const DEFAULT_LOCAL_ACP_SETTINGS = Schema.decodeSync(LocalAcpSettings)({});
const isAcpRequestError = Schema.is(EffectAcpErrors.AcpRequestError);

/** What the instance's sessions report, so its provider snapshot can follow them. */
interface LocalAcpSessionReports {
  readonly onAvailableCommands: (commands: LocalAcpAvailableCommands) => Effect.Effect<void>;
  readonly onLiveConfiguration: (configuration: LocalAcpLiveConfiguration) => Effect.Effect<void>;
}

interface LocalAcpAdapterV2Options {
  readonly instanceId: Parameters<typeof makeAcpAdapterV2>[0]["instanceId"];
  readonly settings: LocalAcpSettings;
  readonly environment: NodeJS.ProcessEnv;
  readonly selfInvocation: SelfInvocation;
  readonly sessionReports?: LocalAcpSessionReports;
  readonly nativeLogging?: Parameters<typeof makeAcpAdapterV2>[0]["nativeLogging"];
  readonly continuationRequests?: Parameters<typeof makeAcpAdapterV2>[0]["continuationRequests"];
}

function localAcpPromptFailure(cause: unknown) {
  return makeProviderFailure({
    cause,
    ...(isAcpRequestError(cause)
      ? { message: cause.errorMessage, code: String(cause.code), class: "provider_error" as const }
      : { class: "provider_error" as const }),
  });
}

// Hermes replies on the root session when a background process it started exits; no prompt
// response follows, so the continuation ends on the deferred-finalize debounce. It may run
// through a wrapper, so only its initialize reply identifies it.
const isHermes = (
  initializeResult: AcpSessionRuntime.AcpSessionRuntimeStartResult["initializeResult"],
) => initializeResult.agentInfo?.name === "hermes-agent";

const makeLocalAcpAdapterV2 = Effect.fn("makeLocalAcpAdapterV2")(function* (
  options: LocalAcpAdapterV2Options,
) {
  const path = yield* Path.Path;
  const makeRuntime = (
    input: AcpAdapterV2RuntimeInput,
  ): Effect.Effect<
    AcpSessionRuntime.AcpSessionRuntime["Service"],
    EffectAcpErrors.AcpError,
    ChildProcessSpawner.ChildProcessSpawner | SecureRandom.SecureRandom | Scope.Scope
  > =>
    Effect.gen(function* () {
      const { processEnvironment, ...runtimeInput } = input;
      const spawn = yield* resolveLocalAcpSpawn(
        options.settings,
        input.cwd,
        options.environment,
      ).pipe(
        Effect.provideService(Path.Path, path),
        Effect.mapError(
          (cause) =>
            new EffectAcpErrors.AcpSpawnError({
              command: options.settings.commandPath || LOCAL_ACP_PROVIDER,
              cause,
            }),
        ),
      );
      return yield* makeLocalAcpRuntime({
        ...runtimeInput,
        spawn:
          processEnvironment === undefined
            ? spawn
            : { ...spawn, env: { ...spawn.env, ...processEnvironment } },
        ...(options.settings.authMethodId ? { authMethodId: options.settings.authMethodId } : {}),
        customModels: readCustomModelEntries(options.settings.customModels).map(
          (entry) => entry.slug,
        ),
      });
    });
  const reports = options.sessionReports;
  const flavor: AcpAdapterV2Flavor = {
    driver: LOCAL_ACP_PROVIDER,
    capabilities: AcpProviderCapabilitiesV2,
    customModels: readCustomModelEntries(options.settings.customModels).map((entry) => entry.slug),
    compactViaAdvertisedCommand: true,
    promptFailure: localAcpPromptFailure,
    enablePostSettleContinuation: isHermes,
    deferFinalizeForBackgroundWork: isHermes,
    makeRuntime,
    ...(reports === undefined
      ? {}
      : {
          onAvailableCommandsUpdate: (commands: ReadonlyArray<EffectAcpSchema.AvailableCommand>) =>
            reports.onAvailableCommands(normalizeLocalAcpCommands(commands)),
          onSessionConfigurationUpdate: (configOptions, modeState, modelState, updateOptions) => {
            const normalized = normalizeLocalAcpLiveConfiguration(
              configOptions,
              modeState,
              modelState,
            );
            const catalogKey = localAcpLiveCatalogKey(normalized);
            const includeCatalog =
              catalogKey.length > 0 && catalogKey !== updateOptions?.lastCatalogKey;
            const published = includeCatalog
              ? normalized
              : normalizeLocalAcpLiveConfiguration(configOptions, modeState, modelState, {
                  includeCatalog: false,
                });
            return reports
              .onLiveConfiguration(published)
              .pipe(Effect.as(catalogKey.length > 0 ? catalogKey : null));
          },
        }),
  };
  return yield* makeAcpAdapterV2({
    instanceId: options.instanceId,
    flavor,
    selfInvocation: options.selfInvocation,
    ...(options.continuationRequests === undefined
      ? {}
      : { continuationRequests: options.continuationRequests }),
    ...(options.nativeLogging === undefined ? {} : { nativeLogging: options.nativeLogging }),
  });
});

export type LocalAcpAdapterV2DriverEnv =
  | ChildProcessSpawner.ChildProcessSpawner
  | SecureRandom.SecureRandom
  | FileSystem.FileSystem
  | IdAllocator.IdAllocatorV2
  | Path.Path
  | McpProviderSessions.McpProviderSessions
  | ProviderEventLoggers.ProviderEventLoggers
  | ProviderHost.ProviderHost;

/** Builds the adapter with the instance's session reports, which only its driver can receive. */
export const createLocalAcpAdapterV2 = Effect.fn("createLocalAcpAdapterV2")(
  function* (
    input: ProviderAdapterDriverCreateInput<LocalAcpSettings>,
    sessionReports: LocalAcpSessionReports | undefined,
  ) {
    const hostEnvironment = yield* HostProcess.Environment;
    const selfInvocation = yield* resolveSelfInvocation();
    const providerEventLoggers = yield* ProviderEventLoggers.ProviderEventLoggers;
    const makeNativeLogger = yield* makeAcpNativeLoggerFactory();
    return yield* makeLocalAcpAdapterV2({
      instanceId: input.instanceId,
      settings: { ...input.config, enabled: input.enabled },
      environment: yield* mergeProviderInstanceEnvironment(input.environment, hostEnvironment),
      selfInvocation,
      ...(sessionReports === undefined ? {} : { sessionReports }),
      continuationRequests: yield* ProviderContinuationRequests.ProviderContinuationRequests,
      nativeLogging: (threadId) =>
        makeNativeLogger({
          nativeEventLogger: providerEventLoggers.native,
          provider: LOCAL_ACP_PROVIDER,
          threadId,
        }),
    });
  },
  (effect, input) =>
    effect.pipe(
      Effect.mapError(
        (cause) =>
          new ProviderAdapterDriverCreateError({
            driver: LOCAL_ACP_PROVIDER,
            instanceId: input.instanceId,
            detail: "Failed to create the local ACP adapter.",
            cause,
          }),
      ),
    ),
);

export const LocalAcpAdapterV2Driver: ProviderAdapterDriver<
  LocalAcpSettings,
  LocalAcpAdapterV2DriverEnv
> = {
  driverKind: LOCAL_ACP_PROVIDER,
  configSchema: LocalAcpSettings,
  defaultConfig: (): LocalAcpSettings => DEFAULT_LOCAL_ACP_SETTINGS,
  create: (input) => createLocalAcpAdapterV2(input, undefined),
};
