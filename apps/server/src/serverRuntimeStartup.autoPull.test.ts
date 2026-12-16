import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import { expect, it } from "@effect/vitest";
import { DEFAULT_SERVER_SETTINGS, EnvironmentId, ProjectId } from "@noli/contracts";
import { DEFAULT_SIGNAL_EXPORT } from "@noli/shared/observability";
import * as OtelEnvironment from "@noli/shared/otelEnvironment";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";

import * as EnvironmentAuth from "./auth/EnvironmentAuth.ts";
import * as BackgroundPolicy from "./background/BackgroundPolicy.ts";
import * as ServerConfig from "./config.ts";
import * as ServerEnvironment from "./environment/ServerEnvironment.ts";
import * as GitWorkflowService from "./git/GitWorkflowService.ts";
import * as Keybindings from "./keybindings.ts";
import * as EffectWorker from "./orchestration-v2/EffectWorker.ts";
import * as LegacyV1ThreadImporter from "./orchestration-v2/legacy/LegacyV1ThreadImporter.ts";
import * as Orchestrator from "./orchestration-v2/Orchestrator.ts";
import * as ProjectStore from "./orchestration-v2/ProjectStore.ts";
import * as ProviderRuntimeRecovery from "./orchestration-v2/ProviderRuntimeRecoveryService.ts";
import * as ProviderSessionManager from "./orchestration-v2/ProviderSessionManager.ts";
import * as ThreadLaunch from "./orchestration-v2/ThreadLaunchService.ts";
import * as ThreadManagement from "./orchestration-v2/ThreadManagementService.ts";
import * as ExternalLauncher from "./process/externalLauncher.ts";
import * as ProjectService from "./project/ProjectService.ts";
import { ServerActivation } from "./serverActivation.ts";
import * as ServerLifecycleEvents from "./serverLifecycleEvents.ts";
import * as ServerRuntimeStartup from "./serverRuntimeStartup.ts";
import * as ServerSettings from "./serverSettings.ts";
import * as GitVcsDriver from "./vcs/GitVcsDriver.ts";

it.effect("parks automatic pull until activation without delaying command readiness", () =>
  Effect.gen(function* () {
    const activation = yield* Deferred.make<void>();
    const parked = yield* Deferred.make<void>();
    const release = yield* Deferred.make<void>();
    const statusCalled = yield* Deferred.make<string>();
    const statusInterrupted = yield* Deferred.make<void>();
    const cwd = "/auto-pull-project";
    const updatedAt = "2026-01-01T00:00:00.000Z";
    const snapshot = {
      projects: [
        {
          id: ProjectId.make("auto-pull-project"),
          title: "Auto pull project",
          workspaceRoot: cwd,
          repositoryIdentity: null,
          defaultModelSelection: null,
          scripts: [],
          createdAt: updatedAt,
          updatedAt,
          deletedAt: null,
        },
      ],
      updatedAt,
    };
    const recovery = {
      terminalizedRuns: 0,
      stoppedSessions: 0,
      closedRequests: 0,
      retiredEffects: 0,
      requeuedEffects: 0,
    };
    const importSummary = { importedThreadCount: 0, importedMessageCount: 0 };
    const dependencies: Layer.Layer<
      Layer.Services<ReturnType<typeof ServerRuntimeStartup.layerWithOptions>>
    > = Layer.mergeAll(
      Layer.mock(ServerConfig.ServerConfig)({
        ...(yield* ServerConfig.deriveServerPaths(cwd, undefined).pipe(Effect.provide(Path.layer))),
        baseDir: cwd,
        logLevel: "Error",
        traceMinLevel: "Info",
        traceTimingEnabled: false,
        traceBatchWindowMs: 200,
        traceMaxBytes: 1024,
        traceMaxFiles: 1,
        otlpTracesUrl: undefined,
        otlpMetricsUrl: undefined,
        otlpLogsUrl: undefined,
        otlpTracesExport: DEFAULT_SIGNAL_EXPORT,
        otlpMetricsExport: DEFAULT_SIGNAL_EXPORT,
        otlpLogsExport: DEFAULT_SIGNAL_EXPORT,
        otelEnvironment: OtelEnvironment.none,
        staticDir: undefined,
        devAllowedOrigins: [],
        desktopBootstrapToken: undefined,
        logWebSocketEvents: false,
        mode: "desktop",
        cwd,
        port: 3773,
        devUrl: undefined,
        noBrowser: true,
        startupPresentation: "browser",
        autoBootstrapProjectFromCwd: false,
      }),
      Layer.mock(Keybindings.Keybindings)({ start: Effect.void }),
      Layer.mock(LegacyV1ThreadImporter.LegacyV1ThreadImporter)({
        pendingThreadCount: Effect.succeed(0),
        reconcileShells: Effect.succeed(importSummary),
        importPendingTranscripts: Effect.succeed(importSummary),
      }),
      Layer.mock(ProviderRuntimeRecovery.ProviderRuntimeRecoveryService)({
        recover: Effect.succeed(recovery),
        prepareForShutdown: Effect.void,
        reconcile: () => Effect.succeed(recovery),
      }),
      Layer.mock(Orchestrator.OrchestratorV2)({ recoverDelegatedTasks: Effect.void }),
      Layer.mock(ProviderSessionManager.ProviderSessionManagerV2)({ shutdown: Effect.void }),
      Layer.mock(EffectWorker.OrchestrationEffectWorkerV2)({ runOnce: () => Effect.never }),
      Layer.mock(ServerLifecycleEvents.ServerLifecycleEvents)({
        publish: (event) => Effect.succeed({ ...event, sequence: 1 }),
      }),
      Layer.mock(BackgroundPolicy.BackgroundPolicy)({}),
      Layer.mock(ServerSettings.ServerSettingsService)({
        start: Effect.void,
        getSettings: Effect.succeed({ ...DEFAULT_SERVER_SETTINGS, defaultAutoPull: true }),
      }),
      Layer.mock(ServerEnvironment.ServerEnvironment)({
        getDescriptor: Effect.succeed({
          environmentId: EnvironmentId.make("auto-pull-environment"),
          label: "Test environment",
          platform: { os: "darwin", arch: "arm64" },
          serverVersion: "0.0.0-test",
          capabilities: { repositoryIdentity: true },
        }),
      }),
      Layer.mock(ProjectStore.ProjectStoreV2)({
        listShells: () => Effect.succeed(snapshot.projects),
      }),
      Layer.mock(ProjectService.ProjectService)({}),
      Layer.mock(ThreadLaunch.ThreadLaunchService)({}),
      Layer.mock(ThreadManagement.ThreadManagementService)({}),
      Layer.mock(GitVcsDriver.GitVcsDriver)({
        statusDetailsRemote: (root) =>
          Deferred.succeed(statusCalled, root).pipe(
            Effect.andThen(Effect.never),
            Effect.onInterrupt(() => Deferred.succeed(statusInterrupted, undefined)),
          ),
      }),
      Layer.mock(GitWorkflowService.GitWorkflowService)({}),
      NodeCrypto.layer,
      Layer.mock(EnvironmentAuth.EnvironmentAuth)({}),
      Layer.mock(ExternalLauncher.ExternalLauncher)({}),
      Path.layer,
    );

    yield* Effect.gen(function* () {
      const startup = yield* ServerRuntimeStartup.ServerRuntimeStartup;
      yield* startup.markHttpListening;

      yield* Effect.raceFirst(Deferred.await(parked), Deferred.await(statusCalled));
      expect(yield* Deferred.isDone(activation)).toBe(false);
      expect(yield* Deferred.isDone(statusCalled)).toBe(false);
      expect(yield* Deferred.isDone(parked)).toBe(true);

      yield* Deferred.succeed(release, undefined);
      yield* Deferred.await(activation);
      expect(yield* Deferred.await(statusCalled)).toBe(cwd);
      yield* startup.awaitCommandReady;
    }).pipe(
      Effect.provide(
        ServerRuntimeStartup.layerWithOptions({
          activate: Deferred.succeed(activation, undefined).pipe(Effect.asVoid),
          awaitAuxiliaryParked: Deferred.succeed(parked, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
          ),
        }).pipe(Layer.provide(dependencies)),
      ),
      Effect.provideService(ServerActivation, Deferred.await(activation)),
    );
    expect(yield* Deferred.isDone(statusInterrupted)).toBe(true);
  }),
);
