import { defaultForgeAccount } from "./sourceControl/accountRouting.ts";
import {
  writeProvider,
  writeRevision,
  forgeScopePatch,
  profileHome,
  credentialFields,
  validProfileBindings,
} from "./sourceControl/profileEnvironment.ts";
import {
  type AccountId,
  type AccountRecord,
  type AccountScope,
  DEFAULT_SERVER_SETTINGS,
  type DockerPolicy,
  type McpServerName,
  type McpServerProjectOverride,
  ModelSelection,
  ProjectId,
  ProjectScript,
  PROVIDER_DISPLAY_NAMES,
  keepUnknownOverrideKeys,
  ProjectSettingsOverrides,
  type ProviderInstanceConfig,
  type ProviderInstanceMutation,
  defaultInstanceIdForDriver,
  isProviderDriverKind,
  ProviderDriverKind,
  ProviderInstanceId,
  resolveProviderInstanceEnabled,
  ResponseStreamingMode,
  RoutingPolicy,
  ServerSettings,
  ServerSettingsError,
  type SourceControlLoginKind,
  type ServerSettingsPatch,
  type ManagedPolicySummary,
  globalIdleCompaction,
  isSecretReference,
  type SecretReference,
  withIdleCompaction,
} from "@noli/contracts";
import * as Cache from "effect/Cache";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Equal from "effect/Equal";
import * as Effect from "effect/Effect";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Predicate from "effect/Predicate";
import * as PubSub from "effect/PubSub";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as SchemaTransformation from "effect/SchemaTransformation";
import * as Semaphore from "effect/Semaphore";
import * as Queue from "effect/Queue";

import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as SqlClient from "effect/sql/SqlClient";
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import { redactConfiguredUrl } from "@noli/shared/httpObservability";
import { resolveSymlinkTarget } from "@noli/shared/symlink";
import { isAgentMcpServerOff } from "@noli/shared/agentTools";
import * as ServerConfig from "./config.ts";
import { type DeepPartial, deepMerge } from "@noli/shared/Struct";
import { fromJsonStringPretty, fromLenientJson } from "@noli/shared/schemaJson";
import {
  applyServerSettingsPatch,
  deriveLegacyProjectOverrides,
  fallbackTextGenerationModelSelection,
  isModelSelectionProviderEnabled,
} from "@noli/shared/serverSettings";
import * as ServerSecretStore from "./auth/ServerSecretStore.ts";
import * as ManagedPolicy from "./policy/ManagedPolicy.ts";
import * as FleetPolicy from "./fleet/FleetPolicy.ts";
import { secretProviderDefinitions } from "./secrets/secretProviderDefinitions.ts";
import { watchDirectoryReplacements } from "./watchDirectoryReplacements.ts";
import {
  readSecretFieldValues,
  sourceControlHostSecretName,
} from "./sourceControl/sourceControlHostSecrets.ts";
import {
  forgetMissingMcpServerSecrets,
  materializeMcpServerSecrets,
  mcpServerSecretNames,
  planMcpServerSecrets,
  redactMcpServerSecrets,
} from "./mcpServerSecrets.ts";

import {
  mapSettingsSecrets,
  mapSettingsSecretValues,
  withoutRemovedSecretProviderReferences,
  withoutRedirectedSecrets,
  SECRET_REDACTED,
  type SettingsSecret,
} from "./settingsSecrets.ts";

export {
  resolveReviewGuideModelSelection,
  resolveSourceControlWriterModelSelection,
} from "@noli/shared/serverSettings";

const encodeServerSettings = Schema.encodeEffect(ServerSettings);
const encodeServerSettingsJson = Schema.encodeUnknownEffect(fromJsonStringPretty(ServerSettings));
const decodeServerSettings = Schema.decodeUnknownEffect(ServerSettings);

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

// Conflicting flags resolve to false to preserve user disables.
const normalizeProviderInstances = (settings: ServerSettings): ServerSettings => {
  let changed = false;
  const providerInstances: Record<string, ProviderInstanceConfig> = {};
  for (const [instanceId, instance] of Object.entries(settings.providerInstances)) {
    const config = instance.config;
    // Leave malformed flags for driver schema validation rather than silently repairing them.
    if (
      config === null ||
      typeof config !== "object" ||
      Array.isArray(config) ||
      typeof (config as { readonly enabled?: unknown }).enabled !== "boolean"
    ) {
      providerInstances[instanceId] = instance;
      continue;
    }
    const { enabled: configEnabled, ...restConfig } = config as Record<string, unknown> & {
      readonly enabled: boolean;
    };
    const resolved =
      instance.enabled === false || configEnabled === false
        ? false
        : (instance.enabled ?? configEnabled);
    changed = true;
    providerInstances[instanceId] = {
      ...instance,
      enabled: resolved,
      config: restConfig,
    } satisfies ProviderInstanceConfig;
  }
  if (!changed) {
    return settings;
  }
  return {
    ...settings,
    providerInstances: providerInstances as ServerSettings["providerInstances"],
  };
};

// Older builds named these providers "Cursor" and "Grok". The flag is saved with the next write,
// so the rename happens once and users can pick those names again.
function migrateProviderDisplayNames(settings: ServerSettings): ServerSettings {
  if (settings.providerDisplayNamesMigrated) return settings;
  const providerInstances = Object.fromEntries(
    Object.entries(settings.providerInstances).map(([instanceId, instance]) => [
      instanceId,
      (instance.driver === "cursor" && instance.displayName === "Cursor") ||
      (instance.driver === "grok" && instance.displayName === "Grok")
        ? {
            ...instance,
            displayName: PROVIDER_DISPLAY_NAMES[instance.driver] ?? instance.displayName,
          }
        : instance,
    ]),
  );
  return { ...settings, providerInstances, providerDisplayNamesMigrated: true };
}

const normalizeServerSettings = (
  settings: ServerSettings,
): Effect.Effect<ServerSettings, ServerSettingsError> =>
  encodeServerSettings(settings).pipe(
    Effect.flatMap(decodeServerSettings),
    Effect.map(normalizeProviderInstances),
    Effect.map((next) => withIdleCompaction(next, globalIdleCompaction(next))),
    Effect.map((next) => ({ ...next, ...deriveLegacyProjectOverrides(next) })),
    Effect.mapError(
      (cause) =>
        new ServerSettingsError({
          settingsPath: "<memory>",
          operation: "normalize",
          cause,
        }),
    ),
  );

export interface SettingsClient {
  readonly secretReferences: boolean;
  readonly httpUsageLimitSources?: boolean;
  /** Reads Docker approvals; without it a socket sees them as notices (`dockerApprovalsWire`). */
  readonly dockerApprovals?: boolean;
  /** Reads a Docker approval's `asks`; without it they are left off. */
  readonly dockerApprovalAsks?: boolean;
}

export function redactServerSettingsForClient(
  settings: ServerSettings,
  client: SettingsClient,
): ServerSettings {
  const redacted = mapSettingsSecrets(settings, (secret) =>
    secret.sensitive
      ? { value: "", redacted: secret.redacted || secret.value.length > 0 }
      : { value: secret.value, redacted: false },
  );
  // Older clients decode secret fields as strings and fail on a reference, so they see a saved secret.
  const shaped = client.secretReferences
    ? redacted
    : mapSettingsSecretValues(redacted, (value) =>
        isSecretReference(value) ? SECRET_REDACTED : value,
      );
  return redactMcpServerSecrets({
    ...shaped,
    observability: mapObservabilityUrls(shaped.observability, redactConfiguredUrl),
    secretProviders: withoutUnknownSecretProviderConfigs(shaped),
    // Older clients decode only "cliproxy" sources and reject the whole settings payload otherwise.
    usageLimitSources: client.httpUsageLimitSources
      ? shaped.usageLimitSources
      : Object.fromEntries(
          Object.entries(shaped.usageLimitSources).filter(
            ([, source]) => source.kind === "cliproxy",
          ),
        ),
  });
}

const mapObservabilityUrls = (
  observability: ServerSettings["observability"],
  f: (url: string, key: keyof ServerSettings["observability"]) => string,
): ServerSettings["observability"] => ({
  otlpTracesUrl: f(observability.otlpTracesUrl, "otlpTracesUrl"),
  otlpMetricsUrl: f(observability.otlpMetricsUrl, "otlpMetricsUrl"),
  otlpLogsUrl: f(observability.otlpLogsUrl, "otlpLogsUrl"),
});

/** A client shown a saved OTLP URL redacted can send that form back; it keeps the saved URL. */
function withEchoedObservabilityUrls(
  current: ServerSettings,
  next: ServerSettings,
): ServerSettings {
  return {
    ...next,
    observability: mapObservabilityUrls(next.observability, (url, key) => {
      const saved = current.observability[key];
      return url !== saved && url === redactConfiguredUrl(saved) ? saved : url;
    }),
  };
}

/** A client shown a reference as a saved secret sends that marker back; it keeps the reference. */
function withEchoedSecretReferences(current: ServerSettings, next: ServerSettings): ServerSettings {
  const references = new Map<string, SecretReference>();
  mapSettingsSecretValues(current, (value, secretName) => {
    if (isSecretReference(value)) references.set(secretName, value);
    return value;
  });
  if (references.size === 0) return next;
  return mapSettingsSecretValues(next, (value, secretName) =>
    value === SECRET_REDACTED ? (references.get(secretName) ?? value) : value,
  );
}

// A newer kind's config may hold credentials this build cannot recognize, so it never leaves the server.
function withoutUnknownSecretProviderConfigs(
  settings: ServerSettings,
): ServerSettings["secretProviders"] {
  return Object.fromEntries(
    Object.entries(settings.secretProviders).map(([id, entry]) => {
      if (secretProviderConfigGuards.has(entry.kind)) return [id, entry];
      const { config: _config, ...envelope } = entry;
      return [id, envelope];
    }),
  ) as ServerSettings["secretProviders"];
}

export function applyProviderInstanceMutation(
  settings: ServerSettings,
  mutation: ProviderInstanceMutation,
): ServerSettings {
  const providerInstances = { ...settings.providerInstances };
  if (mutation.operation === "upsert" || mutation.operation === "create") {
    providerInstances[mutation.instanceId] = mutation.instance;
    return { ...settings, providerInstances };
  }
  const driver = providerInstances[mutation.instanceId]?.driver;
  delete providerInstances[mutation.instanceId];
  // Resetting a built-in default keeps its per-project switches; a custom id may be reused.
  if (driver === undefined || mutation.instanceId === defaultInstanceIdForDriver(driver)) {
    return { ...settings, providerInstances };
  }
  // A new instance given the same id must not inherit the removed one's per-project switch.
  const projectSettingsOverrides = { ...settings.projectSettingsOverrides };
  for (const [projectId, entry] of Object.entries(settings.projectSettingsOverrides)) {
    if (entry?.providerInstances?.[mutation.instanceId] === undefined) continue;
    const { [mutation.instanceId]: _removed, ...others } = entry.providerInstances;
    projectSettingsOverrides[ProjectId.make(projectId)] = { ...entry, providerInstances: others };
  }
  return { ...settings, providerInstances, projectSettingsOverrides };
}

/** `settings` with one server in a project's overrides set, or removed with `null`; the rest is kept. */
function setProjectMcpServer(
  settings: ServerSettings,
  projectId: ProjectId,
  name: McpServerName,
  server: McpServerProjectOverride | null,
): ServerSettings {
  const entry = settings.projectSettingsOverrides[projectId];
  const { [name]: _replaced, ...others } = entry?.mcpServers ?? {};
  return {
    ...settings,
    projectSettingsOverrides: {
      ...settings.projectSettingsOverrides,
      [projectId]: {
        ...entry,
        mcpServers: server === null ? others : { ...others, [name]: server },
      },
    },
  };
}

const secretProviderConfigGuards = new Map(
  secretProviderDefinitions.definitions.map((definition) => [
    definition.kind as string,
    Schema.is(definition.configSchema),
  ]),
);

// Rejects a kind this server has not loaded rather than storing a config it cannot check.
function ensureSecretProviderWritesAllowed(
  patch: ServerSettingsPatch,
  settingsPath: string,
): Effect.Effect<void, ServerSettingsError> {
  for (const [id, entry] of Object.entries(patch.secretProviders ?? {})) {
    if (entry === null) continue;
    const isConfig = secretProviderConfigGuards.get(entry.kind);
    const problem =
      isConfig === undefined
        ? `Unsupported secret provider kind: ${entry.kind}.`
        : isConfig(entry.config)
          ? undefined
          : `Invalid ${entry.kind} config for secret provider ${id}.`;
    if (problem !== undefined) {
      return Effect.fail(
        new ServerSettingsError({
          settingsPath,
          operation: "write-secret-provider",
          cause: new Error(problem),
        }),
      );
    }
  }
  return Effect.void;
}

function ensureProviderInstanceMutationAllowed(
  settings: ServerSettings,
  mutation: ProviderInstanceMutation,
  settingsPath: string,
): Effect.Effect<void, ServerSettingsError> {
  if (
    mutation.operation === "create" &&
    Object.hasOwn(settings.providerInstances, mutation.instanceId)
  ) {
    return Effect.fail(
      new ServerSettingsError({
        settingsPath,
        operation: "create-provider-instance",
        providerInstanceId: mutation.instanceId,
      }),
    );
  }
  return Effect.void;
}

type ForgeAssignmentChange =
  | { localIds: ReadonlySet<AccountId> }
  | { host: string; id: AccountId; scope: AccountScope };

function reconcileForgeAssignments(current: ServerSettings, change: ForgeAssignmentChange) {
  if ("localIds" in change) {
    const patch = forgeScopePatch(current, change.localIds);
    return patch ? applyServerSettingsPatch(current, patch) : current;
  }
  const { host, id, scope } = change;
  if (defaultForgeAccount(current, host) !== undefined) return current;
  return applyServerSettingsPatch(
    current,
    scope === "this_machine"
      ? { localForgeHostAccounts: { [host]: id } }
      : { forgeHostAccounts: { [host]: id } },
  );
}

export interface CredentialState {
  readonly subscribeChanges: Effect.Effect<Stream.Stream<void>, never, Scope.Scope>;
  readonly profileSessions: {
    readonly active: Effect.Effect<ReadonlySet<string>>;
    readonly register: (
      sessions: Effect.Effect<ReadonlySet<string>>,
    ) => Effect.Effect<void, never, Scope.Scope>;
    withOpening: <A, E, R>(id: string, open: Effect.Effect<A, E, R>) => Effect.Effect<A, E, R>;
  };
  readonly credentialEpoch: (kind?: string) => number;
}

const sameRoutingPolicy = Schema.toEquivalence(RoutingPolicy);

/**
 * Refuses a patch whose `accountRoutingExpected` no longer matches the policy clients see (the
 * organization's locks included). Run under the write lock, before anything of it is applied.
 */
function routingStillExpected(current: ServerSettings, patch: ServerSettingsPatch) {
  return patch.accountRoutingExpected === undefined ||
    sameRoutingPolicy(current.accountRouting, patch.accountRoutingExpected)
    ? Effect.void
    : Effect.fail(
        new ServerSettingsError({ settingsPath: "accountRouting", operation: "routing-changed" }),
      );
}

function applySettingsEdit(
  current: ServerSettings,
  patch: ServerSettingsPatch,
  options: Parameters<ServerSettingsService["Service"]["updateSettings"]>[1],
  /** The settings as clients see them, which a precondition was read from. */
  seen: ServerSettings = current,
) {
  const accounts = patch.allowUsageFor?.length ? options?.usageAccounts : undefined;
  return routingStillExpected(seen, patch).pipe(
    Effect.andThen(accounts ?? Effect.undefined),
    Effect.map((list) => applyServerSettingsPatch(current, patch, list)),
  );
}

export class ServerSettingsService extends Context.Service<
  ServerSettingsService,
  {
    readonly start: Effect.Effect<void, ServerSettingsError>;

    readonly ready: Effect.Effect<void, ServerSettingsError>;

    /** The administrator's policy as clients see it; absent when unmanaged. */
    readonly managedPolicy?: ManagedPolicySummary | undefined;

    readonly getSettings: Effect.Effect<ServerSettings, ServerSettingsError>;

    readonly reconcileForgeAssignments: (
      change: ForgeAssignmentChange,
    ) => Effect.Effect<ServerSettings, ServerSettingsError>;
    /** `scope` places replicated settings explicitly: on this machine, or on every machine. */
    readonly updateSettings: (
      patch: ServerSettingsPatch,
      options?: {
        readonly scope?: "machine" | "fleet";
        readonly usageAccounts?: Effect.Effect<
          ReadonlyArray<Pick<AccountRecord, "kind" | "id" | "enabled">>
        >;
      },
    ) => Effect.Effect<ServerSettings, ServerSettingsError>;

    readonly updateProviderInstance: (
      mutation: ProviderInstanceMutation,
      patch?: ServerSettingsPatch,
    ) => Effect.Effect<ServerSettings, ServerSettingsError>;

    /** One MCP server in a project's overrides, set on the latest settings so no other change is lost. */
    readonly updateProjectMcpServer: (
      projectId: ProjectId,
      name: McpServerName,
      server: McpServerProjectOverride | null,
    ) => Effect.Effect<ServerSettings, ServerSettingsError>;

    /** `dockerPolicy` changed from the latest settings, under the write lock, so no write is lost. */
    readonly updateDockerPolicy: (
      update: (policy: DockerPolicy) => DockerPolicy,
    ) => Effect.Effect<ServerSettings, ServerSettingsError>;

    readonly withSettingsSnapshot: <A, E, R>(
      use: (settings: ServerSettings) => Effect.Effect<A, E, R>,
    ) => Effect.Effect<A, E | ServerSettingsError, R>;

    readonly streamChanges: Stream.Stream<ServerSettings>;

    readonly credentialSettings: Effect.Effect<ServerSettings, ServerSettingsError>;
    readonly credentialState: Effect.Effect<CredentialState>;
    readonly notifyMachineLogin: (kind: SourceControlLoginKind) => Effect.Effect<void>;
    readonly notifyProfileLogin: (id: string) => Effect.Effect<void>;
    readonly notifyForgeLogins: (
      providers: readonly ("github" | "gitlab")[],
    ) => Effect.Effect<void>;
    /** Subscribe before reading a snapshot to retain changes before lazy stream startup. */
    readonly subscribeChanges: Effect.Effect<Stream.Stream<ServerSettings>, never, Scope.Scope>;
  }
>()("noli/serverSettings/ServerSettingsService") {
  static readonly layerTest = (
    overrides: DeepPartial<ServerSettings> = {},
    managedPolicy?: ManagedPolicySummary,
  ) => layerTest(overrides, managedPolicy);
}

const makeCredentialState = Effect.fn("ServerSettings.makeCredentialState")(function* (
  writeSemaphore: Semaphore.Semaphore,
) {
  const sourceControlLogins = yield* PubSub.sliding<void>({ capacity: 1 });
  const retiring = new Set<string>();
  const opening = new Map<string, number>();
  const readers = new Set<Effect.Effect<ReadonlySet<string>>>();
  const profileSessions: CredentialState["profileSessions"] = {
    active: Effect.suspend(() =>
      Effect.all([...readers]).pipe(
        Effect.map((groups) => new Set(groups.flatMap((group) => [...group]))),
      ),
    ),
    register: (sessions) =>
      Effect.acquireRelease(
        Effect.sync(() => {
          readers.add(sessions);
        }),
        () =>
          Effect.sync(() => {
            readers.delete(sessions);
          }),
      ),
    // The reservation and retirement check must be synchronous. Only a conflicting
    // removal needs to settle before the caller can revalidate the profile.
    withOpening: (id, open) =>
      Effect.acquireUseRelease(
        Effect.sync(() => {
          opening.set(id, (opening.get(id) ?? 0) + 1);
          return retiring.has(id);
        }),
        (wait) => (wait ? Effect.andThen(writeSemaphore.withPermits(1)(Effect.void), open) : open),
        () =>
          Effect.sync(() => {
            const left = (opening.get(id) ?? 1) - 1;
            if (left) opening.set(id, left);
            else opening.delete(id);
          }),
      ),
  };
  let epoch = 0;
  const revisions = new Map<string, number>();
  const revisionOf = (kind?: string) =>
    kind === undefined
      ? epoch
      : Math.max(
          revisions.get(kind) ?? 0,
          kind === "github" || kind === "gitlab" ? (revisions.get("forge") ?? 0) : 0,
        );
  const bumpCredentials = (kinds: readonly string[]) =>
    Effect.suspend(() => {
      epoch++;
      for (const kind of kinds) revisions.set(kind, epoch);
      return PubSub.publish(sourceControlLogins, undefined).pipe(Effect.asVoid);
    });
  let previousCredentials: ReturnType<typeof credentialFields> | undefined;
  const onSettingsChange = Effect.fn("ServerSettings.onSettingsChange")(function* (
    settings: ServerSettings,
  ) {
    const next = credentialFields(settings);
    const changed = Array.from(
      new Set([...next.keys(), ...(previousCredentials?.keys() ?? [])]),
    ).filter((kind) => !Equal.equals(previousCredentials?.get(kind), next.get(kind)));
    previousCredentials = next;
    if (changed.length) yield* bumpCredentials(changed);
  });
  return {
    retiring,
    opening,
    profileSessions,
    onSettingsChange,
    initialize: (settings: ServerSettings) => {
      previousCredentials ??= credentialFields(settings);
    },
    service: (
      trusted: ServerSettingsService["Service"]["credentialSettings"],
      settingsPath: string,
    ) => ({
      credentialSettings: trusted.pipe(
        Effect.flatMap((settings) =>
          Effect.flatMap(Effect.all([writeRevision, writeProvider]), ([revision, kind]) =>
            revision === undefined || revision >= revisionOf(kind)
              ? Effect.succeed(settings)
              : Effect.fail(
                  new ServerSettingsError({
                    settingsPath,
                    operation: "read-file",
                    cause: new Error(
                      "Source control credentials changed during this operation. Retry the write.",
                    ),
                  }),
                ),
          ),
        ),
      ),
      credentialState: Effect.succeed({
        subscribeChanges: PubSub.subscribe(sourceControlLogins).pipe(
          Effect.map((changes) => Stream.fromSubscription(changes)),
        ),
        profileSessions,
        credentialEpoch: revisionOf,
      }),
      notifyForgeLogins: bumpCredentials,
      notifyMachineLogin: (kind: SourceControlLoginKind) => bumpCredentials([kind]),
      notifyProfileLogin: (id: string) =>
        trusted.pipe(
          Effect.flatMap((settings) => {
            const profile = settings.sourceControlProfiles[id];
            return profile ? bumpCredentials([profile.kind]) : Effect.void;
          }),
          Effect.catch(() => Effect.logWarning("Could not refresh profile login")),
        ),
    }),
  };
});

export const makeTest = Effect.fn("serverSettings.makeTest")(function* (
  overrides: DeepPartial<ServerSettings> = {},
  managedPolicy?: ManagedPolicySummary,
) {
  const { automaticGitFetchInterval, providerHealthRefreshInterval, ...overridesForMerge } =
    overrides;
  const merged = deepMerge(DEFAULT_SERVER_SETTINGS, overridesForMerge);
  const initialSettings = yield* normalizeServerSettings({
    ...merged,
    ...(automaticGitFetchInterval !== undefined
      ? { automaticGitFetchInterval: automaticGitFetchInterval as Duration.Duration }
      : {}),
    ...(providerHealthRefreshInterval !== undefined
      ? { providerHealthRefreshInterval: providerHealthRefreshInterval as Duration.Duration }
      : {}),
  });
  const currentSettingsRef = yield* Ref.make<ServerSettings>(initialSettings);
  const writeSemaphore = yield* Semaphore.make(1);
  const getSettings = Ref.get(currentSettingsRef).pipe(Effect.map(resolveTextGenerationProvider));

  const credentials = yield* makeCredentialState(writeSemaphore);
  credentials.initialize(initialSettings);
  const updateTestSettings = (
    update: (current: ServerSettings) => Effect.Effect<ServerSettings, ServerSettingsError>,
  ): Effect.Effect<ServerSettings, ServerSettingsError> =>
    writeSemaphore.withPermits(1)(
      Ref.get(currentSettingsRef).pipe(
        Effect.flatMap(update),
        Effect.flatMap(normalizeServerSettings),
        Effect.tap((nextSettings) => Ref.set(currentSettingsRef, nextSettings)),
        Effect.tap(credentials.onSettingsChange),
        Effect.map(resolveTextGenerationProvider),
      ),
    );

  return {
    managedPolicy,
    start: Effect.void,
    ready: Effect.void,
    getSettings,
    ...credentials.service(getSettings, "test settings"),
    reconcileForgeAssignments: (change) =>
      updateTestSettings((current) => Effect.succeed(reconcileForgeAssignments(current, change))),
    updateSettings: (patch, options = {}) =>
      updateTestSettings((currentSettings) => applySettingsEdit(currentSettings, patch, options)),
    updateProviderInstance: (mutation, patch = {}) =>
      updateTestSettings((currentSettings) =>
        Effect.gen(function* () {
          yield* ensureProviderInstanceMutationAllowed(currentSettings, mutation, "test settings");
          yield* routingStillExpected(currentSettings, patch);
          const patched = applyServerSettingsPatch(currentSettings, patch);
          return applyProviderInstanceMutation(patched, mutation);
        }),
      ),
    updateProjectMcpServer: (projectId, name, server) =>
      updateTestSettings((currentSettings) =>
        Effect.succeed(setProjectMcpServer(currentSettings, projectId, name, server)),
      ),
    updateDockerPolicy: (update) =>
      updateTestSettings((currentSettings) =>
        Effect.succeed({ ...currentSettings, dockerPolicy: update(currentSettings.dockerPolicy) }),
      ),
    withSettingsSnapshot: (use) =>
      writeSemaphore.withPermits(1)(getSettings.pipe(Effect.flatMap(use))),
    streamChanges: Stream.empty,
    subscribeChanges: Effect.succeed(Stream.empty),
  } satisfies ServerSettingsService["Service"];
});

/** Test settings; `managedPolicy` only tells consumers a policy applies, it does not lock values. */
export const layerTest = (
  overrides: DeepPartial<ServerSettings> = {},
  managedPolicy?: ManagedPolicySummary,
) => Layer.effect(ServerSettingsService, makeTest(overrides, managedPolicy));

// Accept retired token delivery only on load so one old value cannot reset all settings.
const PersistedResponseStreamingMode = Schema.Union([
  ResponseStreamingMode,
  Schema.Literal("token"),
]).pipe(
  Schema.decodeTo(
    ResponseStreamingMode,
    SchemaTransformation.transform({
      decode: (mode) => (mode === "token" ? "paragraph" : mode),
      encode: (mode) => mode,
    }),
  ),
);
const PersistedServerSettings = Schema.Struct({
  ...ServerSettings.fields,
  responseStreamingMode: PersistedResponseStreamingMode.pipe(
    Schema.withDecodingDefault(Effect.succeed("paragraph" as const)),
  ),
  projectSettingsOverrides: Schema.Record(
    ProjectId,
    keepUnknownOverrideKeys(
      Schema.Struct({
        ...ProjectSettingsOverrides.fields,
        responseStreamingMode: Schema.optionalKey(PersistedResponseStreamingMode),
      }),
    ),
  ).pipe(Schema.withDecodingDefault(Effect.succeed({}))),
});
// Parse first and decode second, so a managed policy can fill its defaults in between.
const decodeSettingsFileJsonExit = Schema.decodeUnknownExit(fromLenientJson(Schema.Unknown));
const decodePersistedServerSettingsExit = Schema.decodeUnknownExit(PersistedServerSettings);

/**
 * The settings on disk with the managed policy laid over them, read without the service: no
 * database, no write, no legacy migration. A missing or unreadable file reads as the defaults.
 */
export const readServerSettingsFromDisk = Effect.gen(function* () {
  const { settingsPath } = yield* ServerConfig.ServerConfig;
  const fs = yield* FileSystem.FileSystem;
  const { settings: managed } = yield* ManagedPolicy.ManagedPolicy;
  const raw = yield* fs.readFileString(settingsPath).pipe(Effect.option);
  return managed.applyLocks(
    Option.isNone(raw) ? managed.defaults : decodeSettingsFile(raw.value, managed).settings,
  );
}).pipe(Effect.withSpan("ServerSettings.readServerSettingsFromDisk"));

/** Why the server rejects the settings file on disk and runs on defaults, if it does. */
export const readServerSettingsFileFailure = Effect.gen(function* () {
  const { settingsPath } = yield* ServerConfig.ServerConfig;
  const fs = yield* FileSystem.FileSystem;
  const { settings: managed } = yield* ManagedPolicy.ManagedPolicy;
  const raw = yield* fs.readFileString(settingsPath).pipe(Effect.option);
  if (Option.isNone(raw)) return Option.none<{ settingsPath: string; reason: string }>();
  const { failure } = decodeSettingsFile(raw.value, managed);
  if (failure === undefined) return Option.none();
  const squashed = Cause.squash(failure);
  return Option.some({
    settingsPath,
    reason: squashed instanceof Error ? squashed.message : String(squashed),
  });
}).pipe(Effect.withSpan("ServerSettings.readServerSettingsFileFailure"));
const LegacyProviderSettingsJson = fromLenientJson(
  Schema.Struct({
    providers: Schema.optionalKey(Schema.Record(Schema.String, Schema.Unknown)),
    bitbucket: Schema.optionalKey(Schema.Record(Schema.String, Schema.Unknown)),
    github: Schema.optionalKey(Schema.Record(Schema.String, Schema.Unknown)),
  }),
);
const decodeLegacyProviderSettingsJsonExit = Schema.decodeUnknownExit(LegacyProviderSettingsJson);

/**
 * An MCP server written the way other agents' configs and server docs write one, as
 * `{command, args, env}` or `{url, headers, oauth}`, read as Noli's shape. Headers (often a login)
 * and the OAuth client secret read as sensitive: clients see them redacted, and saving the
 * redacted entry moves the value to the secret store.
 */
function readMcpServerSnippet(entry: unknown): unknown {
  if (!Predicate.isObject(entry) || "transport" in entry) return entry;
  const variables = (values: unknown, sensitive?: true) =>
    Predicate.isObject(values)
      ? Object.entries(values).map(([name, value]) => ({
          name,
          value,
          ...(sensitive && { sensitive }),
        }))
      : values;
  const enabled = "enabled" in entry ? { enabled: entry.enabled } : {};
  if (typeof entry.command === "string") {
    const { args, env } = entry;
    const transport = { type: "stdio", command: entry.command, args, env: variables(env) };
    return { ...enabled, transport: withoutUndefined(transport) };
  }
  // Google's docs and some editors write `serverUrl`.
  const url = typeof entry.url === "string" ? entry.url : entry.serverUrl;
  if (typeof url === "string") {
    const { oauth } = entry;
    const transport = {
      type: "http",
      url,
      headers: variables(entry.headers, true),
      oauth:
        Predicate.isObject(oauth) && typeof oauth.clientSecret === "string"
          ? { ...oauth, clientSecret: { value: oauth.clientSecret, sensitive: true } }
          : oauth,
    };
    return { ...enabled, transport: withoutUndefined(transport) };
  }
  return entry;
}

const withoutUndefined = (value: Record<string, unknown>) =>
  Object.fromEntries(Object.entries(value).filter(([, field]) => field !== undefined));

function readMcpServerSnippets(file: unknown): unknown {
  if (!Predicate.isObject(file)) return file;
  const servers = (value: unknown) =>
    Predicate.isObject(value)
      ? Object.fromEntries(
          Object.entries(value).map(([name, entry]) => [name, readMcpServerSnippet(entry)]),
        )
      : value;
  const projects = file.projectSettingsOverrides;
  return withoutUndefined({
    ...file,
    mcpServers: servers(file.mcpServers),
    projectSettingsOverrides: Predicate.isObject(projects)
      ? Object.fromEntries(
          Object.entries(projects).map(([id, overrides]) => [
            id,
            Predicate.isObject(overrides) && overrides.mcpServers !== undefined
              ? { ...overrides, mcpServers: servers(overrides.mcpServers) }
              : overrides,
          ]),
        )
      : projects,
  });
}

/** Drivers read `config.binaryPath` only, so one written beside `driver` moves into `config`. */
function readInstanceBinaryPaths(file: unknown): unknown {
  if (!Predicate.isObject(file) || !Predicate.isObject(file.providerInstances)) return file;
  const providerInstances = Object.fromEntries(
    Object.entries(file.providerInstances).map(([id, instance]) => {
      if (!Predicate.isObject(instance) || typeof instance.binaryPath !== "string") {
        return [id, instance];
      }
      const { binaryPath, ...rest } = instance;
      const config = rest.config ?? {};
      if (!Predicate.isObject(config) || Array.isArray(config) || config.binaryPath !== undefined) {
        return [id, instance];
      }
      return [id, { ...rest, config: { ...config, binaryPath } }];
    }),
  );
  return { ...file, providerInstances };
}

/**
 * A settings file as the server reads it: its settings, or the defaults when the file or its
 * legacy fields are rejected, with the cause. Pure, so the CLI reads files as the server does.
 */
function decodeSettingsFile(
  raw: string,
  managed: ManagedPolicy.ManagedPolicy["Service"]["settings"],
) {
  const parsed = decodeSettingsFileJsonExit(raw);
  const decoded = Exit.isFailure(parsed)
    ? parsed
    : decodePersistedServerSettingsExit(
        managed.withDefaults(readInstanceBinaryPaths(readMcpServerSnippets(parsed.value))),
      );
  const legacy = decodeLegacyProviderSettingsJsonExit(raw);
  const failure = Exit.isFailure(decoded)
    ? decoded.cause
    : Exit.isFailure(legacy)
      ? legacy.cause
      : undefined;
  const settings: ServerSettings =
    Exit.isSuccess(decoded) && failure === undefined
      ? decoded.value
      : // The file may hold choices we can no longer read, so opt-in behaviour stays off.
        {
          ...managed.defaults,
          continueThreadsAfterServerUpdate: false,
          usageHistoryRetentionDays: "unlimited",
          enablePreviewTunnel: false,
          enableAgentBrowserAccess: false,
          defaultRuntimeMode: "approval-required",
          sidebarAutoSettleAfterDays: null,
          sidebarAutoSettleOnMerge: false,
          promptSuggestionsEnabled: false,
        };
  return { settings, legacy: Exit.isSuccess(legacy) ? legacy.value : undefined, failure };
}

const LEGACY_BITBUCKET_SECRET_NAMES: Readonly<Record<string, string>> = {
  accessToken: "bitbucket-access-token",
  apiToken: "bitbucket-api-token",
};
const legacyGitHubTokenSecretName = (host: string) =>
  `github-token-${Buffer.from(host.trim().toLowerCase(), "utf8").toString("base64url")}`;

function migrateLegacySourceControlSettings(
  settings: ServerSettings,
  legacy: {
    readonly bitbucket?: Readonly<Record<string, unknown>> | undefined;
    readonly github?: Readonly<Record<string, unknown>> | undefined;
  },
): {
  readonly settings: ServerSettings;
  readonly secretMoves: ReadonlyArray<{ readonly from: string; readonly to: string }>;
} {
  const sourceControlHosts = { ...settings.sourceControlHosts };
  const secretMoves: Array<{ readonly from: string; readonly to: string }> = [];
  if (legacy.bitbucket !== undefined && sourceControlHosts.bitbucket === undefined) {
    sourceControlHosts.bitbucket = legacy.bitbucket;
    for (const [field, from] of Object.entries(LEGACY_BITBUCKET_SECRET_NAMES)) {
      if (legacy.bitbucket[field] !== SECRET_REDACTED) continue;
      secretMoves.push({
        from,
        to: sourceControlHostSecretName({ kind: "bitbucket", field, serverHost: null }),
      });
    }
  }
  if (legacy.github !== undefined && sourceControlHosts.github === undefined) {
    sourceControlHosts.github = legacy.github;
    for (const [serverHost, value] of readSecretFieldValues(legacy.github.tokens)) {
      if (serverHost === null || value !== SECRET_REDACTED) continue;
      secretMoves.push({
        from: legacyGitHubTokenSecretName(serverHost),
        to: sourceControlHostSecretName({ kind: "github", field: "tokens", serverHost }),
      });
    }
  }
  return { settings: { ...settings, sourceControlHosts }, secretMoves };
}

const HISTORY_RESTORED_DRIVERS: ReadonlySet<ProviderDriverKind> = new Set(
  ["cursor", "opencode"].map((driver) => ProviderDriverKind.make(driver)),
);

function migrateLegacyProviderSettings(
  settings: ServerSettings,
  legacyProviders: Readonly<Record<string, unknown>>,
  providerHistory: ReadonlyArray<{
    readonly providerName: string;
    readonly providerInstanceId: string | null;
  }>,
): ServerSettings {
  const usedProviders = new Set<string>(providerHistory.map(({ providerName }) => providerName));
  const usedProviderInstances = new Set<string>(
    providerHistory.map(
      ({ providerName, providerInstanceId }) => providerInstanceId ?? providerName,
    ),
  );

  const providerInstances: Record<ProviderInstanceId, ProviderInstanceConfig> = {};
  for (const [instanceId, instance] of Object.entries(settings.providerInstances) as Array<
    [ProviderInstanceId, ProviderInstanceConfig]
  >) {
    providerInstances[instanceId] =
      instance.enabled === undefined &&
      HISTORY_RESTORED_DRIVERS.has(instance.driver) &&
      usedProviderInstances.has(instanceId)
        ? { ...instance, enabled: true }
        : instance;
  }

  const legacyEntries = new Map(Object.entries(legacyProviders));
  for (const driver of HISTORY_RESTORED_DRIVERS) {
    if (!legacyEntries.has(driver)) legacyEntries.set(driver, {});
  }
  for (const [kind, blob] of legacyEntries) {
    if (!isProviderDriverKind(kind) || blob === null || typeof blob !== "object") continue;
    if (Array.isArray(blob)) continue;
    const driver = kind;
    const instanceId = defaultInstanceIdForDriver(driver);
    const { enabled: rawEnabled, ...config } = blob as Record<string, unknown>;
    const existing = providerInstances[instanceId];
    if (existing !== undefined) {
      // Older builds saved enabled-only default instances and still read config from the legacy blob.
      if (
        existing.config === undefined &&
        existing.driver === driver &&
        Object.keys(config).length > 0
      ) {
        providerInstances[instanceId] = { ...existing, config };
      }
      continue;
    }

    const explicitEnabled = typeof rawEnabled === "boolean" ? rawEnabled : undefined;
    const enabled =
      explicitEnabled ??
      (HISTORY_RESTORED_DRIVERS.has(driver) && usedProviders.has(driver) ? true : undefined);
    const driverDefault = resolveProviderInstanceEnabled({ driver, config: {} });
    if (Object.keys(config).length === 0 && (enabled === undefined || enabled === driverDefault)) {
      continue;
    }
    providerInstances[instanceId] = {
      driver,
      ...(enabled === undefined ? {} : { enabled }),
      config,
    } satisfies ProviderInstanceConfig;
  }

  return {
    ...settings,
    providerInstances,
  };
}

type DriverAllowed = (driver: ProviderDriverKind) => boolean;
const anyDriver: DriverAllowed = () => true;

function resolveTextGenerationProvider(
  settings: ServerSettings,
  isDriverAllowed: DriverAllowed = anyDriver,
): ServerSettings {
  const selection = settings.textGenerationModelSelection;
  return isModelSelectionProviderEnabled(settings, selection) &&
    isDriverAllowed(
      settings.providerInstances[selection.instanceId]?.driver ??
        ProviderDriverKind.make(selection.instanceId),
    )
    ? settings
    : fallbackTextGenerationProvider(settings, isDriverAllowed);
}

function fallbackTextGenerationProvider(
  settings: ServerSettings,
  isDriverAllowed: DriverAllowed,
): ServerSettings {
  const fallback = fallbackTextGenerationModelSelection(
    settings.providerInstances,
    (instanceId, driver) =>
      // A default instance id can be configured with another driver.
      isDriverAllowed(settings.providerInstances[instanceId]?.driver ?? driver) &&
      resolveProviderInstanceEnabled(
        settings.providerInstances[instanceId] ?? { driver, config: {} },
      ),
    { defaultModelSelection: settings.defaultModelSelection },
  );
  return fallback === null ? settings : { ...settings, textGenerationModelSelection: fallback };
}

const ATOMIC_SETTINGS_KEYS: ReadonlySet<string> = new Set([
  "backgroundActivity",
  "automaticGitFetchInterval",
  "providerHealthRefreshInterval",
  "sourceControlWriterModelSelection",
  "reviewGuideModelSelection",
  "textGenerationModelSelection",
  "fallbackModelSelection",
  "pullRequestMergeMethod",
  // Empty by default, these hold one whole value, which a managed policy can default.
  ...Object.entries(DEFAULT_SERVER_SETTINGS).flatMap(([key, value]) =>
    value === null ? [key] : [],
  ),
]);

function stripDefaultServerSettings(current: unknown, defaults: unknown): unknown | undefined {
  if (Array.isArray(current) || Array.isArray(defaults)) {
    return Equal.equals(current, defaults) ? undefined : current;
  }

  if (
    current !== null &&
    defaults !== null &&
    typeof current === "object" &&
    typeof defaults === "object"
  ) {
    const currentRecord = current as Record<string, unknown>;
    const defaultsRecord = defaults as Record<string, unknown>;
    const next: Record<string, unknown> = {};

    for (const key of Object.keys(currentRecord)) {
      if (ATOMIC_SETTINGS_KEYS.has(key)) {
        if (!Equal.equals(currentRecord[key], defaultsRecord[key])) {
          next[key] = currentRecord[key];
        }
      } else {
        const stripped = stripDefaultServerSettings(currentRecord[key], defaultsRecord[key]);
        if (stripped !== undefined) {
          next[key] = stripped;
        }
      }
    }

    return Object.keys(next).length > 0 ? next : undefined;
  }

  return Object.is(current, defaults) ? undefined : current;
}

const decodeProjectScriptsJson = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Array(ProjectScript)),
);
const decodeModelSelectionJson = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.NullOr(ModelSelection)),
);

interface LegacyProjectSettingsRow {
  readonly projectId: string;
  readonly defaultModelSelection: string | null;
  readonly defaultThreadEnvMode: string | null;
  readonly autoPull: number;
  readonly scripts: string;
}

// projectSettingsFolded prevents restarts from undoing later UI resets.
function foldLegacyProjectSettings(
  settings: ServerSettings,
  rows: ReadonlyArray<LegacyProjectSettingsRow>,
): ServerSettings {
  if (settings.projectSettingsFolded) return settings;
  if (
    rows.length === 0 &&
    Object.keys(settings.projectAgentBrowserAccessOverrides).length === 0 &&
    Object.keys(settings.projectAutoPullOverrides).length === 0 &&
    Object.keys(settings.projectScriptOverrides).length === 0
  ) {
    return settings;
  }
  const entries: Record<string, ProjectSettingsOverrides> = {
    ...settings.projectSettingsOverrides,
  };
  const set = <K extends keyof ProjectSettingsOverrides>(
    projectId: string,
    key: K,
    value: ProjectSettingsOverrides[K] | undefined,
  ) => {
    if (value === undefined) return;
    const entry = entries[projectId] ?? {};
    if (Object.hasOwn(entry, key)) return;
    entries[projectId] = { ...entry, [key]: value };
  };
  for (const [projectId, value] of Object.entries(settings.projectAgentBrowserAccessOverrides)) {
    set(projectId, "enableAgentBrowserAccess", value);
  }
  for (const [projectId, value] of Object.entries(settings.projectAutoPullOverrides)) {
    set(projectId, "defaultAutoPull", value);
  }
  // A stored null resets to machine defaults, so the project's aggregate scripts must not resurface.
  const resetScripts = new Set<string>();
  for (const [projectId, value] of Object.entries(settings.projectScriptOverrides)) {
    if (value === null) resetScripts.add(projectId);
    else set(projectId, "defaultProjectScripts", value);
  }
  for (const row of rows) {
    const model = decodeModelSelectionJson(row.defaultModelSelection ?? "null");
    if (Option.isSome(model) && model.value !== null) {
      set(row.projectId, "defaultModelSelection", model.value);
    }
    if (row.defaultThreadEnvMode === "local" || row.defaultThreadEnvMode === "worktree") {
      set(row.projectId, "defaultThreadEnvMode", row.defaultThreadEnvMode);
    }
    if (row.autoPull === 1) set(row.projectId, "defaultAutoPull", true);
    const scripts = decodeProjectScriptsJson(row.scripts);
    if (Option.isSome(scripts) && scripts.value.length > 0 && !resetScripts.has(row.projectId)) {
      set(row.projectId, "defaultProjectScripts", scripts.value);
    }
  }
  const projectSettingsOverrides = Object.fromEntries(
    Object.entries(entries).filter(([, entry]) => Object.keys(entry).length > 0),
  );
  return {
    ...settings,
    projectSettingsOverrides,
    projectSettingsFolded: true,
    ...deriveLegacyProjectOverrides({ projectSettingsOverrides }),
  };
}

const make = Effect.gen(function* () {
  const { settingsPath, stateDir } = yield* ServerConfig.ServerConfig;
  const fs = yield* FileSystem.FileSystem;
  const pathService = yield* Path.Path;
  const secretStore = yield* ServerSecretStore.ServerSecretStore;
  const sql = yield* SqlClient.SqlClient;
  const {
    settings: managed,
    providers: managedProviders,
    summary: managedPolicy,
  } = yield* ManagedPolicy.ManagedPolicy;
  // Replicated fleet values lie between the file and the locks.
  const fleetPolicy = yield* FleetPolicy.FleetPolicy;
  const readFleetSnapshot = fleetPolicy.snapshot;
  // Locks are laid over every settings value that leaves this service, never persisted.
  const toEffective = (settings: ServerSettings, fleet: FleetPolicy.FleetPolicySnapshot) =>
    resolveTextGenerationProvider(
      managedProviders.applyLimits(
        managed.applyLocks(FleetPolicy.applyPolicySnapshot(settings, fleet)),
      ),
      managedProviders.isDriverAllowed,
    );
  const writeSemaphore = yield* Semaphore.make(1);
  const cacheKey = "settings" as const;
  const credentials = yield* makeCredentialState(writeSemaphore);
  const { retiring, opening, profileSessions } = credentials;
  const changesPubSub = yield* PubSub.unbounded<ServerSettings>();
  const startedRef = yield* Ref.make(false);
  const startedDeferred = yield* Deferred.make<void, ServerSettingsError>();
  const watcherScope = yield* Scope.make("sequential");
  yield* Effect.addFinalizer(() => Scope.close(watcherScope, Exit.void));

  const cleanup = yield* Queue.bounded<string>(64);
  yield* Effect.forever(
    Queue.take(cleanup).pipe(
      Effect.flatMap((home) =>
        fs
          .remove(home, { recursive: true, force: true })
          .pipe(
            Effect.catch(() =>
              Effect.logWarning("Could not remove a retired source control CLI profile"),
            ),
          ),
      ),
    ),
  ).pipe(Effect.forkIn(watcherScope));
  const profileDir = pathService.join(stateDir, "source-control-profiles");
  // A crash can leave the home detached before the settings write commits. Only
  // the committed settings can distinguish rollback from pending cleanup.
  const resumeCleanup = Effect.fn("ServerSettings.resumeProfileCleanup")(
    function* (settings: ServerSettings) {
      const pending: string[] = [];
      const entries = yield* fs.readDirectory(profileDir).pipe(
        Effect.catchIf(
          (error) => error.reason._tag === "NotFound",
          () => Effect.succeed([]),
        ),
      );
      for (const entry of entries) {
        if (!entry.endsWith(".retiring")) {
          // A command still exiting during removal can recreate its old home.
          const orphan = profileHome(pathService, stateDir, entry);
          if (orphan && !settings.sourceControlProfiles[entry]) {
            const retired = orphan + ".retiring";
            if (yield* fs.exists(retired)) pending.push(orphan);
            else {
              yield* fs.rename(orphan, retired);
              pending.push(retired);
            }
          }
          continue;
        }
        const id = entry.slice(0, -".retiring".length);
        const home = profileHome(pathService, stateDir, id);
        if (!home) continue;
        const detached = home + ".retiring";
        if (!settings.sourceControlProfiles[id]) pending.push(detached);
        else if (!(yield* fs.exists(home))) yield* fs.rename(detached, home);
        else
          yield* Effect.logWarning(
            "Could not restore a source control profile because its directory already exists",
          );
      }
      yield* Effect.forEach(pending, (dir) => Queue.offer(cleanup, dir), { discard: true }).pipe(
        Effect.forkIn(watcherScope),
      );
    },
    Effect.catch(() =>
      Effect.logWarning("Could not reconcile interrupted source control profile removal"),
    ),
  );
  const emitChange = Effect.fn("ServerSettings.emitChange")(function* (settings: ServerSettings) {
    yield* credentials.onSettingsChange(settings);
    yield* PubSub.publish(changesPubSub, settings);
  });

  const readConfigExists = fs.exists(settingsPath).pipe(
    Effect.mapError(
      (cause) =>
        new ServerSettingsError({
          settingsPath,
          operation: "check-exists",
          cause,
        }),
    ),
  );

  const readRawConfig = fs.readFileString(settingsPath).pipe(
    Effect.mapError(
      (cause) =>
        new ServerSettingsError({
          settingsPath,
          operation: "read-file",
          cause,
        }),
    ),
  );

  // The file before this write, parsed; only read when policy defaults need it.
  const readStoredSettings = Effect.gen(function* () {
    if (!(yield* readConfigExists)) return undefined;
    const parsed = decodeSettingsFileJsonExit(yield* readRawConfig);
    return Exit.isSuccess(parsed) ? parsed.value : undefined;
  });

  const writeSettingsAtomically = Effect.fnUntraced(
    function* (settings: ServerSettings) {
      const stripped = stripDefaultServerSettings(settings, managed.defaults) ?? {};
      const sparseSettingsJson = yield* encodeServerSettingsJson(
        managed.keepStored === undefined
          ? stripped
          : managed.keepStored(stripped, settings, yield* readStoredSettings, (key) =>
              ATOMIC_SETTINGS_KEYS.has(key),
            ),
      );

      return yield* writeFileStringAtomically({
        filePath: settingsPath,
        contents: `${sparseSettingsJson}\n`,
      }).pipe(
        Effect.provideService(FileSystem.FileSystem, fs),
        Effect.provideService(Path.Path, pathService),
      );
    },
    Effect.mapError(
      (cause) =>
        new ServerSettingsError({
          settingsPath,
          operation: "write-file",
          cause,
        }),
    ),
  );

  const moveInlineSettingsSecrets = Effect.fn("serverSettings.moveInlineSettingsSecrets")(
    function* (settings: ServerSettings) {
      const pending: SettingsSecret[] = [];
      mapSettingsSecrets(settings, (secret) => {
        if (!secret.redacted && secret.value.length > 0) {
          pending.push(secret);
        }
        return secret;
      });
      const moved = new Set<string>();
      for (const secret of pending) {
        const stored = yield* secretStore
          .set(secret.secretName, textEncoder.encode(secret.value))
          .pipe(
            Effect.as(true),
            Effect.catch(() =>
              Effect.logWarning("failed to move a settings secret into the secret store").pipe(
                Effect.as(false),
              ),
            ),
          );
        if (stored) moved.add(secret.secretName);
      }
      const withMoved =
        moved.size === 0
          ? settings
          : mapSettingsSecrets(settings, (secret) =>
              moved.has(secret.secretName) ? { value: "", redacted: true } : secret,
            );
      // MCP values written into the file stay as written: Noli never rewrites a value it was given.
      // A redacted value with nothing stored (a server renamed by hand) shows as empty, so the
      // file stops claiming a secret the server can't send. A failed read counts as stored.
      const stored = new Set<string>();
      for (const secretName of mcpServerSecretNames(withMoved)) {
        const value = yield* secretStore.get(secretName).pipe(Effect.option);
        if (Option.isNone(value) || Option.isSome(value.value)) stored.add(secretName);
      }
      const checked = forgetMissingMcpServerSecrets(withMoved, stored);
      if (checked.missing.length > 0) {
        yield* Effect.logWarning("MCP server secrets missing from the secret store", {
          variables: checked.missing,
        });
      }
      return checked.settings;
    },
  );

  const loadSettingsFromDisk = Effect.gen(function* () {
    let settings = managed.defaults;
    let legacyProviders: Readonly<Record<string, unknown>> | undefined;
    let legacySourceControl: Parameters<typeof migrateLegacySourceControlSettings>[1] = {};
    let parseFailure = Option.none<unknown>();

    if (yield* readConfigExists) {
      const file = decodeSettingsFile(yield* readRawConfig, managed);
      if (file.legacy !== undefined) {
        legacyProviders = file.legacy.providers;
        legacySourceControl = { bitbucket: file.legacy.bitbucket, github: file.legacy.github };
      }
      settings = file.settings;
      if (file.failure !== undefined) {
        parseFailure = Option.some(Cause.squash(file.failure));
        yield* Effect.logWarning("failed to parse settings.json, using defaults", {
          path: settingsPath,
          issues: Cause.pretty(file.failure),
          cause: file.failure,
        });
      }
    }
    // Settings saved by a server that kept the mode in `compactIdleThreads` move
    // it to `idleCompaction`, so that switch goes to clients as a boolean. The
    // defaults gain the field too, which tells clients this server reads modes.
    settings = withIdleCompaction(settings, globalIdleCompaction(settings));

    // A file that failed to decode must stay on disk for the user to repair.
    const settingsFileTrusted = Option.isNone(parseFailure);
    const readProviderHistory = sql<{
      readonly providerName: string;
      readonly providerInstanceId: string | null;
    }>`
      SELECT DISTINCT
        provider_name AS "providerName",
        provider_instance_id AS "providerInstanceId"
      FROM projection_thread_sessions
      WHERE provider_name IN ('cursor', 'opencode')
      UNION
      SELECT DISTINCT
        provider_name AS "providerName",
        provider_instance_id AS "providerInstanceId"
      FROM provider_session_runtime
      WHERE provider_name IN ('cursor', 'opencode')
    `.pipe(
      NodeSqliteClient.readOnly,
      Effect.mapError(
        (cause) =>
          new ServerSettingsError({
            settingsPath,
            operation: "read-provider-history",
            cause,
          }),
      ),
    );

    const legacyProjectRows =
      settings.projectSettingsFolded || !settingsFileTrusted
        ? []
        : yield* sql<LegacyProjectSettingsRow>`
          SELECT
            project_id AS "projectId",
            default_model_selection_json AS "defaultModelSelection",
            default_thread_env_mode AS "defaultThreadEnvMode",
            auto_pull AS "autoPull",
            scripts_json AS "scripts"
          FROM projection_projects
          WHERE deleted_at IS NULL
        `.pipe(
            NodeSqliteClient.readOnly,
            Effect.mapError(
              (cause) =>
                new ServerSettingsError({
                  settingsPath,
                  operation: "read-project-settings",
                  cause,
                }),
            ),
          );

    const loaded = migrateProviderDisplayNames(
      normalizeProviderInstances(
        legacyProviders === undefined
          ? settings
          : migrateLegacyProviderSettings(settings, legacyProviders, yield* readProviderHistory),
      ),
    );
    const folded = settingsFileTrusted
      ? foldLegacyProjectSettings(loaded, legacyProjectRows)
      : loaded;
    // Remove retired keys only after copying secrets and writing the new file; failures retry on next load.
    const legacySecretsCopied = yield* Effect.forEach(
      settingsFileTrusted
        ? migrateLegacySourceControlSettings(folded, legacySourceControl).secretMoves
        : [],
      (move) =>
        secretStore.get(move.from).pipe(
          Effect.flatMap((secret) =>
            Option.isNone(secret) ? Effect.void : secretStore.set(move.to, secret.value),
          ),
          Effect.as(true),
          Effect.catch(() =>
            Effect.logWarning("failed to copy a source control secret to its new name", {
              secretName: move.to,
            }).pipe(Effect.as(false)),
          ),
        ),
    ).pipe(Effect.map((copied) => copied.every(Boolean)));
    const hasLegacySourceControl =
      settingsFileTrusted &&
      legacySecretsCopied &&
      (legacySourceControl.bitbucket !== undefined || legacySourceControl.github !== undefined);
    const sourceControlMigration = hasLegacySourceControl
      ? migrateLegacySourceControlSettings(folded, legacySourceControl)
      : { settings: folded, secretMoves: [] };
    const migrated = settingsFileTrusted
      ? yield* moveInlineSettingsSecrets(sourceControlMigration.settings)
      : folded;
    if (
      migrated !== loaded ||
      (settingsFileTrusted && legacyProviders !== undefined) ||
      hasLegacySourceControl
    ) {
      yield* writeSettingsAtomically(migrated);
      for (const move of sourceControlMigration.secretMoves) {
        yield* secretStore.remove(move.from).pipe(Effect.ignore);
      }
    }
    return { settings: migrated, parseFailure };
  });

  const settingsCache = yield* Cache.makeWith((_key: typeof cacheKey) => loadSettingsFromDisk, {
    capacity: 1,
    timeToLive: (exit) => (Exit.isSuccess(exit) ? Duration.infinity : Duration.zero),
  });

  const getSettingsFromCache = Cache.get(settingsCache, cacheKey);
  const reloadSettings = Cache.invalidate(settingsCache, cacheKey).pipe(
    Effect.andThen(Cache.get(settingsCache, cacheKey)),
  );

  const materializeSettingsSecrets = Effect.fn("serverSettings.materializeSettingsSecrets")(
    function* (settings: ServerSettings): Effect.fn.Return<ServerSettings, ServerSettingsError> {
      const storedSecrets = new Map<string, string>();
      const pending = new Map<string, SettingsSecret>();
      mapSettingsSecrets(settings, (secret) => {
        if (secret.sensitive && secret.redacted) pending.set(secret.secretName, secret);
        return secret;
      });
      for (const secret of pending.values()) {
        const value = yield* secretStore.get(secret.secretName).pipe(
          Effect.mapError(
            (cause) =>
              new ServerSettingsError({
                settingsPath,
                operation: "read-secret",
                cause,
              }),
          ),
        );
        storedSecrets.set(
          secret.secretName,
          Option.isSome(value) ? textDecoder.decode(value.value) : "",
        );
      }
      const mcpSecrets = new Map<string, string>();
      for (const secretName of mcpServerSecretNames(settings)) {
        const value = yield* secretStore
          .get(secretName)
          .pipe(
            Effect.mapError(
              (cause) => new ServerSettingsError({ settingsPath, operation: "read-secret", cause }),
            ),
          );
        if (Option.isSome(value)) mcpSecrets.set(secretName, textDecoder.decode(value.value));
      }
      return materializeMcpServerSecrets(
        mapSettingsSecrets(settings, (secret) => ({
          value:
            secret.sensitive && secret.redacted
              ? (storedSecrets.get(secret.secretName) ?? "")
              : secret.value,
          redacted: false,
        })),
        mcpSecrets,
      );
    },
  );

  // Background sweeps read settings every few seconds; reading secret files each time is wasted.
  // Every secret write rewrites the settings file, so a new cached object implies fresh secrets.
  let materialized: {
    readonly source: ServerSettings;
    readonly fleet: FleetPolicy.FleetPolicySnapshot;
    readonly value: ServerSettings;
  } | null = null;
  // Odd while a save changes secrets. A read overlapping one may pair the old settings with the
  // new secrets, so it returns the last whole snapshot instead, or waits when there is none.
  let secretWriteGeneration = 0;
  const bumpSecretWriteGeneration = Effect.sync(() => {
    secretWriteGeneration++;
  });
  // The UI can recover with defaults after a decode failure. A credential resolver
  // must never interpret those defaults as permission to use a machine login.
  const materialize = (trusted: boolean): Effect.Effect<ServerSettings, ServerSettingsError> =>
    Effect.suspend(() => {
      const generation = secretWriteGeneration;
      return Effect.all([getSettingsFromCache, readFleetSnapshot]).pipe(
        Effect.flatMap(([{ settings: source, parseFailure }, fleet]) => {
          if (trusted && Option.isSome(parseFailure))
            return Effect.fail(
              new ServerSettingsError({
                settingsPath,
                operation: "read-file",
                cause: parseFailure.value,
              }),
            );
          if (materialized?.source === source && materialized.fleet === fleet) {
            return Effect.succeed(materialized.value);
          }
          return materializeSettingsSecrets(source).pipe(
            Effect.flatMap((settings) => {
              if (generation % 2 === 0 && generation === secretWriteGeneration) {
                materialized = { source, fleet, value: toEffective(settings, fleet) };
                credentials.initialize(materialized.value);
                return Effect.succeed(materialized.value);
              }
              return materialized === null || trusted
                ? writeSemaphore.withPermits(1)(materialize(trusted))
                : Effect.succeed(materialized.value);
            }),
          );
        }),
      );
    });

  const getMaterializedSettings = materialize(false);
  type SecretChange = {
    readonly secretName: string;
  } & (
    | { readonly kind: "write"; readonly value: Uint8Array }
    // A renamed MCP server or variable: the value moves to the new name.
    | { readonly kind: "copy"; readonly from: string }
    | { readonly kind: "remove"; readonly operation: "remove-secret" | "remove-stale-secret" }
  );

  const persistSettingsSecrets = (current: ServerSettings, next: ServerSettings) =>
    Effect.sync(() => {
      // Only sensitive rows own a stored secret; a plain duplicate must not hide one from cleanup.
      const previous = new Map<string, SettingsSecret>();
      const inlineValues = new Map<string, string>();
      mapSettingsSecrets(current, (secret) => {
        if (!secret.sensitive) return secret;
        previous.set(secret.secretName, secret);
        if (!secret.redacted && secret.value.length > 0) {
          inlineValues.set(secret.secretName, secret.value);
        }
        return secret;
      });
      const changes: SecretChange[] = [];
      const nextSecretNames = new Set<string>();
      const keptSecretNames = new Set<string>();
      const writtenSecretNames = new Set<string>();
      const inlineWrites = new Map<string, SecretChange>();
      const settings = mapSettingsSecrets(withEchoedSecretReferences(current, next), (secret) => {
        const metadata = { secretName: secret.secretName };
        if (!secret.sensitive) {
          changes.push({ ...metadata, kind: "remove", operation: "remove-secret" });
          return { value: secret.value, redacted: false };
        }
        if (secret.redacted) {
          keptSecretNames.add(secret.secretName);
          nextSecretNames.add(secret.secretName);
          const inlineValue = inlineValues.get(secret.secretName);
          if (inlineValue !== undefined) {
            inlineWrites.set(secret.secretName, {
              ...metadata,
              kind: "write",
              value: textEncoder.encode(inlineValue),
            });
          }
          return { value: "", redacted: true };
        }
        if (secret.value.length === 0) {
          changes.push({ ...metadata, kind: "remove", operation: "remove-secret" });
          return { value: "", redacted: false };
        }
        nextSecretNames.add(secret.secretName);
        writtenSecretNames.add(secret.secretName);
        changes.push({ ...metadata, kind: "write", value: textEncoder.encode(secret.value) });
        return { value: "", redacted: true };
      });
      // A legacy inline value only moves to the store when no row in this save replaces it.
      for (const [secretName, change] of inlineWrites) {
        if (!writtenSecretNames.has(secretName)) changes.push(change);
      }
      for (const secret of previous.values()) {
        if (nextSecretNames.has(secret.secretName)) continue;
        if (changes.some((change) => change.secretName === secret.secretName)) continue;
        changes.push({
          kind: "remove",
          secretName: secret.secretName,
          operation: "remove-stale-secret",
        });
      }
      // A redacted row still claims its stored secret, so a duplicate row must not remove it.
      const kept = changes.filter(
        (change) => change.kind === "write" || !keptSecretNames.has(change.secretName),
      );
      // MCP server variables keep their own secret names, which follow a rename.
      const mcp = planMcpServerSecrets(current, settings);
      for (const change of mcp.changes) {
        kept.push(
          change.kind === "write"
            ? {
                kind: "write",
                secretName: change.secretName,
                value: textEncoder.encode(change.value),
              }
            : change.kind === "copy"
              ? { kind: "copy", secretName: change.secretName, from: change.from }
              : { kind: "remove", secretName: change.secretName, operation: "remove-secret" },
        );
      }
      return { settings: mcp.settings, changes: kept };
    });

  const rollbackSettingsSecretWrites = (
    writes: ReadonlyArray<{
      readonly secretName: string;
      readonly previousValue: Option.Option<Uint8Array>;
    }>,
  ) =>
    Effect.forEach(
      writes.toReversed(),
      (write) =>
        (Option.isSome(write.previousValue)
          ? secretStore.set(write.secretName, write.previousValue.value)
          : secretStore.remove(write.secretName)
        ).pipe(
          Effect.catch((cause) =>
            Effect.logWarning("failed to roll back settings secret", {
              secretName: write.secretName,
              cause,
            }),
          ),
        ),
      { discard: true },
    );

  const applySettingsSecretChanges = (changes: ReadonlyArray<SecretChange>) => {
    const applied: Array<{
      readonly secretName: string;
      readonly previousValue: Option.Option<Uint8Array>;
    }> = [];
    const rollback = Effect.suspend(() => rollbackSettingsSecretWrites(applied));
    const readSecret = (change: SecretChange, secretName: string) =>
      secretStore.get(secretName).pipe(
        Effect.mapError(
          (cause) =>
            new ServerSettingsError({
              settingsPath,
              operation: "read-secret",
              cause,
            }),
        ),
      );
    const apply = (copied: ReadonlyMap<string, Option.Option<Uint8Array>>) =>
      Effect.forEach(
        changes,
        (change) =>
          Effect.gen(function* () {
            let value: Uint8Array | undefined;
            if (change.kind === "write") value = change.value;
            if (change.kind === "copy") {
              const source = copied.get(change.secretName) ?? Option.none();
              // With nothing to copy, the target is removed: its value belongs to the replaced config.
              if (Option.isSome(source)) value = source.value;
            }
            const previousValue = yield* readSecret(change, change.secretName);
            // A store operation may mutate before reporting an error (for example chmod after rename).
            applied.push({ ...change, previousValue });
            yield* (
              value !== undefined
                ? secretStore.set(change.secretName, value)
                : secretStore.remove(change.secretName)
            ).pipe(
              Effect.mapError(
                (cause) =>
                  new ServerSettingsError({
                    settingsPath,
                    operation:
                      change.kind === "remove"
                        ? change.operation
                        : value === undefined
                          ? "remove-secret"
                          : "write-secret",
                    cause,
                  }),
              ),
            );
          }),
        { discard: true },
      );
    // Every copy reads its source before anything is written or removed, so a
    // rename that swaps two names, or drops the old one, still moves both values.
    return Effect.forEach(
      changes.filter((change) => change.kind === "copy"),
      (change) =>
        readSecret(change, change.from).pipe(
          Effect.map((source) => [change.secretName, source] as const),
        ),
    ).pipe(
      Effect.flatMap((sources) => apply(new Map(sources))),
      Effect.tapError(() => rollback),
      Effect.as(rollback),
    );
  };

  const updateAndPersistSettings = (
    patch: ServerSettingsPatch,
    update: (
      current: ServerSettings,
      /** The settings as clients see them: locks and limits laid over `current`. */
      seen: ServerSettings,
    ) => Effect.Effect<ServerSettings, ServerSettingsError>,
    scope?: "machine" | "fleet",
  ): Effect.Effect<ServerSettings, ServerSettingsError> =>
    writeSemaphore
      .withPermits(1)(
        Effect.gen(function* () {
          const { settings: current, parseFailure } = yield* reloadSettings;
          if (Option.isSome(parseFailure)) {
            return yield* new ServerSettingsError({
              settingsPath,
              operation: "read-file",
              cause: parseFailure.value,
            });
          }
          // An older client echoes a reference as the redacted marker; restore it before vetting so
          // a removed provider's reference is cleared below rather than restored by persistence.
          // Replicated values are edited as they show; the fleet journal takes them below.
          const fleet = yield* readFleetSnapshot;
          const shown = FleetPolicy.applyPolicySnapshot(current, fleet);
          // The clients' view costs a full overlay: only a routing precondition reads it.
          const seen =
            patch.accountRoutingExpected === undefined ? shown : toEffective(current, fleet);
          const proposed = yield* update(shown, seen);
          if (proposed === shown)
            return {
              resolved: yield* getMaterializedSettings,
              retiredHomes: new Map<string, string>(),
            };
          const updated = withoutRedirectedSecrets(
            current,
            withEchoedObservabilityUrls(current, withEchoedSecretReferences(current, proposed)),
          );
          if (
            (patch.sourceControlProfiles || patch.sourceControlProfileIds) &&
            !validProfileBindings(updated, current, SECRET_REDACTED, patch)
          ) {
            return yield* new ServerSettingsError({
              operation: "normalize",
              settingsPath,
              cause: "Invalid source control profile or assignment.",
            });
          }
          const removed = Object.keys(patch.sourceControlProfiles ?? {}).filter(
            (id) => current.sourceControlProfiles[id] && !updated.sourceControlProfiles[id],
          );
          for (const id of Object.keys(patch.sourceControlProfiles ?? {})) {
            if (!updated.sourceControlProfiles[id] || current.sourceControlProfiles[id]) continue;
            const home = profileHome(pathService, stateDir, id);
            if (
              !home ||
              (yield* fs.exists(home).pipe(Effect.orElseSucceed(() => true))) ||
              (yield* fs.exists(home + ".retiring").pipe(Effect.orElseSucceed(() => true)))
            )
              return yield* new ServerSettingsError({
                operation: "normalize",
                settingsPath,
                cause: "The profile directory is already in use. Create a new profile.",
              });
          }
          if (removed.length) {
            for (const id of removed) retiring.add(id);
            const reserved = removed.some((id) => opening.has(id));
            const active = yield* profileSessions.active;
            if (reserved || removed.some((id) => active.has(id)))
              return yield* new ServerSettingsError({
                operation: "normalize",
                settingsPath,
                cause:
                  "This profile is in use. Close its sign-in terminal or wait for the command to finish and retry.",
              });
          }
          // Vet before secrets: a variable the policy hides from clients is not one they removed.
          const vetted = managed.vetWrite(shown, yield* normalizeServerSettings(updated), patch);
          if (vetted._tag === "Locked") {
            return yield* new ServerSettingsError({
              settingsPath,
              operation: "write-managed-setting",
              managedSetting: vetted.path,
              managedBy: managedPolicy?.organization,
            });
          }
          const vettedProviders = managedProviders.vetWrite(current, vetted.settings);
          if (vettedProviders._tag === "Locked") {
            return yield* new ServerSettingsError({
              settingsPath,
              operation: "write-managed-setting",
              managedSetting: vettedProviders.path,
              managedBy: managedPolicy?.organization,
            });
          }
          if (vettedProviders._tag === "Disallowed") {
            return yield* new ServerSettingsError({
              settingsPath,
              operation: "use-disallowed-provider",
              providerInstanceId: vettedProviders.instanceId,
              providerLabel: vettedProviders.label,
              managedBy: managedPolicy?.organization,
            });
          }
          const local = yield* fleetPolicy
            .recordSettingsEdit({
              before: shown,
              after: vettedProviders.settings,
              stored: current,
              ...(scope === undefined ? {} : { scope, requested: Object.keys(patch) }),
            })
            .pipe(
              Effect.mapError(
                (cause) =>
                  new ServerSettingsError({
                    settingsPath,
                    operation: "write-fleet-setting",
                    cause,
                  }),
              ),
            );
          // After vetting, which can keep stored variables a policy hides from clients.
          const persisted = yield* persistSettingsSecrets(
            current,
            withoutRemovedSecretProviderReferences(current, local),
          );
          const next = yield* normalizeServerSettings(persisted.settings);
          const retiredHomes = new Map<string, string>();
          const resolved = yield* Effect.uninterruptibleMask(() =>
            Effect.gen(function* () {
              yield* bumpSecretWriteGeneration;
              const rollbackSecretChanges = yield* applySettingsSecretChanges(persisted.changes);
              const materializedExit = yield* Effect.exit(materializeSettingsSecrets(next));
              if (Exit.isFailure(materializedExit)) {
                yield* rollbackSecretChanges;
                return yield* Effect.failCause(materializedExit.cause);
              }
              // A failed retirement leaves the assignment recoverable. Only a rename runs here;
              // the cleanup worker removes detached CLI caches after publication.
              const writeExit = yield* Effect.exit(
                Effect.gen(function* () {
                  for (const id of removed) {
                    const home = profileHome(pathService, stateDir, id);
                    if (!home) continue;
                    const retired = home + ".retiring";
                    const moved = yield* fs.rename(home, retired).pipe(
                      Effect.as(true),
                      Effect.catch((cause) =>
                        cause.reason._tag === "NotFound"
                          ? Effect.succeed(false)
                          : Effect.fail(
                              new ServerSettingsError({
                                operation: "write-file",
                                settingsPath,
                                cause,
                              }),
                            ),
                      ),
                    );
                    if (moved) retiredHomes.set(home, retired);
                  }
                  yield* writeSettingsAtomically(next);
                }),
              );
              if (Exit.isFailure(writeExit)) {
                for (const [home, retired] of retiredHomes)
                  yield* fs
                    .rename(retired, home)
                    .pipe(
                      Effect.catch(() =>
                        Effect.logWarning(
                          "Could not restore a source control profile after a failed settings write",
                        ),
                      ),
                    );
                yield* rollbackSecretChanges;
                return yield* Effect.failCause(writeExit.cause);
              }
              yield* Cache.set(settingsCache, cacheKey, {
                settings: next,
                parseFailure: Option.none(),
              });
              const fleet = yield* readFleetSnapshot;
              materialized = {
                source: next,
                fleet,
                value: toEffective(materializedExit.value, fleet),
              };
              return materialized.value;
            }).pipe(Effect.ensuring(bumpSecretWriteGeneration)),
          );
          yield* emitChange(resolved);

          return { resolved, retiredHomes };
        }).pipe(Effect.ensuring(Effect.sync(() => retiring.clear()))),
      )
      .pipe(
        Effect.tap(({ retiredHomes }) =>
          Effect.forEach(retiredHomes.values(), (home) => Queue.offer(cleanup, home), {
            discard: true,
          }),
        ),
        Effect.map(({ resolved }) => resolved),
      );

  const withSettingsSnapshot: ServerSettingsService["Service"]["withSettingsSnapshot"] = (use) =>
    writeSemaphore.withPermits(1)(getMaterializedSettings.pipe(Effect.flatMap(use)));

  // Changes carry secrets read under the lock, so a late consumer can't pair them with a later save.
  const revalidateAndEmit = writeSemaphore.withPermits(1)(
    Effect.gen(function* () {
      const { settings } = yield* reloadSettings;
      const fleet = yield* readFleetSnapshot;
      const value = yield* getMaterializedSettings.pipe(
        Effect.catch((error) =>
          Effect.logWarning("failed to materialize settings secrets", {
            operation: error.operation,
            providerInstanceId: error.providerInstanceId,
            cause: error.cause,
          }).pipe(Effect.as(toEffective(settings, fleet))),
        ),
      );
      yield* emitChange(value);
    }),
  );

  // `ready` completes once the watch is registered, or once it fails to be.
  const watchFileChanges = (filePath: string, ready: Deferred.Deferred<void>) => {
    const directory = pathService.dirname(filePath);
    const fileName = pathService.basename(filePath);
    const resolvedFilePath = pathService.resolve(filePath);
    const markReady = () => Deferred.doneUnsafe(ready, Exit.void);
    return fs.watch(directory, { onReady: markReady }).pipe(
      Stream.filter(
        (event) =>
          event.path === fileName ||
          event.path === filePath ||
          pathService.resolve(directory, event.path) === resolvedFilePath,
      ),
      Stream.as(undefined),
      Stream.ensuring(Effect.sync(markReady)),
    );
  };

  // A directory watch follows the directory's inode, so when the target's
  // directory is renamed away and another takes its path, watch the new one.
  const watchLinkTargetChanges = (linkTargetPath: string, ready: Deferred.Deferred<void>) =>
    watchDirectoryReplacements(
      (parentReady) => watchFileChanges(pathService.dirname(linkTargetPath), parentReady),
      Stream.unwrap(
        Effect.gen(function* () {
          const registered = yield* Deferred.make<void>();
          return Stream.merge(
            watchFileChanges(linkTargetPath, registered).pipe(Stream.ignoreCause({ log: true })),
            // Startup reloads once ready. Later watches trigger their own reload.
            Stream.fromEffect(
              Deferred.await(registered).pipe(Effect.andThen(Deferred.succeed(ready, undefined))),
            ).pipe(
              Stream.filter((completedStartup) => !completedStartup),
              Stream.as(undefined),
            ),
          );
        }),
      ),
    );

  const startWatcher = Effect.gen(function* () {
    const settingsDir = pathService.dirname(settingsPath);

    yield* fs.makeDirectory(settingsDir, { recursive: true }).pipe(
      Effect.mapError(
        (cause) =>
          new ServerSettingsError({
            settingsPath,
            operation: "prepare-directory",
            cause,
          }),
      ),
    );

    const revalidateAndEmitSafely = revalidateAndEmit.pipe(Effect.ignoreCause({ log: true }));
    // Operations applied from peers change what settings show without touching the file.
    yield* fleetPolicy.changes.pipe(
      Stream.filter((change) => !change.fromSettings),
      Stream.runForEach(() => revalidateAndEmitSafely),
      Effect.forkIn(watcherScope),
    );

    // Watch symlink targets' directories for rewrites; re-resolve link changes to follow repointing.
    const watchLinkTarget = Effect.gen(function* () {
      const linkTargetPath = yield* resolveSymlinkTarget(settingsPath).pipe(
        Effect.provideService(FileSystem.FileSystem, fs),
        Effect.provideService(Path.Path, pathService),
      );
      if (linkTargetPath === pathService.resolve(settingsPath)) {
        return Option.none<string>();
      }
      yield* fs
        .makeDirectory(pathService.dirname(linkTargetPath), { recursive: true })
        .pipe(Effect.ignore({ log: true }));
      return Option.some(linkTargetPath);
    }).pipe(Effect.orElseSucceed(() => Option.none<string>()));

    const settingsReady = yield* Deferred.make<void>();
    const linkTargetReady = yield* Deferred.make<void>();
    yield* Effect.gen(function* () {
      const [settingsEvents, resolveEvents] = yield* watchFileChanges(
        settingsPath,
        settingsReady,
      ).pipe(
        Stream.ignoreCause({ log: true }),
        Stream.broadcastN({ n: 2, capacity: 1, strategy: "sliding" }),
      );
      // Buffer settings path changes while resolving the first target.
      const linkTargetEvents = Stream.fromEffect(
        Deferred.await(settingsReady).pipe(Effect.andThen(watchLinkTarget)),
      ).pipe(
        Stream.concat(resolveEvents.pipe(Stream.mapEffect(() => watchLinkTarget))),
        Stream.changes,
        Stream.switchMap(
          Option.match({
            onNone: () =>
              Stream.fromEffect(Deferred.succeed(linkTargetReady, undefined)).pipe(Stream.drain),
            onSome: (linkTargetPath) => watchLinkTargetChanges(linkTargetPath, linkTargetReady),
          }),
        ),
      );

      // Saves emit multiple events; fs.watch may fire before content is flushed.
      yield* Stream.merge(settingsEvents, linkTargetEvents).pipe(
        Stream.debounce(Duration.millis(100)),
        Stream.runForEach(() => revalidateAndEmitSafely),
      );
    }).pipe(
      Effect.scoped,
      Effect.ignoreCause({ log: true }),
      Effect.ensuring(Deferred.succeed(linkTargetReady, undefined)),
      Effect.forkIn(watcherScope),
    );
    // Edits made once `start` returns must reach a registered watch.
    yield* Deferred.await(linkTargetReady);
  });

  const start = Effect.gen(function* () {
    const shouldStart = yield* Ref.modify(startedRef, (started) => [!started, true]);
    if (!shouldStart) {
      return yield* Deferred.await(startedDeferred);
    }

    const startup = Effect.gen(function* () {
      yield* startWatcher;
      const committed = yield* reloadSettings;
      if (
        Option.isNone(committed.parseFailure) &&
        (yield* fs.exists(settingsPath).pipe(Effect.orElseSucceed(() => false)))
      )
        yield* resumeCleanup(committed.settings);
    });

    const startupExit = yield* Effect.exit(startup);
    if (startupExit._tag === "Failure") {
      yield* Deferred.failCause(startedDeferred, startupExit.cause).pipe(Effect.orDie);
      return yield* Effect.failCause(startupExit.cause);
    }

    yield* Deferred.succeed(startedDeferred, undefined).pipe(Effect.orDie);
  });

  return {
    managedPolicy,
    start,
    ready: Deferred.await(startedDeferred),
    getSettings: getMaterializedSettings,
    ...credentials.service(materialize(true), settingsPath),
    reconcileForgeAssignments: (change) =>
      updateAndPersistSettings({}, (current) =>
        Effect.succeed(reconcileForgeAssignments(current, change)),
      ),
    updateSettings: (patch, options = {}) =>
      updateAndPersistSettings(
        patch,
        (current, seen) =>
          ensureSecretProviderWritesAllowed(patch, settingsPath).pipe(
            Effect.andThen(() => applySettingsEdit(current, patch, options, seen)),
          ),
        options?.scope,
      ),
    updateProviderInstance: (mutation, patch = {}) =>
      updateAndPersistSettings(patch, (current, seen) =>
        Effect.gen(function* () {
          yield* ensureSecretProviderWritesAllowed(patch, settingsPath);
          yield* ensureProviderInstanceMutationAllowed(current, mutation, settingsPath);
          yield* routingStillExpected(seen, patch);
          const patched = applyServerSettingsPatch(current, patch);
          return applyProviderInstanceMutation(patched, mutation);
        }),
      ),
    updateProjectMcpServer: (projectId, name, server) =>
      updateAndPersistSettings({}, (current) =>
        Effect.succeed(setProjectMcpServer(current, projectId, name, server)),
      ),
    updateDockerPolicy: (update) =>
      updateAndPersistSettings({}, (current) =>
        Effect.succeed({ ...current, dockerPolicy: update(current.dockerPolicy) }),
      ),
    withSettingsSnapshot,
    get streamChanges() {
      return Stream.fromPubSub(changesPubSub);
    },
    get subscribeChanges() {
      return PubSub.subscribe(changesPubSub).pipe(
        Effect.map((subscription) => Stream.fromSubscription(subscription)),
      );
    },
  } satisfies ServerSettingsService["Service"];
});

export const layer = Layer.effect(ServerSettingsService, make);

/**
 * Whether the user turned off `server`'s MCP sign-in notice on this environment, or turned the
 * agent's own server of that name off.
 */
export const mcpSignInNoticeDismissed = (
  settings: Option.Option<ServerSettingsService["Service"]>,
  server: string,
) =>
  Option.isNone(settings)
    ? Effect.succeed(false)
    : settings.value.getSettings.pipe(
        Effect.map(
          (current) =>
            current.dismissedMcpSignIns.includes(server) || isAgentMcpServerOff(current, server),
        ),
        Effect.orElseSucceed(() => false),
      );
