import {
  type EnvironmentId,
  type ProjectId,
  ProviderInstanceId,
  SERVER_SETTINGS_DEFAULTS_DIGEST,
  type ServerConfig,
  type ServerFeatureFlags,
  applyWorkflowRunsUpdate,
  resolveProviderInstanceEnabledFor,
  shouldRecommendDatabaseCompaction,
  USAGE_CONTRACT_VERSION,
  UsageSummary,
  type UsageSummaryInput,
  type WorkflowRunsAboutInput,
  type WorkflowRunsSnapshot,
  WS_METHODS,
} from "@noli/contracts";
import { KEYBINDINGS_DEFAULTS_DIGEST, mergeWithDefaultKeybindings } from "@noli/shared/keybindings";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Equal from "effect/Equal";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";
import { AsyncResult, Atom, AtomRegistry } from "effect/reactivity";

import {
  createAtomCommandScheduler,
  createEnvironmentRpcCommand,
  createEnvironmentQueryAtomFamily,
  createEnvironmentRpcQueryAtomFamily,
  createEnvironmentRpcSubscriptionAtomFamily,
  createEnvironmentSubscriptionAtomFamily,
} from "./runtime.ts";
import * as EnvironmentRegistry from "../connection/registry.ts";
import { safeErrorLogAttributes } from "../errors/safeLog.ts";
import * as Persistence from "../platform/persistence.ts";
import { persistQuery, type QueryPersistence } from "./queryPersistence.ts";
import { sameData } from "./sameData.ts";
import {
  allWorkflowRunNodes,
  groupWorkflowRuns,
  type WorkflowRunNode,
  workflowRunRefreshKey,
} from "../workflows.ts";
import { request, requestGuarded, subscribe, type EnvironmentRpcInput } from "../rpc/client.ts";
import { bumpMcpGatewayRevision, mcpGatewayRevision } from "./mcpGatewayRevision.ts";
import { autoEffortProvidersAtom } from "./autoEffortProviders.ts";
import * as EnvironmentServers from "./environmentServers.ts";
import {
  EMPTY_SERVER_LIFECYCLE_STATE,
  type EnvironmentServerLifecycleState,
  type FetchedWorkspaceSnapshot,
  makeServerConfigValueResolver,
  resolveServerWelcomeState,
} from "./environmentServers.ts";

export type { ServerConfigProjection } from "./serverConfigProjection.ts";
export {
  type EnvironmentServerWelcomeState,
  type FetchedMachineCatalog,
  type ServerConfigSubscriptionOptions,
} from "./environmentServers.ts";
export * as EnvironmentServers from "./environmentServers.ts";

function mapLifecycleResult<A, E>(
  result: AsyncResult.AsyncResult<EnvironmentServerLifecycleState, E>,
  select: (state: EnvironmentServerLifecycleState) => A | null,
): AsyncResult.AsyncResult<A, E> {
  return AsyncResult.flatMap(result, (state): AsyncResult.AsyncResult<A, E> => {
    const value = select(state);
    if (value === null) return AsyncResult.initial(result.waiting);
    return result._tag === "Success"
      ? AsyncResult.success(value, result)
      : AsyncResult.success(value, { waiting: result.waiting });
  });
}

/** Whether an environment's server turned on a feature flag; unset flags and unloaded configs are off. */
export function hasFeatureFlag(
  config: Pick<ServerConfig, "featureFlags"> | null | undefined,
  flag: keyof ServerFeatureFlags,
): boolean {
  return config?.featureFlags?.[flag] === true;
}

export function diagnosticsHistorySinceTimestamp(
  previous: Option.Option<{
    readonly windowMs: number;
    readonly bucketMs: number;
    readonly retainedSampleCount: number;
    readonly buckets: ReadonlyArray<{ readonly startedAt: DateTime.Utc }>;
  }>,
  input: { readonly sinceTimestamp?: number | undefined },
): number | undefined {
  if (input.sinceTimestamp !== undefined || Option.isNone(previous)) {
    return undefined;
  }
  const prev = previous.value;
  // A failed native read returns zero-filled buckets with no samples. Request full history next
  // so recovered samples backfill those buckets instead of only the incremental tail.
  if (
    !(prev.retainedSampleCount > 0) ||
    !Array.isArray(prev.buckets) ||
    prev.buckets.length === 0 ||
    typeof prev.windowMs !== "number" ||
    typeof prev.bucketMs !== "number"
  ) {
    return undefined;
  }
  const lastBucket = prev.buckets[prev.buckets.length - 1];
  if (lastBucket === undefined || !DateTime.isDateTime(lastBucket.startedAt)) {
    return undefined;
  }
  const ms = DateTime.toEpochMillis(lastBucket.startedAt);
  return Number.isSafeInteger(ms) && ms >= 0 ? ms : undefined;
}

function alignedDiagnosticsBucketStart(ms: number, bucketMs: number): number {
  return Math.floor(ms / bucketMs) * bucketMs;
}

export function mergeIncrementalDiagnosticsBuckets<
  Bucket extends { readonly startedAt: DateTime.Utc; readonly endedAt: DateTime.Utc },
>(
  previous: Option.Option<{
    readonly windowMs: number;
    readonly bucketMs: number;
    readonly buckets: ReadonlyArray<Bucket>;
  }>,
  incoming: {
    readonly readAt: DateTime.Utc;
    readonly windowMs: number;
    readonly bucketMs: number;
    readonly buckets: ReadonlyArray<Bucket>;
    readonly incremental?: boolean | undefined;
  },
): ReadonlyArray<Bucket> | null {
  if (
    incoming.incremental !== true ||
    Option.isNone(previous) ||
    !Array.isArray(previous.value.buckets) ||
    !Array.isArray(incoming.buckets) ||
    !DateTime.isDateTime(incoming.readAt) ||
    typeof incoming.windowMs !== "number" ||
    typeof incoming.bucketMs !== "number" ||
    incoming.bucketMs <= 0
  ) {
    return null;
  }
  const prev = previous.value;
  if (prev.windowMs !== incoming.windowMs || prev.bucketMs !== incoming.bucketMs) {
    return null;
  }
  const readAtMs = DateTime.toEpochMillis(incoming.readAt);
  const windowStartMs = readAtMs - incoming.windowMs;
  const bucketMs = incoming.bucketMs;

  const mergedBySlot = new Map<number, Bucket>();
  for (const bucket of incoming.buckets) {
    if (!DateTime.isDateTime(bucket.startedAt) || !DateTime.isDateTime(bucket.endedAt)) {
      return null;
    }
    const startMs = DateTime.toEpochMillis(bucket.startedAt);
    const endMs = DateTime.toEpochMillis(bucket.endedAt);
    if (startMs < windowStartMs || endMs <= startMs || endMs > readAtMs) {
      return null;
    }
    mergedBySlot.set(alignedDiagnosticsBucketStart(startMs, bucketMs), bucket);
  }

  // Only retain prior buckets fully inside [windowStartMs, readAtMs]; any bucket starting before
  // windowStartMs holds expired samples and must come recomputed from `incoming` (or a full read).
  for (const bucket of prev.buckets) {
    if (!DateTime.isDateTime(bucket.startedAt) || !DateTime.isDateTime(bucket.endedAt)) {
      continue;
    }
    const startMs = DateTime.toEpochMillis(bucket.startedAt);
    const endMs = DateTime.toEpochMillis(bucket.endedAt);
    if (startMs < windowStartMs || endMs <= startMs || endMs > readAtMs) {
      continue;
    }
    const slot = alignedDiagnosticsBucketStart(startMs, bucketMs);
    if (!mergedBySlot.has(slot)) {
      mergedBySlot.set(slot, bucket);
    }
  }

  const merged = [...mergedBySlot.values()].sort(
    (left, right) =>
      DateTime.toEpochMillis(left.startedAt) - DateTime.toEpochMillis(right.startedAt),
  );
  if (merged.length === 0) {
    return null;
  }
  if (
    DateTime.toEpochMillis(merged[0]!.startedAt) !== windowStartMs ||
    DateTime.toEpochMillis(merged[merged.length - 1]!.endedAt) !== readAtMs
  ) {
    return null;
  }
  for (let index = 1; index < merged.length; index += 1) {
    if (
      DateTime.toEpochMillis(merged[index - 1]!.endedAt) !==
      DateTime.toEpochMillis(merged[index]!.startedAt)
    ) {
      return null;
    }
  }
  return merged;
}

export function hydrateUsageSummary(reply: UsageSummary, base: UsageSummary | null): UsageSummary {
  if (
    reply.notModified !== true ||
    base === null ||
    reply.revision === undefined ||
    base.revision !== reply.revision
  ) {
    return reply;
  }
  const hydrated = { ...reply, buckets: base.buckets };
  delete hydrated.notModified;
  return hydrated;
}

/** A run about an item, with the environment that ran it. */
export interface WorkflowRunAboutRow {
  readonly environmentId: EnvironmentId;
  readonly node: WorkflowRunNode;
}

const USAGE_STALE_TIME_MS = 2 * 60_000;
const USAGE_IDLE_TTL_MS = 30 * 60_000;
const USAGE_MAX_STALE_MS = 60_000;

const baseUsageSummaryPersistence = persistQuery(UsageSummary);
const isHourlyUsagePersistenceKey = (key: string) => key.includes('"resolution":"hour"');
const usageSummaryPersistence: QueryPersistence<UsageSummary> = {
  load: (environmentId, key) =>
    isHourlyUsagePersistenceKey(key)
      ? Effect.succeedNone
      : baseUsageSummaryPersistence
          .load(environmentId, key)
          .pipe(
            Effect.map(
              Option.filter(
                (summary) =>
                  summary.contractVersion === USAGE_CONTRACT_VERSION &&
                  summary.notModified !== true,
              ),
            ),
          ),
  save: (environmentId, key, value) =>
    isHourlyUsagePersistenceKey(key) ||
    value.notModified === true ||
    value.sources.some((source) => source.refreshing === true)
      ? Effect.void
      : baseUsageSummaryPersistence.save(environmentId, key, value),
};

const agentMcpServersOffWriting = new Map<EnvironmentId, ReadonlyArray<string>>();

/**
 * Settings arrays are replaced whole and the settings stream lags a write, so each turn-off or
 * turn-on builds on this client's previous write until it settles. Another device can still race.
 */
export async function writeAgentMcpServerOff<A>(
  environmentId: EnvironmentId,
  current: ReadonlyArray<string>,
  change: { readonly server: string; readonly off: boolean },
  write: (disabledAgentMcpServers: ReadonlyArray<string>) => Promise<A>,
): Promise<A> {
  const base = agentMcpServersOffWriting.get(environmentId) ?? current;
  const others = base.filter((name) => name !== change.server);
  const next = change.off ? [...others, change.server] : others;
  agentMcpServersOffWriting.set(environmentId, next);
  try {
    return await write(next);
  } finally {
    if (agentMcpServersOffWriting.get(environmentId) === next) {
      agentMcpServersOffWriting.delete(environmentId);
    }
  }
}

/**
 * The config subscription's options come from `EnvironmentServers.layer`, which takes the
 * session's own options so only one config subscription opens per environment.
 */
export function createServerEnvironmentAtoms<R, E>(
  runtime: Atom.AtomRuntime<
    | EnvironmentRegistry.EnvironmentRegistry
    | Persistence.EnvironmentCacheStore
    | EnvironmentServers.EnvironmentServers
    | R,
    E
  >,
  options: {
    readonly initialConfigValueAtom: (
      environmentId: EnvironmentId,
    ) => Atom.Atom<ServerConfig | null>;
    /** Machine refresh replies carry no providers; the config stream already delivers them. */
    readonly omitRefreshedProviders?: boolean;
  },
) {
  const configScheduler = createAtomCommandScheduler();
  const configConcurrency = {
    mode: "serial" as const,
    key: ({ environmentId }: { readonly environmentId: string }) => environmentId,
  };
  // The runtime provides the service; a command's execute cannot require it.
  const configSubscription = Effect.map(
    Effect.serviceOption(EnvironmentServers.EnvironmentServers),
    Option.match({
      onNone: (): EnvironmentServers.ServerConfigSubscriptionOptions => ({}),
      onSome: (servers) => servers.subscription,
    }),
  );
  const requestsKeybindingsOverridesOnly = Effect.map(
    configSubscription,
    (subscription) =>
      subscription.omitKeybindings !== true && subscription.keybindingsOverridesOnly === true,
  );
  const configProjectionStreamFamily = Atom.family((environmentId: EnvironmentId) =>
    runtime.atom(
      Stream.unwrap(
        Effect.map(EnvironmentServers.EnvironmentServers, (servers) =>
          servers.projection(environmentId),
        ),
      ),
    ),
  );
  const configProjectionFamily = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => {
      const current = get(configProjectionStreamFamily(environmentId));
      return AsyncResult.flatMap(current, (projection) =>
        Option.match(projection, {
          onNone: () => AsyncResult.initial(current.waiting),
          onSome: (value) => AsyncResult.success(value, { waiting: current.waiting }),
        }),
      );
    }).pipe(Atom.withLabel(`environment-data:server:config-projection:${environmentId}`)),
  );
  const configProjection = (target: {
    readonly environmentId: EnvironmentId;
    readonly input: EnvironmentRpcInput<typeof WS_METHODS.subscribeServerConfig>;
  }) => configProjectionFamily(target.environmentId);
  const EMPTY_FETCHED_SNAPSHOTS: ReadonlyArray<FetchedWorkspaceSnapshot> = [];
  const fetchedWorkspaceSnapshotsResultAtom = Atom.family((environmentId: EnvironmentId) =>
    runtime.atom(
      Stream.unwrap(
        Effect.map(EnvironmentServers.EnvironmentServers, (servers) =>
          servers.workspaceSnapshots(environmentId),
        ),
      ),
      { initialValue: EMPTY_FETCHED_SNAPSHOTS },
    ),
  );
  const fetchedWorkspaceSnapshotsAtom = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) =>
      AsyncResult.getOrElse(
        get(fetchedWorkspaceSnapshotsResultAtom(environmentId)),
        () => EMPTY_FETCHED_SNAPSHOTS,
      ),
    ).pipe(Atom.withLabel(`environment-data:server:fetched-workspace-snapshots:${environmentId}`)),
  );
  const EMPTY_SKILL_MENTIONS: ReadonlyArray<EnvironmentServers.RetainedSkillMentions> = [];
  const skillMentionsResultAtom = Atom.family((environmentId: EnvironmentId) =>
    runtime.atom(
      Stream.unwrap(
        Effect.map(EnvironmentServers.EnvironmentServers, (servers) =>
          servers.skillMentions(environmentId),
        ),
      ),
      { initialValue: EMPTY_SKILL_MENTIONS },
    ),
  );
  const skillMentionsAtom = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) =>
      AsyncResult.getOrElse(
        get(skillMentionsResultAtom(environmentId)),
        () => EMPTY_SKILL_MENTIONS,
      ),
    ).pipe(Atom.withLabel(`environment-data:server:skill-mentions:${environmentId}`)),
  );
  const emptyConfigAtom = Atom.make<ServerConfig | null>(null).pipe(
    Atom.withLabel("environment-data:server:config:empty"),
  );
  const configValueAtom = Atom.family((environmentId: EnvironmentId | null) => {
    if (environmentId === null) {
      return emptyConfigAtom;
    }
    const resolve = makeServerConfigValueResolver();
    return Atom.make((get): ServerConfig | null =>
      resolve(
        AsyncResult.getOrElse(get(configProjection({ environmentId, input: {} })), () => null),
        get(options.initialConfigValueAtom(environmentId)),
        get(fetchedWorkspaceSnapshotsAtom(environmentId)),
      ),
    ).pipe(Atom.withLabel(`environment-data:server:config:${environmentId}`));
  });
  const settingsValueAtom = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => get(configValueAtom(environmentId))?.settings ?? null).pipe(
      Atom.withLabel(`environment-data:server:settings:${environmentId}`),
    ),
  );
  const hiddenThreadTagsAtom = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => {
      const settings = get(settingsValueAtom(environmentId));
      if (settings?.hideTaggedThreads !== true) return null;
      // Tags are trimmed on write; trim hand-edited entries so " private" still matches.
      const tags = settings.hiddenThreadTags.map((tag) => tag.trim()).filter((tag) => tag !== "");
      return tags.length > 0 ? tags : null;
    }).pipe(
      // Trimming makes a new array on every settings push; keep equal lists stable.
      Atom.withEquality(
        (a: ReadonlyArray<string> | null, b: ReadonlyArray<string> | null) =>
          a === b ||
          (a !== null &&
            b !== null &&
            a.length === b.length &&
            a.every((tag, index) => tag === b[index])),
      ),
      Atom.withLabel(`environment-data:server:hidden-thread-tags:${environmentId}`),
    ),
  );
  /** Whether the environment's Labs → Thread groups setting is on. Off until its config loads. */
  const threadGroupsEnabledAtom = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => get(settingsValueAtom(environmentId))?.threadGroupsEnabled === true).pipe(
      Atom.withLabel(`environment-data:server:thread-groups-enabled:${environmentId}`),
    ),
  );
  const usagePricesAtom = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => {
      const overrides = get(settingsValueAtom(environmentId))?.usagePriceOverrides ?? {};
      // Only changed prices should trigger another transcript scan. Settings
      // snapshots can recreate the same mapping in a different property order.
      return JSON.stringify(
        Object.keys(overrides)
          .sort()
          .map((model) => {
            const price = overrides[model]!;
            return [
              model,
              price.inputCostPerMillionTokens,
              price.outputCostPerMillionTokens,
              price.cacheReadCostPerMillionTokens,
              price.cacheWriteCostPerMillionTokens,
            ];
          }),
      );
    }).pipe(Atom.withLabel(`environment-data:server:usage-prices:${environmentId}`)),
  );
  const usageScanSettingsAtom = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => {
      const settings = get(settingsValueAtom(environmentId));
      const aliases = settings?.usageModelAliases ?? {};
      const instances = settings?.providerInstances ?? {};
      return JSON.stringify([
        get(usagePricesAtom(environmentId)),
        Object.keys(aliases)
          .sort()
          .map((model) => [model, aliases[model]]),
        // The server scans only enabled instances whose usage access is allowed.
        Object.entries(instances)
          .map(([id, instance]) => [
            id,
            resolveProviderInstanceEnabledFor(ProviderInstanceId.make(id), instance),
            instance.usageAccess,
          ])
          .sort(([a], [b]) => String(a).localeCompare(String(b))),
      ]);
    }).pipe(Atom.withLabel(`environment-data:server:usage-scan-settings:${environmentId}`)),
  );
  // Settings snapshots rebuild the filter object; only a changed filter should touch the Usage tab.
  const usageModelFilterAtom = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => get(settingsValueAtom(environmentId))?.usageModelFilter).pipe(
      Atom.withEquality((a, b) => JSON.stringify(a) === JSON.stringify(b)),
      Atom.withLabel(`environment-data:server:usage-model-filter:${environmentId}`),
    ),
  );
  const rawProvidersAtom = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => get(configValueAtom(environmentId))?.providers ?? null).pipe(
      Atom.withLabel(`environment-data:server:raw-providers:${environmentId}`),
    ),
  );
  const providersValueAtom = autoEffortProvidersAtom(rawProvidersAtom, settingsValueAtom);
  // Changes only when what `tools.list` reads does: MCP/skill settings or providers' skill scans.
  const toolsListInputs = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => {
      const settings = get(settingsValueAtom(environmentId));
      const providers = get(providersValueAtom(environmentId));
      return {
        mcpServers: settings?.mcpServers ?? null,
        disabledSkills: settings?.disabledSkills ?? null,
        projectToolOverrides:
          settings === null
            ? null
            : Object.fromEntries(
                Object.entries(settings.projectSettingsOverrides).flatMap(([projectId, override]) =>
                  override.mcpServers === undefined && override.disabledSkills === undefined
                    ? []
                    : [
                        [
                          projectId,
                          {
                            mcpServers: override.mcpServers,
                            disabledSkills: override.disabledSkills,
                          },
                        ],
                      ],
                ),
              ),
        providers:
          providers?.map((provider) => ({
            instanceId: provider.instanceId,
            enabled: provider.enabled,
            skills: provider.skills,
            workspaceSnapshots: provider.workspaceSnapshots?.map((snapshot) => ({
              cwd: snapshot.cwd,
              skills: snapshot.skills,
            })),
          })) ?? null,
      };
    }).pipe(Atom.withEquality(sameData)),
  );
  const mcpGatewayInputs = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => {
      const settings = get(settingsValueAtom(environmentId));
      return {
        enabled: settings?.mcpGatewayEnabled ?? false,
        mcpServers: settings?.mcpServers ?? null,
        secretProviders: settings?.secretProviders ?? null,
        revision: get(mcpGatewayRevision(environmentId)),
      };
    }).pipe(Atom.withEquality(sameData)),
  );
  /** A project's own servers on top: an agent can add or remove one while Settings shows them. */
  const projectMcpGatewayInputs = Atom.family((key: string) => {
    const [environmentId, projectId] = JSON.parse(key) as [EnvironmentId, ProjectId];
    return Atom.make((get) => ({
      environment: get(mcpGatewayInputs(environmentId)),
      mcpServers:
        get(settingsValueAtom(environmentId))?.projectSettingsOverrides[projectId]?.mcpServers ??
        null,
    })).pipe(Atom.withEquality(sameData));
  });
  // Only which servers sit at which addresses, and sign-ins, change an icon; other settings don't.
  const mcpServerIconInputs = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => {
      const servers = get(settingsValueAtom(environmentId))?.mcpServers ?? {};
      const addresses = Object.entries(servers)
        .map(([name, config]) =>
          config.transport.type === "http" ? `${name} ${config.transport.url}` : name,
        )
        .sort()
        .join("\n");
      return `${get(mcpGatewayRevision(environmentId))}\n${addresses}`;
    }),
  );
  const bumpMcpGateway = (registry: AtomRegistry.AtomRegistry, environmentId: EnvironmentId) =>
    Effect.sync(() => bumpMcpGatewayRevision(registry, environmentId));
  const lifecycleStateFamily = Atom.family((environmentId: EnvironmentId) =>
    runtime
      .atom(
        Stream.unwrap(
          Effect.map(EnvironmentServers.EnvironmentServers, (servers) =>
            servers.lifecycle(environmentId),
          ),
        ),
        { initialValue: EMPTY_SERVER_LIFECYCLE_STATE },
      )
      .pipe(Atom.withLabel(`environment-data:server:lifecycle-state:${environmentId}`)),
  );
  const welcomeFamily = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) =>
      mapLifecycleResult(get(lifecycleStateFamily(environmentId)), resolveServerWelcomeState),
    ).pipe(
      Atom.withEquality(Equal.equals),
      Atom.withLabel(`environment-data:server:welcome:${environmentId}`),
    ),
  );
  const legacyThreadMigrationFamily = Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) =>
      mapLifecycleResult(get(lifecycleStateFamily(environmentId)), (state) =>
        Option.getOrNull(state.legacyThreadMigration),
      ),
    ).pipe(
      Atom.withEquality(Equal.equals),
      Atom.withLabel(`environment-data:server:legacy-thread-migration:${environmentId}`),
    ),
  );
  const databaseStorage = createEnvironmentRpcSubscriptionAtomFamily(runtime, {
    label: "environment-data:server:database-storage",
    tag: WS_METHODS.serverGetDatabaseStorage,
    idleTtlMs: 0,
  });
  // Keyed by a JSON array of environment ids so one notice can list every machine.
  const databaseCompactionRecommendations = Atom.family((environmentIdsKey: string) => {
    const sources = (JSON.parse(environmentIdsKey) as EnvironmentId[]).map((environmentId) => ({
      environmentId,
      atom: databaseStorage({ environmentId, input: {} }),
    }));
    return Atom.make((get) =>
      sources
        .flatMap(({ environmentId, atom }) => {
          const result = get(atom);
          return result._tag === "Success" &&
            result.value !== null &&
            shouldRecommendDatabaseCompaction(result.value)
            ? [{ environmentId, status: result.value }]
            : [];
        })
        .sort((left, right) => right.status.reclaimableBytes - left.status.reclaimableBytes),
    ).pipe(
      Atom.withLabel(
        `environment-data:server:database-compaction-recommendations:${environmentIdsKey}`,
      ),
    );
  });
  const workflowsLive = createEnvironmentSubscriptionAtomFamily(runtime, {
    label: "environment-data:server:workflows:live",
    // Asks for what changed after the first list; a server older than that sends whole lists.
    subscribe: (input: EnvironmentRpcInput<typeof WS_METHODS.workflowsSubscribe>) =>
      subscribe(WS_METHODS.workflowsSubscribe, { ...input, changes: true }).pipe(
        Stream.mapAccum(
          (): WorkflowRunsSnapshot | undefined => undefined,
          (snapshot, update) => {
            const next = applyWorkflowRunsUpdate(snapshot, update);
            return [next, [next]] as const;
          },
        ),
      ),
  });
  const liveWorkflowSnapshot = (environmentId: EnvironmentId) => {
    const live = workflowsLive({ environmentId, input: {} });
    return (get: Atom.AtomContext) => Option.getOrUndefined(AsyncResult.value(get(live)));
  };
  // Keyed by a JSON array of environment ids, like the compaction notice, to read them as one.
  const workflowsLiveAcross = Atom.family((environmentIdsKey: string) => {
    const sources = (JSON.parse(environmentIdsKey) as EnvironmentId[]).map((environmentId) => ({
      environmentId,
      atom: workflowsLive({ environmentId, input: {} }),
    }));
    return Atom.make((get) =>
      sources.map(({ environmentId, atom }) => ({ environmentId, result: get(atom) })),
    ).pipe(Atom.withLabel(`environment-data:server:workflows:live-across:${environmentIdsKey}`));
  });
  // One change of a run or file at a time per target, so a double click does not act twice.
  const workflowRunConcurrency = {
    mode: "singleFlight" as const,
    key: ({ environmentId, input }: { environmentId: EnvironmentId; input: { runId: string } }) =>
      JSON.stringify([environmentId, input.runId]),
  };
  const workflowDefinitionScheduler = createAtomCommandScheduler();
  const workflowDefinitionConcurrency = {
    mode: "serial" as const,
    key: ({ environmentId, input }: { environmentId: EnvironmentId; input: { name: string } }) =>
      JSON.stringify([environmentId, input.name]),
  };
  const welcome = (target: {
    readonly environmentId: EnvironmentId;
    readonly input: EnvironmentRpcInput<typeof WS_METHODS.subscribeServerLifecycle>;
  }) => welcomeFamily(target.environmentId);
  const legacyThreadMigration = (target: {
    readonly environmentId: EnvironmentId;
    readonly input: EnvironmentRpcInput<typeof WS_METHODS.subscribeServerLifecycle>;
  }) => legacyThreadMigrationFamily(target.environmentId);
  const updateSettings = createEnvironmentRpcCommand(runtime, {
    label: "environment-data:server:update-settings",
    tag: WS_METHODS.serverUpdateSettings,
    scheduler: configScheduler,
    concurrency: configConcurrency,
    execute: Effect.fnUntraced(function* (input) {
      const { sparseSettings } = yield* configSubscription;
      const requestSparse = input.sparseResult ?? (sparseSettings === true ? true : undefined);
      return yield* requestGuarded(
        WS_METHODS.serverUpdateSettings,
        requestSparse === true
          ? {
              ...input,
              sparseResult: true,
              settingsDefaultsDigest:
                input.settingsDefaultsDigest ?? SERVER_SETTINGS_DEFAULTS_DIGEST,
            }
          : input,
      );
    }),
  });

  // A server that predates the method refuses it, so an edit meant for one machine fails loudly.
  const updateScopedSettings = createEnvironmentRpcCommand(runtime, {
    label: "environment-data:server:update-scoped-settings",
    tag: WS_METHODS.serverUpdateScopedSettings,
    scheduler: configScheduler,
    concurrency: configConcurrency,
    execute: Effect.fnUntraced(function* (input) {
      const { sparseSettings } = yield* configSubscription;
      return yield* requestGuarded(
        WS_METHODS.serverUpdateScopedSettings,
        sparseSettings === true
          ? {
              ...input,
              sparseResult: true,
              settingsDefaultsDigest:
                input.settingsDefaultsDigest ?? SERVER_SETTINGS_DEFAULTS_DIGEST,
            }
          : input,
      );
    }),
  });

  // Read when an item's view opens: the live list holds only the newest runs of every subject.
  const workflowRunsAbout = createEnvironmentRpcQueryAtomFamily(runtime, {
    label: "environment-data:server:workflows:about",
    tag: WS_METHODS.workflowsAbout,
  });
  // Runs are keyed by the item, not a project, so any machine's automations may have touched it.
  const workflowRunsAboutEverywhere = Atom.family(
    ({
      environmentIds,
      input,
    }: {
      readonly environmentIds: ReadonlyArray<EnvironmentId>;
      readonly input: WorkflowRunsAboutInput;
    }) =>
      Atom.make((get): ReadonlyArray<WorkflowRunAboutRow> =>
        environmentIds.flatMap((environmentId) => {
          const about = AsyncResult.getOrElse(
            get(workflowRunsAbout({ environmentId, input })),
            () => null,
          );
          if (about === null) return [];
          return allWorkflowRunNodes(groupWorkflowRuns([], about.runs, about.questions)).map(
            (node) => ({ environmentId, node }),
          );
        }),
      ).pipe(Atom.withLabel("environment-data:server:workflows:about-everywhere")),
  );

  return {
    configValueAtom,
    skillMentionsAtom,
    runStorageCleanup: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:run-storage-cleanup",
      tag: WS_METHODS.serverRunStorageCleanup,
      concurrency: { mode: "singleFlight", key: ({ environmentId }) => environmentId },
    }),
    prepareTriage: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:prepare-triage",
      tag: WS_METHODS.serverPrepareTriage,
      concurrency: { mode: "singleFlight", key: ({ environmentId }) => environmentId },
    }),
    databaseStorage,
    databaseCompactionRecommendations,
    reclaimDatabaseSpace: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:reclaim-database-space",
      tag: WS_METHODS.serverReclaimDatabaseSpace,
      concurrency: { mode: "singleFlight", key: ({ environmentId }) => environmentId },
    }),
    storageCleanupReport: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:server:storage-cleanup-report",
      tag: WS_METHODS.serverGetStorageCleanupReport,
      idleTtlMs: 0,
    }),
    settingsValueAtom,
    hiddenThreadTagsAtom,
    threadGroupsEnabledAtom,
    usageModelFilterAtom,
    providersValueAtom,
    /** A thread's MCP servers and skills; `enabled` reads its overrides as of the last fetch. */
    toolsList: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:tools-list",
      tag: WS_METHODS.toolsList,
      refreshTrigger: ({ environmentId }) => toolsListInputs(environmentId),
    }),
    /** The environment's MCP servers, or a project's own, as the Labs gateway sees them. */
    mcpGatewayServers: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:mcp-gateway-servers",
      tag: WS_METHODS.mcpGatewayServers,
      refreshTrigger: ({ environmentId, input }) =>
        input.projectId === undefined
          ? mcpGatewayInputs(environmentId)
          : projectMcpGatewayInputs(JSON.stringify([environmentId, input.projectId])),
    }),
    /**
     * Each server's icon by name, fetched once per environment and shared by every transcript row
     * that names the server, so no tool row carries one.
     */
    mcpServerIcons: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:mcp-server-icons",
      tag: WS_METHODS.mcpServerIcons,
      refreshTrigger: ({ environmentId }) => mcpServerIconInputs(environmentId),
    }),
    mcpGatewaySignInStart: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:mcp-gateway-sign-in-start",
      tag: WS_METHODS.mcpGatewaySignInStart,
    }),
    mcpGatewaySignInComplete: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:mcp-gateway-sign-in-complete",
      tag: WS_METHODS.mcpGatewaySignInComplete,
      onSuccess: ({ environmentId }, registry) => bumpMcpGateway(registry, environmentId),
    }),
    mcpGatewaySignOut: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:mcp-gateway-sign-out",
      tag: WS_METHODS.mcpGatewaySignOut,
      onSuccess: ({ environmentId }, registry) => bumpMcpGateway(registry, environmentId),
    }),
    providerAuthState: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:provider:auth-state",
      tag: WS_METHODS.providerAuthSubscribe,
      idleTtlMs: 0,
    }),
    startProviderAuth: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:provider:auth-start",
      tag: WS_METHODS.providerAuthStart,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) => JSON.stringify([environmentId, input]),
      },
    }),
    respondProviderAuth: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:provider:auth-respond",
      tag: WS_METHODS.providerAuthRespond,
    }),
    completeProviderAuth: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:provider:auth-complete",
      tag: WS_METHODS.providerAuthComplete,
    }),
    cancelProviderAuth: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:provider:auth-cancel",
      tag: WS_METHODS.providerAuthCancel,
    }),
    removeProviderAuthMethod: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:provider:auth-remove-method",
      tag: WS_METHODS.providerAuthRemoveMethod,
    }),
    logoutProviderAuth: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:provider:auth-logout",
      tag: WS_METHODS.providerAuthLogout,
    }),
    managedToolsState: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:managed-tools:state",
      tag: WS_METHODS.managedToolsState,
      idleTtlMs: 0,
    }),
    checkManagedTools: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:managed-tools:check",
      tag: WS_METHODS.managedToolsCheck,
    }),
    installManagedTool: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:managed-tools:install",
      tag: WS_METHODS.managedToolsInstall,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) => JSON.stringify([environmentId, input.tool]),
      },
    }),
    rollbackManagedTool: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:managed-tools:rollback",
      tag: WS_METHODS.managedToolsRollback,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) => JSON.stringify([environmentId, input.tool]),
      },
    }),
    cancelManagedTool: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:managed-tools:cancel",
      tag: WS_METHODS.managedToolsCancel,
    }),
    // Short-lived so opening a mode picker shows a setting changed a moment ago.
    providerRuntimeModeLimits: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:provider-runtime-mode-limits",
      tag: WS_METHODS.serverGetProviderRuntimeModeLimits,
      staleTimeMs: 5_000,
    }),
    traceDiagnostics: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:trace-diagnostics",
      tag: WS_METHODS.serverGetTraceDiagnostics,
    }),
    processDiagnostics: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:process-diagnostics",
      tag: WS_METHODS.serverGetProcessDiagnostics,
    }),
    hostResources: createEnvironmentQueryAtomFamily(runtime, {
      label: "environment-data:server:host-resources",
      idleTtlMs: 0,
      staleTimeMs: 5_000,
      execute: (input: EnvironmentRpcInput<typeof WS_METHODS.serverGetHostResources>) =>
        request(WS_METHODS.serverGetHostResources, input).pipe(Effect.timeout("5 seconds")),
    }),
    /** The same snapshot, refreshed while a thread's details card shows machine load. */
    liveHostResources: createEnvironmentQueryAtomFamily(runtime, {
      label: "environment-data:server:live-host-resources",
      idleTtlMs: 0,
      staleTimeMs: 15_000,
      refreshIntervalMs: 15_000,
      execute: (input: EnvironmentRpcInput<typeof WS_METHODS.serverGetHostResources>) =>
        request(WS_METHODS.serverGetHostResources, input).pipe(Effect.timeout("5 seconds")),
    }),
    processResourceHistory: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:process-resource-history",
      tag: WS_METHODS.serverGetProcessResourceHistory,
      staleTimeMs: 5_000,
      refreshIntervalMs: 5_000,
      idleTtlMs: 0,
      execute: (input, _emit, previous) => {
        const sinceTimestamp = diagnosticsHistorySinceTimestamp(previous, input);
        return request(
          WS_METHODS.serverGetProcessResourceHistory,
          sinceTimestamp === undefined ? input : { ...input, sinceTimestamp },
        ).pipe(
          Effect.flatMap((incoming) => {
            if (incoming.incremental !== true) {
              return Effect.succeed(incoming);
            }
            const merged = mergeIncrementalDiagnosticsBuckets(previous, incoming);
            return merged !== null
              ? Effect.succeed({ ...incoming, buckets: merged, incremental: false })
              : request(WS_METHODS.serverGetProcessResourceHistory, input);
          }),
        );
      },
    }),
    scheduledTaskWebhookDeliveries: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:scheduled-task:webhook-deliveries",
      tag: WS_METHODS.scheduledTasksListWebhookDeliveries,
    }),
    scheduledTaskWebhookDelivery: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:scheduled-task:webhook-delivery",
      tag: WS_METHODS.scheduledTasksGetWebhookDelivery,
    }),
    workflowsLive,
    workflowsLiveAcross,
    workflowRun: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:workflows:run",
      tag: WS_METHODS.workflowsGet,
      refreshTrigger: ({ environmentId, input }) => {
        const snapshot = liveWorkflowSnapshot(environmentId);
        return Atom.make((get) => workflowRunRefreshKey(snapshot(get), input.runId));
      },
      isFinal: (detail) => detail.run.endedAt !== null,
    }),
    workflowRunsAbout,
    workflowRunsAboutEverywhere,
    // Read again whenever the server loads the files or finds them wrong, which `revision` says.
    workflowDefinition: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:workflows:definition",
      tag: WS_METHODS.workflowsGetDefinition,
      refreshTrigger: ({ environmentId }) => {
        const snapshot = liveWorkflowSnapshot(environmentId);
        return Atom.make((get) => snapshot(get)?.definition?.revision);
      },
    }),
    scheduledTasksLive: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:server:scheduled-tasks:live",
      tag: WS_METHODS.scheduledTasksSubscribe,
    }),
    // A cold transcript scan is measured in seconds, so persist settled daily summaries
    // locally and keep results warm across window switches and revisits. Automatic reads
    // allow the server to reuse a recent superset scan; explicit Refresh forces a fresh scan.
    usageSummary: createEnvironmentQueryAtomFamily(runtime, {
      label: "environment-data:server:usage-summary",
      persistence: usageSummaryPersistence,
      staleTimeMs: USAGE_STALE_TIME_MS,
      idleTtlMs: USAGE_IDLE_TTL_MS,
      refreshTrigger: ({ environmentId }: { readonly environmentId: EnvironmentId }) =>
        usageScanSettingsAtom(environmentId),
      execute: Effect.fn("serverEnvironment.usageSummary")(function* (
        input: UsageSummaryInput,
        emit: (value: UsageSummary) => Effect.Effect<void>,
        previous: Option.Option<UsageSummary>,
      ) {
        const { maxStaleMs: requestedMaxStaleMs, ...baseInput } = input;
        const readBaseInput = {
          ...baseInput,
          maxStaleMs: requestedMaxStaleMs ?? USAGE_MAX_STALE_MS,
        };
        const followUpBaseInput = { ...readBaseInput, awaitRefresh: true };
        const settled = (summary: UsageSummary) =>
          !summary.sources.some((source) => source.refreshing === true);
        let base: UsageSummary | null = Option.getOrNull(previous);
        if (base === null) {
          const provisional = yield* request(WS_METHODS.serverGetUsageSummary, {
            ...input,
            provisional: true,
          }).pipe(Effect.option);
          if (Option.isSome(provisional)) {
            if (settled(provisional.value)) return provisional.value;
            yield* emit(provisional.value);
            base = provisional.value;
          }
        }
        const readInput: UsageSummaryInput =
          readBaseInput.ifRevision !== undefined || base?.revision === undefined
            ? readBaseInput
            : { ...readBaseInput, ifRevision: base.revision };
        const summary = hydrateUsageSummary(
          yield* request(WS_METHODS.serverGetUsageSummary, readInput),
          base,
        );
        if (settled(summary)) return summary;
        yield* emit(summary);
        const refreshInput: UsageSummaryInput =
          followUpBaseInput.ifRevision !== undefined || summary.revision === undefined
            ? followUpBaseInput
            : { ...followUpBaseInput, ifRevision: summary.revision };
        return yield* request(WS_METHODS.serverGetUsageSummary, refreshInput).pipe(
          Effect.map((reply) => hydrateUsageSummary(reply, summary)),
          Effect.catch((error) =>
            Effect.logWarning("Could not refresh slow usage sources.").pipe(
              Effect.annotateLogs({ ...safeErrorLogAttributes(error) }),
              Effect.as(summary),
            ),
          ),
        );
      }),
    }),
    resourceTelemetry: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:server:resource-telemetry",
      tag: WS_METHODS.subscribeResourceTelemetry,
      idleTtlMs: 0,
    }),
    resourceTelemetryHistory: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:resource-telemetry-history",
      tag: WS_METHODS.serverGetResourceTelemetryHistory,
      staleTimeMs: 5_000,
      refreshIntervalMs: 5_000,
      idleTtlMs: 0,
      execute: (input, _emit, previous) => {
        const sinceTimestamp = diagnosticsHistorySinceTimestamp(previous, input);
        return request(
          WS_METHODS.serverGetResourceTelemetryHistory,
          sinceTimestamp === undefined ? input : { ...input, sinceTimestamp },
        ).pipe(
          Effect.flatMap((incoming) => {
            if (incoming.incremental !== true) {
              return Effect.succeed(incoming);
            }
            const merged = mergeIncrementalDiagnosticsBuckets(previous, incoming);
            return merged !== null
              ? Effect.succeed({ ...incoming, buckets: merged, incremental: false })
              : request(WS_METHODS.serverGetResourceTelemetryHistory, input);
          }),
        );
      },
    }),
    searchAcpRegistry: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:server:acp-registry:search",
      tag: WS_METHODS.serverSearchAcpRegistry,
      // Reopening Add provider reuses recent results. Submitting the same search asks the
      // server again, which reuses a Registry index fetched in the last five minutes.
      staleTimeMs: 5 * 60_000,
    }),
    configProjection,
    welcome,
    legacyThreadMigration,
    consumeResetCredit: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:consume-reset-credit",
      tag: WS_METHODS.providerConsumeResetCredit,
      concurrency: {
        mode: "singleFlight",
        // Both ids are free-form strings; a delimiter could collide.
        key: ({ environmentId, input }) => JSON.stringify([environmentId, input]),
      },
    }),
    refreshProviders: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:refresh-providers",
      tag: WS_METHODS.serverRefreshProviders,
      // Untraced: the RPC command wrapper and `EnvironmentServers.recordProviderRefresh` own the spans.
      execute: Effect.fnUntraced(function* (input, registry, environmentId) {
        const { instanceId, cwd } = input;
        const currentConfig: ServerConfig | null = registry.get(configValueAtom(environmentId));
        const provider =
          instanceId === undefined || cwd === undefined
            ? undefined
            : currentConfig?.providers.find((candidate) => candidate.instanceId === instanceId);
        // The runtime provides the service; the command's execute cannot require it.
        const servers = yield* Effect.serviceOption(EnvironmentServers.EnvironmentServers);
        const subscription: EnvironmentServers.ServerConfigSubscriptionOptions = Option.match(
          servers,
          {
            onNone: () => ({}),
            onSome: (service) => service.subscription,
          },
        );
        const startedToken = Option.isSome(servers)
          ? yield* servers.value.registrationToken(environmentId)
          : undefined;
        const result = yield* requestGuarded(WS_METHODS.serverRefreshProviders, {
          ...input,
          workspaceSnapshotsOnDemand: true,
          ...(subscription.usageLimitsCommand === true ? { usageLimitsCommand: true } : {}),
          ...(subscription.providerCatalogsOnDemand === true
            ? { providerCatalogsOnDemand: true }
            : {}),
          ...(options.omitRefreshedProviders === true ? { omitProviders: true } : {}),
          // The held lists are stale or missing, so the cwd snapshot brings the current ones.
          ...(provider?.catalogDigest !== undefined &&
          provider.loadedCatalogDigest !== provider.catalogDigest
            ? { machineCatalog: true }
            : {}),
        });
        if (instanceId !== undefined && cwd !== undefined && Option.isSome(servers)) {
          yield* servers.value.recordProviderRefresh(environmentId, {
            instanceId,
            cwd,
            fresh: input.fresh === true,
            providers: result.providers,
            startedProvider: provider,
            ...(startedToken === undefined ? {} : { registrationToken: startedToken }),
          });
        }
        return result;
      }),
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          JSON.stringify([
            environmentId,
            input.instanceId ?? null,
            input.cwd ?? null,
            input.fresh ?? false,
            input.refreshModels ?? false,
            input.limitsOnly ?? false,
          ]),
      },
    }),
    upsertKeybinding: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:upsert-keybinding",
      tag: WS_METHODS.serverUpsertKeybinding,
      scheduler: configScheduler,
      concurrency: configConcurrency,
      execute: Effect.fnUntraced(function* (input) {
        const requestOverridesOnly =
          input.overridesOnly ?? ((yield* requestsKeybindingsOverridesOnly) ? true : undefined);
        return yield* requestGuarded(
          WS_METHODS.serverUpsertKeybinding,
          requestOverridesOnly === true
            ? {
                ...input,
                overridesOnly: true,
                keybindingsDefaultsDigest:
                  input.keybindingsDefaultsDigest ?? KEYBINDINGS_DEFAULTS_DIGEST,
              }
            : input,
        ).pipe(
          Effect.map((result) =>
            result.overridesOnly === true
              ? {
                  keybindings: mergeWithDefaultKeybindings(result.keybindings),
                  issues: result.issues,
                }
              : result,
          ),
        );
      }),
    }),
    removeKeybinding: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:remove-keybinding",
      tag: WS_METHODS.serverRemoveKeybinding,
      scheduler: configScheduler,
      concurrency: configConcurrency,
      execute: Effect.fnUntraced(function* (input) {
        const requestOverridesOnly =
          input.overridesOnly ?? ((yield* requestsKeybindingsOverridesOnly) ? true : undefined);
        return yield* requestGuarded(
          WS_METHODS.serverRemoveKeybinding,
          requestOverridesOnly === true
            ? {
                ...input,
                overridesOnly: true,
                keybindingsDefaultsDigest:
                  input.keybindingsDefaultsDigest ?? KEYBINDINGS_DEFAULTS_DIGEST,
              }
            : input,
        ).pipe(
          Effect.map((result) =>
            result.overridesOnly === true
              ? {
                  keybindings: mergeWithDefaultKeybindings(result.keybindings),
                  issues: result.issues,
                }
              : result,
          ),
        );
      }),
    }),
    updateSettings,
    updateScopedSettings,
    mutateProviderInstance: updateSettings,
    prepareAcpRegistryAgent: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp-registry:prepare",
      tag: WS_METHODS.serverPrepareAcpRegistryAgent,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) => `${environmentId}:${input.agentId}`,
      },
    }),
    uninstallAcpRegistryManagedBinary: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp-registry:uninstall-managed-binary",
      tag: WS_METHODS.serverUninstallAcpRegistryManagedBinary,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) => `${environmentId}:${input.agentId}`,
      },
    }),
    acceptAcpRegistryUrlAuth: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp-registry:accept-url-auth",
      tag: WS_METHODS.serverAcceptAcpRegistryUrlAuth,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.elicitationId}`,
      },
    }),
    listAcpRegistrySessions: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp-registry:list-sessions",
      tag: WS_METHODS.serverListAcpRegistrySessions,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}:${input.cursor ?? "first"}`,
      },
    }),
    importAcpRegistrySession: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp-registry:import-session",
      tag: WS_METHODS.serverImportAcpRegistrySession,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}:${input.sessionId}`,
      },
    }),
    deleteAcpRegistrySession: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp-registry:delete-session",
      tag: WS_METHODS.serverDeleteAcpRegistrySession,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}:${input.sessionId}`,
      },
    }),
    listAcpRegistryProviders: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp-registry:list-providers",
      tag: WS_METHODS.serverListAcpRegistryProviders,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}`,
      },
    }),
    setAcpRegistryProvider: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp-registry:set-provider",
      tag: WS_METHODS.serverSetAcpRegistryProvider,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}:${input.providerId}`,
      },
    }),
    disableAcpRegistryProvider: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp-registry:disable-provider",
      tag: WS_METHODS.serverDisableAcpRegistryProvider,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}:${input.providerId}`,
      },
    }),
    logoutAcpRegistry: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp-registry:logout",
      tag: WS_METHODS.serverLogoutAcpRegistry,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) => `${environmentId}:${input.instanceId}`,
      },
    }),
    listAcpSessions: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp:list-sessions",
      tag: WS_METHODS.serverListAcpSessions,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}:${input.cursor ?? "first"}`,
      },
    }),
    importAcpSession: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp:import-session",
      tag: WS_METHODS.serverImportAcpSession,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}:${input.sessionId}`,
      },
    }),
    deleteAcpSession: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp:delete-session",
      tag: WS_METHODS.serverDeleteAcpSession,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}:${input.sessionId}`,
      },
    }),
    listAcpProviders: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp:list-providers",
      tag: WS_METHODS.serverListAcpProviders,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}`,
      },
    }),
    setAcpProvider: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp:set-provider",
      tag: WS_METHODS.serverSetAcpProvider,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}:${input.providerId}`,
      },
    }),
    disableAcpProvider: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp:disable-provider",
      tag: WS_METHODS.serverDisableAcpProvider,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          `${environmentId}:${input.instanceId}:${input.projectId}:${input.providerId}`,
      },
    }),
    logoutAcp: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:acp:logout",
      tag: WS_METHODS.serverLogoutAcp,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) => `${environmentId}:${input.instanceId}`,
      },
    }),
    signalProcess: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:signal-process",
      tag: WS_METHODS.serverSignalProcess,
    }),
    upsertScheduledTask: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:scheduled-task:upsert",
      tag: WS_METHODS.scheduledTasksUpsert,
      scheduler: configScheduler,
      concurrency: configConcurrency,
    }),
    setScheduledTaskEnabled: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:scheduled-task:set-enabled",
      tag: WS_METHODS.scheduledTasksSetEnabled,
      scheduler: configScheduler,
      concurrency: configConcurrency,
    }),
    deleteScheduledTask: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:scheduled-task:delete",
      tag: WS_METHODS.scheduledTasksDelete,
      scheduler: configScheduler,
      concurrency: configConcurrency,
    }),
    // Deliberately not on the config lane: run-now blocks until the run is
    // dispatched, and a slow run must not stall settings/keybinding/provider
    // mutations (or other scheduled-task edits) queued behind it.
    runScheduledTaskNow: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:scheduled-task:run-now",
      tag: WS_METHODS.scheduledTasksRunNow,
    }),
    rotateScheduledTaskWebhookToken: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:scheduled-task:rotate-webhook-token",
      tag: WS_METHODS.scheduledTasksRotateWebhookToken,
      scheduler: configScheduler,
      concurrency: configConcurrency,
    }),
    answerWorkflowQuestion: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:workflows:answer",
      tag: WS_METHODS.workflowsAnswer,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) => JSON.stringify([environmentId, input.runId, input.name]),
      },
    }),
    resumeWorkflowRun: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:workflows:resume",
      tag: WS_METHODS.workflowsResume,
      concurrency: workflowRunConcurrency,
    }),
    cancelWorkflowRun: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:workflows:cancel",
      tag: WS_METHODS.workflowsCancel,
      concurrency: workflowRunConcurrency,
    }),
    // Saves and deletes of one file go one after another: each carries its own text.
    saveWorkflowDefinition: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:workflows:save-definition",
      tag: WS_METHODS.workflowsSaveDefinition,
      scheduler: workflowDefinitionScheduler,
      concurrency: workflowDefinitionConcurrency,
    }),
    deleteWorkflowDefinition: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:workflows:delete-definition",
      tag: WS_METHODS.workflowsDeleteDefinition,
      scheduler: workflowDefinitionScheduler,
      concurrency: workflowDefinitionConcurrency,
    }),
    // Off the config lane: answering a card must not queue behind settings
    // edits. One answer per card at a time.
    answerSecretRequest: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:secrets:answer-request",
      tag: WS_METHODS.secretsAnswerRequest,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) =>
          JSON.stringify([environmentId, input.threadId, input.turnItemId]),
      },
    }),
    storePastedSecret: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:secrets:store-pasted",
      tag: WS_METHODS.secretsStorePasted,
    }),
    checkOtlpEndpoint: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:check-otlp-endpoint",
      tag: WS_METHODS.serverCheckOtlpEndpoint,
    }),
    checkSecretSource: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:check-secret-source",
      tag: WS_METHODS.serverCheckSecretSource,
    }),
    listTextGeneratorModels: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:list-text-generator-models",
      tag: WS_METHODS.serverListTextGeneratorModels,
    }),
    retryResourceTelemetry: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:server:retry-resource-telemetry",
      tag: WS_METHODS.serverRetryResourceTelemetry,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId }) => environmentId,
      },
    }),
  };
}
