/**
 * The managed OpenCode 2 driver: one `opencode serve` per custom endpoint account, run from the
 * managed binary in its own home, with the account's endpoint as its only provider. Upstream's
 * 1.x path, external servers and npm, curl and mise updates are not reachable from here.
 */
import { accountIdOfInstance, ProviderDriverKind } from "@noli/contracts";
import { ProviderDriverError } from "@noli/provider-core/server/errors";
import type * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import type * as McpProviderSessions from "@noli/provider-core/server/McpProviderSessions";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import {
  defaultProviderContinuationIdentity,
  type ProviderDriver,
  type ProviderInstance,
} from "@noli/provider-core/server/driver";
import { withInstanceIdentity } from "@noli/provider-core/server/instanceIdentity";
import { makeManagedServerProvider } from "@noli/provider-core/server/managedProvider";
import { makeManualOnlyProviderMaintenanceCapabilities } from "@noli/provider-core/server/maintenanceResolver";
import {
  providerProbeEnvironment,
  resolveProviderProbeTimeoutMs,
} from "@noli/provider-core/server/snapshotProbe";
import {
  haveProviderSnapshotSettingsChanged,
  makeProviderSnapshotSettingsSource,
  type ProviderSnapshotSettings,
} from "@noli/provider-core/server/snapshotSettings";
import {
  loadOpenCode2Catalog,
  loadOpenCode2DirectoryCatalog,
} from "@noli/provider-opencode/server/openCode2Catalog";
import * as OpenCodeRuntime from "@noli/provider-opencode/server/OpenCodeRuntime";
import * as OpenCodeServerOwner from "@noli/provider-opencode/server/OpenCodeServerOwner";
import {
  checkOpenCodeProviderStatus,
  followOpenCode2Scans,
  loadOpenCode2Workspace,
  makeOpenCode2CatalogWatch,
  makeOpenCode2ModelLoader,
  makePendingOpenCodeProvider,
  openCode2CommandsToServerProviderSlashCommands,
  openCode2SkillsToServerProviderSkills,
  withOpenCode2Catalog,
} from "@noli/provider-opencode/server/status";
import type { OpenCodeUsageReaderEnv } from "@noli/provider-opencode/server/usage";
import * as OpenCode2Adapter from "@noli/provider-opencode/server/v2/adapter";
import * as OpenCode2Client from "@noli/provider-opencode/server/v2/OpenCode2Client";
import * as OpenCode2Server from "@noli/provider-opencode/server/v2/OpenCode2Server";
import * as OpenCode2TextGeneration from "@noli/provider-opencode/server/v2/textGeneration";
import {
  makeOpenCodeRuntimeProbe,
  probeOpenCodeBinary,
} from "@noli/provider-opencode/server/versionProbe";
import type { OpenCodeSettings } from "@noli/provider-opencode/settings";
import * as HostProcess from "@noli/shared/HostProcess";
import type * as Cause from "effect/Cause";
import type * as Digest from "effect/crypto/Digest";
import type * as SecureRandom from "effect/crypto/SecureRandom";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as HttpClient from "effect/http/HttpClient";

import * as ServerConfig from "../../config.ts";
import {
  currentExecutablePath,
  type ManagedToolNotInstalledError,
  ManagedToolsStateRef,
  notInstalledMessage,
  resolveManagedExecutable,
} from "../../managedTools/managedExecutable.ts";
import * as ManagedToolStore from "../../managedTools/ManagedToolStore.ts";
import { readAccountApiKey } from "../accountApiKey.ts";
import { opencodeManagedHome } from "../managedHomes.ts";
import { renderOpenCodeInstanceSkills } from "../../skills/SkillRender.ts";
import { OPENCODE_API_KEY_NAMESPACE } from "../ProviderCredentialStore.ts";
import { openCodeLaunchEnvironment, withEndpointFailures } from "./OpenCodeLaunch.ts";
import { OpenCodeManagedSettings } from "./OpenCodeSettings.ts";
import { managedOpenCodeUsageReader } from "./opencodeUsage.ts";

const decodeOpenCodeSettings = Schema.decodeSync(OpenCodeManagedSettings);

const DRIVER_KIND = ProviderDriverKind.make("opencode");

// The status check asks for upstream's 1.x server owner; a 1.x binary fails the probe first.
const noLegacyServer = OpenCodeServerOwner.OpenCodeServerOwner.of({
  withServer: Effect.fn("OpenCodeDriver.legacyServer")(function* () {
    return yield* Effect.die(new Error("OpenCode 1.x never starts a server here."));
  }),
  closeIdle: Effect.void,
  isRunning: Effect.succeed(false),
});

export type OpenCodeDriverEnv =
  | Digest.Digest
  | FileSystem.FileSystem
  | HttpClient.HttpClient
  | IdAllocator.IdAllocatorV2
  | ManagedToolStore.ManagedToolStore
  | ManagedToolsStateRef
  | McpProviderSessions.McpProviderSessions
  | OpenCodeRuntime.OpenCodeRuntime
  | Path.Path
  | ProviderHost.ProviderHost
  | SecureRandom.SecureRandom
  | ServerConfig.ServerConfig;

export const OpenCodeDriver: ProviderDriver<
  OpenCodeManagedSettings,
  OpenCodeDriverEnv,
  OpenCodeUsageReaderEnv
> = {
  driverKind: DRIVER_KIND,
  metadata: {
    displayName: "OpenCode",
    supportsMultipleInstances: true,
    hasDefaultInstance: false,
  },
  configSchema: OpenCodeManagedSettings,
  defaultConfig: (): OpenCodeManagedSettings => decodeOpenCodeSettings({}),
  usage: managedOpenCodeUsageReader,
  create: Effect.fn("OpenCodeDriver.create")(function* ({
    instanceId,
    displayName,
    accentColor,
    enabled,
    config,
  }) {
    const fileSystem = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const httpClient = yield* HttpClient.HttpClient;
    const openCodeRuntime = yield* OpenCodeRuntime.OpenCodeRuntime;
    const store = yield* ManagedToolStore.ManagedToolStore;
    const stateRef = yield* ManagedToolsStateRef;
    const host = yield* ProviderHost.ProviderHost;
    const { stateDir } = yield* ServerConfig.ServerConfig;
    const driverError = (detail: string, cause?: unknown) =>
      new ProviderDriverError({
        driver: DRIVER_KIND,
        instanceId,
        detail,
        ...(cause === undefined ? {} : { cause }),
      });

    const accountId = accountIdOfInstance(instanceId);
    const endpoint = config.endpoint;
    if (accountId === undefined || endpoint === undefined) {
      return yield* driverError("OpenCode runs only for a custom endpoint account.");
    }
    const apiKey = yield* readAccountApiKey(OPENCODE_API_KEY_NAMESPACE, instanceId).pipe(
      Effect.mapError((cause) => driverError("Could not read this account's endpoint key.", cause)),
    );
    const home = opencodeManagedHome(path, stateDir, instanceId);
    const processEnv = openCodeLaunchEnvironment({
      accountId,
      label: displayName ?? endpoint.baseUrl,
      endpoint,
      home,
      environment: yield* HostProcess.Environment,
      apiKey,
    });
    if (processEnv === undefined) {
      return yield* driverError("The endpoint listed no models. Refresh its models in Settings.");
    }
    yield* Effect.forEach(Object.values(home), (directory) =>
      fileSystem.makeDirectory(directory, { recursive: true }),
    ).pipe(Effect.mapError((cause) => driverError("Could not create OpenCode's home.", cause)));
    yield* renderOpenCodeInstanceSkills(home.config).pipe(
      Effect.mapError((cause) => driverError("Could not write OpenCode's skills.", cause)),
    );

    const binaryPath = currentExecutablePath(store, "opencode", yield* HostProcess.Platform);
    // Upstream's status helpers read its settings shape; Noli always runs its own server.
    const effectiveConfig: OpenCodeSettings = {
      enabled,
      binaryPath,
      serverUrl: "",
      serverPassword: "",
      customModels: config.customModels,
    };
    const continuationIdentity = defaultProviderContinuationIdentity({
      driverKind: DRIVER_KIND,
      instanceId,
    });
    const stampInstanceIdentity = withInstanceIdentity({
      instanceId,
      driverKind: DRIVER_KIND,
      displayName,
      accentColor,
      continuationGroupKey: continuationIdentity.continuationKey,
    });
    // Settings → About → Tools installs OpenCode, and an endpoint key needs no sign-in.
    const stampIdentity = (provider: Parameters<typeof stampInstanceIdentity>[0]) => ({
      ...stampInstanceIdentity(provider),
      setup: { canAuthenticate: false, canInstall: true },
    });

    const runtimeProbe = yield* makeOpenCodeRuntimeProbe(
      probeOpenCodeBinary(binaryPath, providerProbeEnvironment(processEnv)).pipe(
        Effect.filterOrFail(
          (probed) => probed.generation === "v2",
          (probed) =>
            new OpenCodeRuntime.OpenCodeRuntimeError({
              operation: "probeOpenCodeBinary",
              detail: `OpenCode ${probed.version} is not supported. Noli runs OpenCode 2.`,
            }),
        ),
        Effect.provideService(OpenCodeRuntime.OpenCodeRuntime, openCodeRuntime),
      ),
    );
    const openCode2Server = yield* OpenCode2Server.make({
      binaryPath,
      serverUrl: "",
      serverPassword: "",
      directory: host.paths.cwd,
      environment: processEnv,
    }).pipe(
      Effect.provideService(OpenCodeRuntime.OpenCodeRuntime, openCodeRuntime),
      Effect.provideService(
        OpenCode2Client.OpenCode2Client,
        yield* OpenCode2Client.make.pipe(Effect.provideService(HttpClient.HttpClient, httpClient)),
      ),
    );
    const orchestrationAdapter = withEndpointFailures(
      yield* OpenCode2Adapter.make(instanceId).pipe(
        Effect.provideService(OpenCode2Server.OpenCode2Server, openCode2Server),
      ),
    );

    const catalogWatch = yield* makeOpenCode2CatalogWatch(processEnv);
    const followMachineCatalog = (connection: OpenCode2Server.OpenCode2Connection) =>
      catalogWatch.follow(
        connection.url,
        connection.events,
        loadOpenCode2DirectoryCatalog(connection.client, host.paths.cwd),
      );
    // Locations whose scan Noli saw end on the current server; a scan is announced only once.
    let scans = { url: "", scanned: new Set<string>() };
    // Skills that appear after a location's scan, such as a new SKILL.md, are announced by
    // another skill.updated.
    const skillRescans = yield* Queue.unbounded<string, Cause.Done>();
    yield* Effect.addFinalizer(() => Queue.end(skillRescans));
    const skillUpdates = new Map<string, number>();
    // Locations Noli has listed, by the cwd the registry asked for.
    const listed = new Map<string, string>();
    const driverScope = yield* Effect.scope;
    let following:
      | { readonly url: string; readonly subscribed: Deferred.Deferred<void> }
      | undefined;
    const followScans = Effect.fn("OpenCodeDriver.followScans")(function* (
      connection: OpenCode2Server.OpenCode2Connection,
    ) {
      if (following?.url === connection.url) return yield* Deferred.await(following.subscribed);
      const current = { url: connection.url, subscribed: yield* Deferred.make<void>() };
      following = current;
      const stopFollowing = Effect.sync(() => {
        if (following === current) following = undefined;
      }).pipe(Effect.andThen(Deferred.succeed(current.subscribed, undefined)));
      if (scans.url !== connection.url) scans = { url: connection.url, scanned: new Set() };
      const { scanned } = scans;
      const noteSkillUpdate = (event: {
        readonly type: string;
        readonly location?: { readonly directory?: string } | undefined;
      }) => {
        const directory = event.location?.directory;
        // The skill.updated that ends a scan is covered by the read that waits for that scan.
        if (
          event.type !== "skill.updated" ||
          directory === undefined ||
          !(scanned.has(directory) || listed.has(directory))
        ) {
          return Effect.void;
        }
        skillUpdates.set(directory, (skillUpdates.get(directory) ?? 0) + 1);
        const cwd = listed.get(directory);
        return cwd === undefined ? Effect.void : Queue.offer(skillRescans, cwd);
      };
      // Subscribe before the caller reads: OpenCode sends no events from before a subscription.
      const scope = yield* Scope.fork(driverScope);
      const release = stopFollowing.pipe(Effect.andThen(Scope.close(scope, Exit.void)));
      const events = yield* connection.events.pipe(
        Effect.provideService(Scope.Scope, scope),
        Effect.option,
        Effect.onInterrupt(() => release),
      );
      if (events._tag === "None") return yield* release;
      yield* Deferred.succeed(current.subscribed, undefined);
      yield* Effect.forkIn(
        followOpenCode2Scans(events.value.pipe(Stream.tap(noteSkillUpdate)), (directory) =>
          Effect.sync(() => scanned.add(directory)),
        ).pipe(Effect.ensuring(release)),
        driverScope,
      );
    });
    // A session or text generation can start the server too, and reads no catalog when it does.
    yield* Stream.runForEach(openCode2Server.connections, (connection) =>
      followScans(connection).pipe(Effect.andThen(followMachineCatalog(connection))),
    ).pipe(Effect.forkScoped);
    const loadOpenCode2Models = yield* makeOpenCode2ModelLoader(
      openCode2Server.withConnection((connection) =>
        followMachineCatalog(connection).pipe(
          Effect.andThen(loadOpenCode2Catalog(connection.client, host.paths.cwd)),
        ),
      ),
      processEnv,
    );
    const listOpenCode2Workspace = (cwd: string) =>
      openCode2Server.withConnection((connection) =>
        Effect.gen(function* () {
          const { client, events, url } = connection;
          const [, stream] = yield* Effect.all(
            [followScans(connection), events.pipe(Effect.option)],
            { concurrency: "unbounded" },
          );
          // OpenCode names a location by its resolved path (no trailing slash or `..`).
          const directory = path.resolve(cwd);
          const location = { directory };
          if (scans.url !== url) scans = { url, scanned: new Set() };
          const { scanned: seen } = scans;
          const scanned = yield* Deferred.make<void>();
          if (stream._tag === "Some") {
            yield* followOpenCode2Scans(stream.value, (scannedDirectory) =>
              scannedDirectory === directory
                ? Deferred.succeed(scanned, undefined).pipe(Effect.asVoid)
                : Effect.void,
            ).pipe(Effect.forkScoped);
          }
          const wasListed = listed.has(directory);
          let skillUpdatesBeforeRead = 0;
          const workspace = yield* loadOpenCode2Workspace(
            Effect.sync(() => {
              skillUpdatesBeforeRead = skillUpdates.get(directory) ?? 0;
            }).pipe(
              Effect.andThen(
                Effect.all(
                  {
                    skills: client.skill.list({ location }).pipe(Effect.map((list) => list.data)),
                    commands: client.command
                      .list({ location })
                      .pipe(Effect.map((list) => list.data)),
                  },
                  { concurrency: "unbounded" },
                ),
              ),
            ),
            Deferred.await(scanned),
            // Without events no scan can be awaited, so trust the first read.
            stream._tag === "None" || seen.has(directory),
            processEnv,
          );
          // A location loaded before Noli watched never announces its scan; wait for it only once.
          seen.add(directory);
          listed.set(directory, cwd);
          // The listener rescans a listed location itself; a first read may miss what it announced.
          if (!wasListed && (skillUpdates.get(directory) ?? 0) !== skillUpdatesBeforeRead) {
            yield* Queue.offer(skillRescans, cwd);
          }
          return workspace;
        }).pipe(Effect.scoped),
      );
    const textGeneration = yield* OpenCode2TextGeneration.make().pipe(
      Effect.provideService(OpenCode2Server.OpenCode2Server, openCode2Server),
    );

    const probeProvider = checkOpenCodeProviderStatus(
      effectiveConfig,
      host.paths.cwd,
      runtimeProbe.refresh,
      loadOpenCode2Models,
      processEnv,
      host.compatibility,
    ).pipe(
      Effect.map(stampIdentity),
      Effect.annotateLogs({ providerInstanceId: instanceId }),
      Effect.provideService(OpenCodeServerOwner.OpenCodeServerOwner, noLegacyServer),
      Effect.provideService(OpenCodeRuntime.OpenCodeRuntime, openCodeRuntime),
    );
    // Without an active managed release there is nothing to probe: the status names the offer.
    const notInstalledProvider = Effect.fn("OpenCodeDriver.notInstalledProvider")(function* (
      error: ManagedToolNotInstalledError,
    ) {
      const draft = yield* makePendingOpenCodeProvider(effectiveConfig);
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
    const checkProvider = resolveManagedExecutable("opencode").pipe(
      Effect.provideService(ManagedToolStore.ManagedToolStore, store),
      Effect.matchEffect({ onSuccess: () => probeProvider, onFailure: notInstalledProvider }),
    );

    const snapshotSettings = yield* makeProviderSnapshotSettingsSource(effectiveConfig);
    const snapshot = yield* makeManagedServerProvider<ProviderSnapshotSettings<OpenCodeSettings>>({
      resolveMaintenance: () =>
        Effect.succeed(
          makeManualOnlyProviderMaintenanceCapabilities({
            provider: DRIVER_KIND,
            packageName: null,
          }),
        ),
      getSettings: snapshotSettings.getSettings,
      streamSettings: snapshotSettings.streamSettings,
      haveSettingsChanged: haveProviderSnapshotSettingsChanged,
      checkProviderOnSettingsChange: () => false,
      // A failed or still-loading catalog must recover without a manual refresh.
      refreshOnInterval: (current) =>
        current.enabled &&
        current.installed &&
        current.status !== "ready" &&
        current.auth.status === "unknown",
      initialSnapshot: (settings) =>
        makePendingOpenCodeProvider(settings.provider).pipe(Effect.map(stampIdentity)),
      checkProvider,
      enrichSnapshot: ({ snapshot: checked, publishSnapshot, signalEnriched }) =>
        signalEnriched.pipe(
          Effect.andThen(
            Stream.runForEach(catalogWatch.changes, (catalog) =>
              publishSnapshot(
                catalog === undefined
                  ? checked
                  : withOpenCode2Catalog(checked, effectiveConfig, catalog),
              ),
            ),
          ),
        ),
    }).pipe(
      Effect.mapError((cause) =>
        driverError(`Failed to build OpenCode snapshot: ${cause.message ?? String(cause)}`, cause),
      ),
    );

    return {
      instanceId,
      driverKind: DRIVER_KIND,
      continuationIdentity,
      displayName,
      accentColor,
      enabled,
      snapshot,
      snapshotForCwd: (cwd) =>
        !enabled
          ? snapshot.getSnapshot
          : Effect.all(
              [
                snapshot.getSnapshot,
                listOpenCode2Workspace(cwd).pipe(
                  // Leaves room for the reads around the scan wait, which uses the same override.
                  Effect.timeout(2 * resolveProviderProbeTimeoutMs("opencode", 10_000, processEnv)),
                  Effect.mapError((cause) =>
                    driverError(`Failed to list OpenCode commands and skills for '${cwd}'`, cause),
                  ),
                ),
              ],
              { concurrency: "unbounded" },
            ).pipe(
              Effect.map(([machineSnapshot, { skills, commands }]) => ({
                ...machineSnapshot,
                skills: openCode2SkillsToServerProviderSkills(skills),
                slashCommands: openCode2CommandsToServerProviderSlashCommands(commands),
                // A finished scan lists at least the built-ins. None means it timed out, so the
                // registry decides from the provider's health.
                slashCommandsPending: commands.length > 0 ? false : undefined,
              })),
            ),
      workspaceRescans: Stream.merge(catalogWatch.rescans, Stream.fromQueue(skillRescans)),
      // A running server holds the executable an update replaces.
      beforeUpdate: openCode2Server.closeIdle,
      orchestrationAdapter,
      textGeneration,
    } satisfies ProviderInstance;
  }),
};
