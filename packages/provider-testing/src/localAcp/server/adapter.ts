import { ProviderDriverKind } from "@noli/contracts";
import { readCustomModelEntries } from "@noli/shared/model";
import * as HostProcess from "@noli/shared/HostProcess";
import { resolveSelfInvocation, type SelfInvocation } from "@noli/shared/nodeRuntime";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import type * as EffectAcpSchema from "effect-acp/compat";
import * as EffectAcpErrors from "effect-acp/errors";

import * as McpProviderSessions from "@noli/provider-core/server/McpProviderSessions";
import * as ProviderContinuationRequests from "@noli/provider-core/server/ProviderContinuationRequests";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as ProviderEventLoggers from "@noli/provider-core/server/ProviderEventLoggers";
import { stripAppImageRuntimeEnv } from "@noli/shared/appImageRuntimeEnv";
import * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import { makeProviderFailure } from "@noli/provider-core/server/failure";
import {
  ProviderAdapterDriverCreateError,
  type ProviderAdapterDriver,
  type ProviderAdapterDriverCreateInput,
} from "@noli/provider-core/server/adapterDriver";
import type * as AcpSessionRuntime from "@noli/provider-acp/server/AcpSessionRuntime";
import { makeAcpNativeLoggerFactory } from "@noli/provider-acp/server/nativeLogging";
import {
  AcpProviderCapabilities,
  makeAcpAdapter,
  type AcpAdapterFlavor,
  type AcpAdapterRuntimeInput,
} from "@noli/provider-acp/server/adapter";

import type { LocalAcpSettings } from "@noli/provider-core/localAcp/settings";
import { makeLocalAcpRuntime, resolveLocalAcpSpawn } from "./launch.ts";
import {
  localAcpLiveCatalogKey,
  normalizeLocalAcpCommands,
  normalizeLocalAcpLiveConfiguration,
  type LocalAcpAvailableCommands,
  type LocalAcpLiveConfiguration,
} from "./probe.ts";

const LOCAL_ACP_PROVIDER = ProviderDriverKind.make("localAcp");

const isAcpRequestError = Schema.is(EffectAcpErrors.AcpRequestError);

/** What the instance's sessions report, so its provider snapshot can follow them. */
interface LocalAcpSessionReports {
  readonly onAvailableCommands: (commands: LocalAcpAvailableCommands) => Effect.Effect<void>;
  readonly onLiveConfiguration: (configuration: LocalAcpLiveConfiguration) => Effect.Effect<void>;
}

interface LocalAcpAdapterOptions {
  readonly instanceId: Parameters<typeof makeAcpAdapter>[0]["instanceId"];
  readonly settings: LocalAcpSettings;
  readonly environment: NodeJS.ProcessEnv;
  readonly selfInvocation: SelfInvocation;
  readonly sessionReports?: LocalAcpSessionReports;
  readonly nativeLogging?: Parameters<typeof makeAcpAdapter>[0]["nativeLogging"];
  readonly continuationRequests?: Parameters<typeof makeAcpAdapter>[0]["continuationRequests"];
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

const makeLocalAcpAdapter = Effect.fn("makeLocalAcpAdapter")(function* (
  options: LocalAcpAdapterOptions,
) {
  const path = yield* Path.Path;
  const makeRuntime = (
    input: AcpAdapterRuntimeInput,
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
  const flavor: AcpAdapterFlavor = {
    driver: LOCAL_ACP_PROVIDER,
    capabilities: AcpProviderCapabilities,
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
  return yield* makeAcpAdapter({
    instanceId: options.instanceId,
    flavor,
    selfInvocation: options.selfInvocation,
    ...(options.continuationRequests === undefined
      ? {}
      : { continuationRequests: options.continuationRequests }),
    ...(options.nativeLogging === undefined ? {} : { nativeLogging: options.nativeLogging }),
  });
});

export type LocalAcpAdapterDriverEnv =
  | ChildProcessSpawner.ChildProcessSpawner
  | SecureRandom.SecureRandom
  | FileSystem.FileSystem
  | IdAllocator.IdAllocatorV2
  | Path.Path
  | McpProviderSessions.McpProviderSessions
  | ProviderEventLoggers.ProviderEventLoggers
  | ProviderHost.ProviderHost;

/** Builds the adapter with the instance's session reports, which only its driver can receive. */
export const createLocalAcpAdapter = Effect.fn("createLocalAcpAdapter")(
  function* (
    input: ProviderAdapterDriverCreateInput<LocalAcpSettings>,
    sessionReports: LocalAcpSessionReports | undefined,
  ) {
    const hostEnvironment = yield* HostProcess.Environment;
    const selfInvocation = yield* resolveSelfInvocation();
    const providerEventLoggers = yield* ProviderEventLoggers.ProviderEventLoggers;
    const makeNativeLogger = yield* makeAcpNativeLoggerFactory();
    return yield* makeLocalAcpAdapter({
      instanceId: input.instanceId,
      settings: { ...input.config, enabled: input.enabled },
      environment: stripAppImageRuntimeEnv(hostEnvironment),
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

export const LocalAcpAdapterDriver: ProviderAdapterDriver<
  LocalAcpSettings,
  LocalAcpAdapterDriverEnv
> = {
  create: (input) => createLocalAcpAdapter(input, undefined),
};
