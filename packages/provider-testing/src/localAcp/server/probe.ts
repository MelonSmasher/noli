import { resolveProviderProbeTimeoutMs } from "@noli/provider-core/server/snapshotProbe";
import {
  ACP_LEGACY_SESSION_CURSOR_MAX_LENGTH,
  ACP_SESSION_CURSOR_MAX_LENGTH,
  AcpListProvidersResult,
  AcpOperationError,
  type AcpListSessionsResult,
  AcpProbeResult,
  type AcpProbeAuthMethod,
  type AcpProbeModel,
  type ProviderInstanceId,
  type ServerProviderSkill,
  type ServerProviderSlashCommand,
} from "@noli/contracts";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Ref from "effect/Ref";
import * as Result from "effect/Result";
import type * as Scope from "effect/Scope";
import type * as EffectAcpErrors from "effect-acp/errors";
import type * as EffectAcpSchema from "effect-acp/compat";

import {
  findModelConfigOption,
  parseSessionModeState,
} from "@noli/provider-acp/server/runtimeModel";
import {
  acpProviderOptionDescriptors,
  flattenSelectChoices,
  isAcpThoughtLevelOption,
} from "@noli/provider-acp/server/sessionConfig";
import type * as AcpSessionRuntime from "@noli/provider-acp/server/AcpSessionRuntime";

import type { LocalAcpSettings } from "@noli/provider-core/localAcp/settings";
import { makeLocalAcpRuntime, resolveLocalAcpSpawn } from "./launch.ts";

const MAX_AUTH_METHODS = 32;
const MAX_MODELS = 256;
const MAX_ID_LENGTH = 128;
const MAX_NAME_LENGTH = 160;
const MAX_DESCRIPTION_LENGTH = 1_024;
const PROBE_TIMEOUT_MS = 60_000;
// Agents that load their catalog or many skills on startup advertise them after session setup.
// The probe session is deleted afterwards, so anything later is lost until a turn runs.
const COMMAND_ADVERTISEMENT_GRACE = "5 seconds";
const MODEL_ADVERTISEMENT_GRACE = "5 seconds";
const PROBE_SESSION_DELETE_TIMEOUT = "5 seconds";
const MANAGEMENT_TIMEOUT = Duration.seconds(60);

const boundedText = (value: string, maximumLength: number): string =>
  value.trim().slice(0, maximumLength);

const boundedOpaqueValue = (value: string, maximumLength: number): string | undefined =>
  value.length > 0 && value === value.trim() && value.length <= maximumLength ? value : undefined;

const boundedNonBlankPath = (value: string, maximumLength: number): string | undefined =>
  value.length <= maximumLength && value.trim().length > 0 ? value : undefined;

/**
 * The session's reasoning option with the levels a model advertises in `_meta`, in the
 * shape Grok uses. Null when the model has none, undefined when it says nothing.
 */
function advertisedReasoningEffort(
  option: EffectAcpSchema.SessionConfigOption | undefined,
  meta: Readonly<Record<string, unknown>> | null | undefined,
): AcpProbeModel["reasoningEffort"] {
  if (option?.type !== "select" || meta == null) return undefined;
  if (meta.supportsReasoningEffort === false) return null;
  if (!Array.isArray(meta.reasoningEfforts)) return undefined;
  const options = meta.reasoningEfforts.flatMap((level: unknown) =>
    typeof level === "object" &&
    level !== null &&
    "value" in level &&
    typeof level.value === "string"
      ? [
          {
            value: level.value,
            name: "label" in level && typeof level.label === "string" ? level.label : level.value,
          },
        ]
      : [],
  );
  const currentValue = typeof meta.reasoningEffort === "string" ? meta.reasoningEffort : "";
  return (
    acpProviderOptionDescriptors({
      configOptions: [{ ...option, options, currentValue }],
      modeState: undefined,
    })[0] ?? null
  );
}

function normalizeLocalAcpWebUrl(value: string): string | undefined {
  if (value.length > 2_048 || !URL.canParse(value)) return undefined;
  const url = new URL(value);
  return url.protocol === "https:" || url.protocol === "http:" ? url.href : undefined;
}

function normalizedModel(id: string, candidate: AcpProbeModel): AcpProbeModel {
  return {
    id,
    name: boundedText(candidate.name, MAX_NAME_LENGTH) || id,
    description:
      candidate.description === null
        ? null
        : boundedText(candidate.description, MAX_DESCRIPTION_LENGTH) || null,
  };
}

function normalizeModels(
  candidates: ReadonlyArray<AcpProbeModel>,
  currentModelId: string | null,
): ReadonlyArray<AcpProbeModel> {
  const seen = new Set<string>();
  const models: Array<AcpProbeModel> = [];
  for (const candidate of candidates) {
    if (models.length === MAX_MODELS) break;
    const id = boundedOpaqueValue(candidate.id, MAX_ID_LENGTH);
    if (id === undefined || seen.has(id)) continue;
    seen.add(id);
    models.push(normalizedModel(id, candidate));
  }
  // Keep the running model visible even when its advertised position exceeds the cap.
  if (currentModelId !== null && models.length === MAX_MODELS && !seen.has(currentModelId)) {
    const current = candidates.find((candidate) => candidate.id === currentModelId);
    if (current !== undefined) {
      models[MAX_MODELS - 1] = normalizedModel(currentModelId, current);
    }
  }
  return models;
}

export function normalizeLocalAcpAuthMethods(
  methods: ReadonlyArray<EffectAcpSchema.AuthMethod> | undefined,
): ReadonlyArray<AcpProbeAuthMethod> {
  const normalized: Array<AcpProbeAuthMethod> = [];
  for (const method of methods ?? []) {
    const id = boundedOpaqueValue(method.id, MAX_ID_LENGTH);
    if (id === undefined) continue;
    const type = method.type ?? "agent";
    const envVarNames =
      type === "env_var" && "vars" in method
        ? method.vars
            .flatMap((variable) => {
              const name = boundedOpaqueValue(variable.name, MAX_ID_LENGTH);
              return name === undefined ? [] : [name];
            })
            .slice(0, 16)
        : [];
    const link =
      type === "env_var" && "link" in method && method.link
        ? normalizeLocalAcpWebUrl(method.link)
        : undefined;
    normalized.push({
      id,
      name: boundedText(method.name, MAX_NAME_LENGTH) || id,
      description:
        method.description == null
          ? null
          : boundedText(method.description, MAX_DESCRIPTION_LENGTH) || null,
      type,
      ...(envVarNames.length > 0 ? { envVarNames } : {}),
      ...(link === undefined ? {} : { link }),
    });
    if (normalized.length === MAX_AUTH_METHODS) break;
  }
  return normalized;
}

export interface LocalAcpAvailableCommands {
  readonly slashCommands: ReadonlyArray<ServerProviderSlashCommand>;
  readonly skills: ReadonlyArray<ServerProviderSkill>;
}

export interface LocalAcpLiveConfiguration {
  readonly models: ReadonlyArray<AcpProbeModel>;
  readonly currentModelId: string | null;
  readonly configOptions: AcpProbeResult["configOptions"];
  readonly modelOptionIds?: NonNullable<AcpProbeResult["modelOptionIds"]>;
  // A single model from an explicit select is the agent's deliberate catalog
  // (e.g. an entitlement change), not a cold-start placeholder.
  readonly modelsFromModelSelect?: boolean;
}

export function localAcpLiveCatalogKey(
  configuration: Pick<LocalAcpLiveConfiguration, "models" | "modelsFromModelSelect">,
): string {
  if (configuration.models.length === 0) return "";
  return `${configuration.modelsFromModelSelect ? "select" : "list"}:${configuration.models
    .map((model) => `${model.id}\0${model.name}`)
    .join("\u001f")}`;
}

export function normalizeLocalAcpLiveConfiguration(
  configOptions: ReadonlyArray<EffectAcpSchema.SessionConfigOption>,
  modeState?: Parameters<typeof acpProviderOptionDescriptors>[0]["modeState"],
  modelState?: EffectAcpSchema.SessionModelState | null,
  options?: { readonly includeCatalog?: boolean },
): LocalAcpLiveConfiguration {
  const modelOption = findModelConfigOption(configOptions);
  const currentModelId =
    modelOption?.type === "select" ? modelOption.currentValue : modelState?.currentModelId;
  const candidates =
    modelOption === undefined
      ? (modelState?.availableModels ?? []).map((model) => ({
          id: model.modelId,
          name: model.name,
          description: model.description ?? null,
        }))
      : flattenSelectChoices(modelOption.options).map((model) => ({
          id: model.value,
          name: model.name,
          description: model.description ?? null,
        }));
  const boundedCurrentModelId =
    currentModelId === undefined
      ? null
      : (boundedOpaqueValue(currentModelId, MAX_ID_LENGTH) ?? null);
  const effortOption =
    configOptions.find((option) => option.category === "thought_level") ??
    configOptions.find(isAcpThoughtLevelOption);
  const models = normalizeModels(candidates, boundedCurrentModelId).map((model) => {
    const reasoningEffort = advertisedReasoningEffort(
      effortOption,
      modelState?.availableModels.find((info) => info.modelId === model.id)?._meta,
    );
    return reasoningEffort === undefined ? model : { ...model, reasoningEffort };
  });
  const descriptors = acpProviderOptionDescriptors({ configOptions, modeState });
  const modelOptionIds = new Set(
    configOptions
      .filter((option) => isAcpThoughtLevelOption(option) || option.category === "model_config")
      .map((option) => option.id),
  );
  const includeCatalog = options?.includeCatalog !== false;
  return {
    models: includeCatalog ? models : [],
    currentModelId: models.some((model) => model.id === boundedCurrentModelId)
      ? boundedCurrentModelId
      : null,
    configOptions: descriptors,
    modelOptionIds: descriptors
      .filter((descriptor) => modelOptionIds.has(descriptor.id))
      .map((descriptor) => descriptor.id),
    modelsFromModelSelect: includeCatalog && modelOption !== undefined,
  };
}

function advertisesModelCatalog(
  configOptions: ReadonlyArray<EffectAcpSchema.SessionConfigOption> | null | undefined,
  modelState?: EffectAcpSchema.SessionModelState | null,
): boolean {
  const modelOption = findModelConfigOption(configOptions);
  return (
    (modelOption !== undefined && flattenSelectChoices(modelOption.options).length > 1) ||
    (modelState?.availableModels?.length ?? 0) > 1
  );
}

export function normalizeLocalAcpCommands(
  commands: ReadonlyArray<EffectAcpSchema.AvailableCommand>,
): LocalAcpAvailableCommands {
  const seen = new Set<string>();
  const slashCommands: Array<ServerProviderSlashCommand> = [];
  const skills: Array<ServerProviderSkill> = [];
  for (const command of commands) {
    const name = boundedOpaqueValue(command.name, MAX_ID_LENGTH);
    if (name === undefined) continue;
    const key = name.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    const description = boundedText(command.description, MAX_DESCRIPTION_LENGTH);
    const hint = command.input ? boundedText(command.input.hint, MAX_DESCRIPTION_LENGTH) : "";
    if (name.startsWith("$")) {
      const skillName = boundedOpaqueValue(name.slice(1), MAX_ID_LENGTH);
      if (skillName === undefined) continue;
      skills.push({
        name: skillName,
        ...(description ? { description } : {}),
        path: `acp://skill/${encodeURIComponent(skillName)}`,
        scope: "agent",
        enabled: true,
      });
    } else {
      slashCommands.push({
        name,
        ...(description ? { description } : {}),
        ...(hint ? { input: { hint } } : {}),
      });
    }
  }
  return { slashCommands, skills };
}

function localAcpProbeResult(
  instanceId: ProviderInstanceId,
  started: AcpSessionRuntime.AcpSessionRuntimeStartResult,
  liveConfiguration?: LocalAcpLiveConfiguration,
): AcpProbeResult {
  const configuration =
    liveConfiguration ??
    normalizeLocalAcpLiveConfiguration(
      started.sessionSetupResult.configOptions ?? [],
      parseSessionModeState(started.sessionSetupResult),
      started.sessionSetupResult.models,
    );
  return AcpProbeResult.make({
    instanceId,
    ready: true,
    ...(started.initializeResult.agentInfo?.version?.trim()
      ? { agentVersion: boundedText(started.initializeResult.agentInfo.version, MAX_ID_LENGTH) }
      : {}),
    authMethods: normalizeLocalAcpAuthMethods(started.initializeResult.authMethods),
    sessionManagement: {
      canList: started.initializeResult.agentCapabilities?.sessionCapabilities?.list != null,
      canLoad: started.initializeResult.agentCapabilities?.loadSession === true,
      canResume: started.initializeResult.agentCapabilities?.sessionCapabilities?.resume != null,
      canLogout: started.initializeResult.agentCapabilities?.auth?.logout != null,
      canDelete: started.initializeResult.agentCapabilities?.sessionCapabilities?.delete != null,
      canConfigureProviders: started.initializeResult.agentCapabilities?.providers != null,
    },
    ...configuration,
  });
}

export function localAcpProbeFailure(
  error: EffectAcpErrors.AcpError,
  authMethods: ReadonlyArray<AcpProbeAuthMethod> = [],
): AcpOperationError {
  const detail = error._tag === "AcpTransportError" && error.detail ? error.detail : error.message;
  const authenticationFailed =
    (error._tag === "AcpRequestError" && error.code === -32000) ||
    /\b(?:authenticat(?:e|ed|es|ing|ion)|credentials?|log(?:[\s-]+)?in)\b/iu.test(detail);
  return new AcpOperationError({
    reason: authenticationFailed ? "authentication_failed" : "probe_failed",
    message: authenticationFailed
      ? "The ACP agent could not complete authentication."
      : "The ACP agent could not create a test session.",
    cause: error,
    ...(authMethods.length > 0 ? { authMethods } : {}),
  });
}

export interface LocalAcpOperationInput {
  readonly instanceId: ProviderInstanceId;
  readonly settings: LocalAcpSettings;
  readonly cwd: string;
  readonly environment: NodeJS.ProcessEnv;
}

export interface LocalAcpConfigurationProbeResult {
  readonly probe: AcpProbeResult;
  readonly slashCommands: ReadonlyArray<ServerProviderSlashCommand>;
  readonly skills: ReadonlyArray<ServerProviderSkill>;
  readonly modelsFromModelSelect?: boolean;
}

/** Opens a disposable session to read the agent's models, options, commands and capabilities. */
export const probeLocalAcpConfiguration = Effect.fn("LocalAcpProbe.probeConfiguration")(
  function* (input: LocalAcpOperationInput) {
    const probeTimeoutMs = resolveProviderProbeTimeoutMs(
      "local_acp",
      PROBE_TIMEOUT_MS,
      input.environment,
    );
    const spawn = yield* resolveLocalAcpSpawn(input.settings, input.cwd, input.environment);

    return yield* Effect.gen(function* () {
      const authMethodsRef = yield* Ref.make<ReadonlyArray<AcpProbeAuthMethod>>([]);
      const runtime = yield* makeLocalAcpRuntime({
        spawn,
        cwd: input.cwd,
        clientCapabilities: {
          auth: { terminal: false },
          fs: { readTextFile: false, writeTextFile: false },
          terminal: false,
        },
        clientInfo: { name: "noli-code-provider-test", version: "0.0.0" },
        authenticateOnAuthRequired: false,
        onInitialized: (initializeResult) =>
          Ref.set(authMethodsRef, normalizeLocalAcpAuthMethods(initializeResult.authMethods)),
        ...(input.settings.authMethodId ? { authMethodId: input.settings.authMethodId } : {}),
      });
      const commandsRef = yield* Ref.make<LocalAcpAvailableCommands>({
        slashCommands: [],
        skills: [],
      });
      const commandsAdvertised = yield* Deferred.make<void>();
      const configOptionsRef = yield* Ref.make<
        ReadonlyArray<EffectAcpSchema.SessionConfigOption> | undefined
      >(undefined);
      const modelsAdvertised = yield* Deferred.make<void>();
      yield* runtime.handleSessionUpdate((notification) => {
        const update = notification.update;
        if (update.sessionUpdate === "available_commands_update") {
          return Ref.set(commandsRef, normalizeLocalAcpCommands(update.availableCommands)).pipe(
            Effect.andThen(Deferred.succeed(commandsAdvertised, undefined)),
            Effect.asVoid,
          );
        }
        if (update.sessionUpdate === "config_option_update") {
          return Ref.set(configOptionsRef, update.configOptions).pipe(
            Effect.andThen(
              advertisesModelCatalog(update.configOptions)
                ? Deferred.succeed(modelsAdvertised, undefined).pipe(Effect.asVoid)
                : Effect.void,
            ),
          );
        }
        return Effect.void;
      });
      const startResult = yield* Effect.result(runtime.start());
      if (Result.isFailure(startResult)) {
        return yield* localAcpProbeFailure(startResult.failure, yield* Ref.get(authMethodsRef));
      }
      const started = startResult.success;
      // Agents that persist sessions would otherwise keep one empty session per probe.
      // The runtime only sends session/delete when the agent advertises it.
      yield* Effect.addFinalizer(() =>
        runtime
          .deleteSession(started.sessionId)
          .pipe(Effect.timeoutOption(PROBE_SESSION_DELETE_TIMEOUT), Effect.ignore),
      );
      const hasInitialModels = advertisesModelCatalog(
        started.sessionSetupResult.configOptions,
        started.sessionSetupResult.models,
      );
      yield* Effect.all(
        [
          hasInitialModels
            ? Effect.void
            : Deferred.await(modelsAdvertised).pipe(
                Effect.timeoutOption(MODEL_ADVERTISEMENT_GRACE),
              ),
          Deferred.await(commandsAdvertised).pipe(
            Effect.timeoutOption(COMMAND_ADVERTISEMENT_GRACE),
          ),
        ],
        { concurrency: "unbounded" },
      );
      // config_option_update replaces the full option set, so an empty notice is authoritative.
      const liveConfiguration = normalizeLocalAcpLiveConfiguration(
        (yield* Ref.get(configOptionsRef)) ?? (yield* runtime.getConfigOptions),
        (yield* runtime.getModeState) ?? parseSessionModeState(started.sessionSetupResult),
        started.sessionSetupResult.models,
      );
      const commands = yield* Ref.get(commandsRef);
      return {
        probe: localAcpProbeResult(input.instanceId, started, liveConfiguration),
        slashCommands: commands.slashCommands,
        skills: commands.skills,
        modelsFromModelSelect: liveConfiguration.modelsFromModelSelect === true,
      } satisfies LocalAcpConfigurationProbeResult;
    }).pipe(
      Effect.timeoutOrElse({
        duration: probeTimeoutMs,
        orElse: () =>
          Effect.fail(
            new AcpOperationError({
              reason: "probe_failed",
              message: `The ACP agent did not create a test session within ${probeTimeoutMs / 1_000} seconds. Agent startup may be slow; this check retries on the next provider refresh.`,
            }),
          ),
      }),
    );
  },
  (effect) =>
    effect.pipe(
      Effect.mapError((error) =>
        error._tag === "AcpOperationError" ? error : localAcpProbeFailure(error),
      ),
      Effect.scoped,
    ),
);

/** A runtime for one management request; it starts no session until asked. */
export const makeLocalAcpManagementRuntime = Effect.fn("LocalAcpProbe.makeManagementRuntime")(
  function* (input: LocalAcpOperationInput) {
    const spawn = yield* resolveLocalAcpSpawn(input.settings, input.cwd, input.environment);
    return yield* makeLocalAcpRuntime({
      spawn,
      cwd: input.cwd,
      clientCapabilities: {
        auth: { terminal: false },
        fs: { readTextFile: false, writeTextFile: false },
        terminal: false,
      },
      clientInfo: { name: "noli-code-session-manager", version: "0.0.0" },
      authenticateOnAuthRequired: false,
      ...(input.settings.authMethodId ? { authMethodId: input.settings.authMethodId } : {}),
    });
  },
);

type ManagementOperation =
  | "list"
  | "delete"
  | "providers_list"
  | "providers_set"
  | "providers_disable"
  | "logout";

function managementFailure(
  operation: ManagementOperation,
  error: EffectAcpErrors.AcpError | AcpOperationError,
): AcpOperationError {
  if (error._tag === "AcpOperationError") return error;
  if (error._tag === "AcpRequestError" && error.code === -32601) {
    if (operation === "list") {
      return new AcpOperationError({
        reason: "session_list_unsupported",
        message: "The ACP agent does not advertise session listing.",
        cause: error,
      });
    }
    if (operation === "delete") {
      return new AcpOperationError({
        reason: "session_delete_unsupported",
        message: "The ACP agent does not advertise session deletion.",
        cause: error,
      });
    }
    if (operation.startsWith("providers_")) {
      return new AcpOperationError({
        reason: "providers_unsupported",
        message: "The ACP agent does not advertise provider configuration.",
        cause: error,
      });
    }
    return new AcpOperationError({
      reason: "logout_unsupported",
      message: "The ACP agent does not advertise logout.",
      cause: error,
    });
  }
  const classified = localAcpProbeFailure(error);
  if (classified.reason === "authentication_failed") return classified;
  const failure =
    operation === "delete"
      ? { reason: "session_delete_failed" as const, message: "Could not delete the ACP session." }
      : operation === "providers_list"
        ? { reason: "providers_list_failed" as const, message: "Could not list ACP providers." }
        : operation === "providers_set" || operation === "providers_disable"
          ? {
              reason: "provider_configuration_failed" as const,
              message: "Could not update the ACP provider configuration.",
            }
          : undefined;
  return failure === undefined ? classified : new AcpOperationError({ ...failure, cause: error });
}

const managed =
  (
    operation: ManagementOperation,
    timeout: { readonly reason: AcpOperationError["reason"]; readonly message: string },
  ) =>
  <A, R>(
    effect: Effect.Effect<A, EffectAcpErrors.AcpError | AcpOperationError, R>,
  ): Effect.Effect<A, AcpOperationError, Exclude<R, Scope.Scope>> =>
    effect.pipe(
      Effect.scoped,
      Effect.timeoutOrElse({
        duration: MANAGEMENT_TIMEOUT,
        orElse: () => Effect.fail(new AcpOperationError(timeout)),
      }),
      Effect.mapError((error) => managementFailure(operation, error)),
    );

export const listLocalAcpSessions = Effect.fn("LocalAcpProbe.listSessions")(
  function* (input: LocalAcpOperationInput & { readonly cursor?: string }) {
    const runtime = yield* makeLocalAcpManagementRuntime(input);
    const initialized = yield* runtime.initialize();
    const listed = yield* runtime.listSessions(input.cursor);
    // Cursors are opaque, so one that does not fit is rejected rather than altered or dropped.
    if ((listed.nextCursor?.length ?? 0) > ACP_SESSION_CURSOR_MAX_LENGTH) {
      return yield* new AcpOperationError({
        reason: "probe_failed",
        message: "The ACP agent returned a session page cursor that is too long.",
      });
    }
    const sessions = listed.sessions.flatMap((session) => {
      const sessionId = boundedOpaqueValue(session.sessionId, 1_024);
      const cwd = boundedNonBlankPath(session.cwd, 4_096);
      if (sessionId === undefined || cwd === undefined) return [];
      return [
        {
          sessionId,
          cwd,
          additionalDirectories: (session.additionalDirectories ?? [])
            .flatMap((directory) => {
              const path = boundedNonBlankPath(directory, 4_096);
              return path === undefined ? [] : [path];
            })
            .slice(0, 32),
          title:
            session.title === undefined || session.title === null
              ? null
              : boundedText(session.title, 1_024) || null,
          updatedAt:
            session.updatedAt === undefined || session.updatedAt === null
              ? null
              : boundedText(session.updatedAt, 128) || null,
          importedThreadId: null,
        },
      ];
    });
    // ACP marks a later page by the presence of `nextCursor`, so an empty one still continues.
    const nextCursor = listed.nextCursor ?? null;
    const isLong = nextCursor !== null && nextCursor.length > ACP_LEGACY_SESSION_CURSOR_MAX_LENGTH;
    // Uncapped: the driver's session pages split a large agent page into list results.
    const result: AcpListSessionsResult = {
      sessions,
      nextCursor: isLong ? null : nextCursor,
      ...(isLong ? { longNextCursor: nextCursor } : {}),
      canLoad: initialized.agentCapabilities?.loadSession === true,
      canResume: initialized.agentCapabilities?.sessionCapabilities?.resume != null,
      canDelete: initialized.agentCapabilities?.sessionCapabilities?.delete != null,
    };
    return result;
  },
  managed("list", { reason: "probe_failed", message: "The ACP session list request timed out." }),
);

export const deleteLocalAcpSession = Effect.fn("LocalAcpProbe.deleteSession")(
  function* (input: LocalAcpOperationInput & { readonly sessionId: string }) {
    const runtime = yield* makeLocalAcpManagementRuntime(input);
    yield* runtime.deleteSession(input.sessionId);
  },
  managed("delete", {
    reason: "session_delete_failed",
    message: "The ACP session delete request timed out.",
  }),
);

export const listLocalAcpProviders = Effect.fn("LocalAcpProbe.listProviders")(
  function* (input: LocalAcpOperationInput) {
    const runtime = yield* makeLocalAcpManagementRuntime(input);
    const listed = yield* runtime.listProviders;
    return AcpListProvidersResult.make({
      providers: listed.providers.slice(0, 64).flatMap((provider) => {
        const providerId = boundedOpaqueValue(provider.providerId, 256);
        if (providerId === undefined) return [];
        const supported = provider.supported
          .flatMap((protocol) => {
            const value = boundedOpaqueValue(protocol, 64);
            return value === undefined ? [] : [value];
          })
          .slice(0, 16);
        const current = provider.current;
        const currentApiType =
          current == null ? undefined : boundedOpaqueValue(current.apiType, 64);
        const currentBaseUrl =
          current == null ? undefined : normalizeLocalAcpWebUrl(current.baseUrl);
        return [
          {
            providerId,
            supported,
            required: provider.required,
            current:
              currentApiType === undefined || currentBaseUrl === undefined
                ? null
                : { apiType: currentApiType, baseUrl: currentBaseUrl },
          },
        ];
      }),
    });
  },
  managed("providers_list", {
    reason: "providers_list_failed",
    message: "The ACP provider list request timed out.",
  }),
);

export const setLocalAcpProvider = Effect.fn("LocalAcpProbe.setProvider")(
  function* (input: LocalAcpOperationInput & EffectAcpSchema.SetProviderRequest) {
    const runtime = yield* makeLocalAcpManagementRuntime(input);
    yield* runtime.setProvider({
      providerId: input.providerId,
      apiType: input.apiType,
      baseUrl: input.baseUrl,
      ...(input.headers === undefined ? {} : { headers: input.headers }),
    });
  },
  managed("providers_set", {
    reason: "provider_configuration_failed",
    message: "The ACP provider configuration request timed out.",
  }),
);

export const disableLocalAcpProvider = Effect.fn("LocalAcpProbe.disableProvider")(
  function* (input: LocalAcpOperationInput & { readonly providerId: string }) {
    const runtime = yield* makeLocalAcpManagementRuntime(input);
    yield* runtime.disableProvider(input.providerId);
  },
  managed("providers_disable", {
    reason: "provider_configuration_failed",
    message: "The ACP provider disable request timed out.",
  }),
);

export const logoutLocalAcp = Effect.fn("LocalAcpProbe.logout")(
  function* (input: LocalAcpOperationInput) {
    const runtime = yield* makeLocalAcpManagementRuntime(input);
    yield* runtime.logout;
  },
  managed("logout", { reason: "probe_failed", message: "The ACP logout request timed out." }),
);
