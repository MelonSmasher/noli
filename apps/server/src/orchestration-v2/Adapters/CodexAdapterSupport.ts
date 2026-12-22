import {
  defaultInstanceIdForDriver,
  ProviderDriverKind,
  type OrchestrationV2ProviderCapabilities,
  type OrchestrationV2ProviderSession,
  type ProviderInstanceId,
  type ThreadId,
} from "@noli/contracts";
import type * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import type * as McpProviderSessions from "@noli/provider-core/server/McpProviderSessions";
import * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as ProviderEventLoggers from "@noli/provider-core/server/ProviderEventLoggers";
import { AgentScope } from "@noli/shared/AgentScope";
import type * as CodexClient from "effect-codex-app-server/client";
import * as Context from "effect/Context";
import type * as Digest from "effect/crypto/Digest";
import * as Effect from "effect/Effect";
import type * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import type * as Path from "effect/Path";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import type * as Scope from "effect/Scope";

import type * as ServerSettings from "../../serverSettings.ts";
import type { ServerConfig } from "../../config.ts";
import type { CodexRuntimeSettings } from "../../managedTools/managedExecutable.ts";
import * as ManagedToolStore from "../../managedTools/ManagedToolStore.ts";
import * as PortScanner from "../../preview/PortScanner.ts";
import * as CodexSandbox from "../../provider/CodexSandbox.ts";
import type * as ForgeAgentReach from "../../provider/ForgeAgentReach.ts";

export const CODEX_DRIVER_KIND = ProviderDriverKind.make("codex");
export const CODEX_DEFAULT_INSTANCE_ID = defaultInstanceIdForDriver(CODEX_DRIVER_KIND);

export const codexViewedIdlePolicy = (invalidated: Effect.Effect<void> = Effect.never) => ({
  timeoutMs: 8 * 60 * 1000,
  invalidated,
});

export const CodexProviderCapabilities = {
  sessions: {
    supportsMultipleProviderThreadsPerSession: true,
    supportsModelSwitchInSession: true,
    supportsProviderSwitchingViaHandoff: true,
    supportsRuntimeModeSwitchInSession: true,
    pendingRequestsSurviveRestart: false,
  },
  threads: {
    canCreateEmptyThread: true,
    canReadThreadSnapshot: true,
    canRollbackThread: true,
    canForkThread: true,
    canForkFromTurn: true,
    canForkWhileSourceRunning: true,
    canForkFromSubagentThread: true,
    exposesNativeThreadId: true,
  },
  turns: {
    exposesNativeTurnId: true,
    emitsTurnStarted: true,
    emitsTurnCompleted: true,
    supportsInterrupt: true,
    supportsNativeResume: true,
    supportsActiveSteering: true,
    activeSteeringDuringCompaction: true,
    supportsSteeringByInterruptRestart: true,
    supportsQueuedMessages: true,
    terminalStatusQuality: "strong",
  },
  streaming: {
    streamsAssistantText: true,
    streamsReasoning: true,
    streamsToolOutput: true,
    streamsPlanText: true,
    emitsMessageCompleted: true,
  },
  tools: {
    exposesToolItemIds: true,
    emitsToolStarted: true,
    emitsToolCompleted: true,
    emitsToolOutput: true,
    supportsMcpTools: true,
    supportsDynamicToolCallbacks: true,
  },
  approvals: {
    supportsCommandApproval: true,
    supportsFileReadApproval: true,
    supportsFileChangeApproval: true,
    supportsApplyPatchApproval: true,
    approvalsHaveNativeRequestIds: true,
    approvalCallbacksAreLiveOnly: true,
    approvalsCanOriginateFromSubagents: true,
  },
  planning: {
    emitsPlanUpdated: true,
    emitsTodoList: true,
    emitsProposedPlan: true,
    supportsStructuredQuestions: true,
    planDeltasHaveItemIds: true,
  },
  subagents: {
    supportsSubagents: true,
    exposesSubagentThreadIds: true,
    emitsSubagentLifecycle: true,
    canWaitForSubagents: true,
    canCloseSubagents: true,
    canForkSubagentThread: true,
  },
  context: {
    acceptsSystemContext: true,
    acceptsDeveloperContext: true,
    acceptsSyntheticUserContext: true,
    canGenerateSummaries: true,
    canConsumeHandoffSummaries: true,
    supportsDeltaHandoff: true,
    supportsFullThreadHandoff: true,
    maxRecommendedHandoffChars: null,
  },
  checkpointing: {
    appCanCheckpointFilesystem: true,
    supportsNestedCheckpointScopes: true,
    providerCanRollbackConversation: true,
    providerRollbackReturnsSnapshot: true,
    providerCanReadConversationSnapshot: true,
  },
  identity: {
    nativeThreadIds: "strong",
    nativeTurnIds: "strong",
    nativeItemIds: "strong",
    nativeRequestIds: "strong",
  },
  runtimePolicy: {
    enforcement: "native",
  },
} satisfies OrchestrationV2ProviderCapabilities;

/** What a session runs with: the instance's settings and its home in Noli's state. */
export type CodexSessionSettings = Omit<CodexRuntimeSettings, "binaryPath">;

/** What an open session's app-server was started with. */
export interface CodexAppServerLaunch {
  readonly binaryPath: string;
  readonly environment: NodeJS.ProcessEnv;
}

export interface CodexAppServerClientOpenInput {
  readonly instanceId: ProviderInstanceId;
  readonly threadId: ThreadId;
  readonly providerSessionId: OrchestrationV2ProviderSession["id"];
  readonly runtimePolicy: ProviderAdapter.ProviderAdapterRuntimePolicy;
  readonly settings: CodexSessionSettings;
  readonly environment: NodeJS.ProcessEnv;
}

export interface CodexAppServerClientFactoryShape {
  readonly open: (input: CodexAppServerClientOpenInput) => Effect.Effect<
    CodexClient.CodexAppServerClient["Service"] & {
      readonly windowsShellThreads?: Effect.Effect<ReadonlyArray<string>>;
    },
    ProviderAdapter.ProviderAdapterOpenSessionError,
    Scope.Scope
  >;
  /** Whether the session's app-server Codex, as `open` started it, can start its command sandbox. */
  readonly probeSandbox?: (input: {
    readonly providerSessionId: OrchestrationV2ProviderSession["id"];
  }) => Effect.Effect<CodexSandbox.CodexSandboxBlockedError | undefined>;
}

export class CodexAppServerClientFactory extends Context.Service<
  CodexAppServerClientFactory,
  CodexAppServerClientFactoryShape
>()("noli/orchestration-v2/Adapters/CodexAdapterSupport/CodexAppServerClientFactory") {}

export type CodexAdapterDriverEnv =
  | CodexAppServerClientFactory
  | Digest.Digest
  | FileSystem.FileSystem
  | IdAllocator.IdAllocatorV2
  | McpProviderSessions.McpProviderSessions
  | Path.Path
  | PortScanner.PortDiscovery
  | ServerSettings.ServerSettingsService
  | ServerConfig
  | ForgeAgentReach.ForgeAgentReach;

export const layerAppServerClientFactory: Layer.Layer<
  CodexAppServerClientFactory,
  never,
  | ChildProcessSpawner.ChildProcessSpawner
  | FileSystem.FileSystem
  | Path.Path
  | PortScanner.PortDiscovery
  | ProviderEventLoggers.ProviderEventLoggers
  | ManagedToolStore.ManagedToolStore
> = Layer.effect(
  CodexAppServerClientFactory,
  Effect.gen(function* () {
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
    const eventLoggers = yield* ProviderEventLoggers.ProviderEventLoggers;
    const agentScope = yield* AgentScope;
    const portDiscovery = yield* PortScanner.PortDiscovery;
    const store = yield* ManagedToolStore.ManagedToolStore;
    const sandboxProbe = yield* CodexSandbox.makeSandboxProbe;
    // Kept per open session, so a probe tests that binary even after an update makes another
    // release active.
    const launchedSessions = new Map<string, CodexAppServerLaunch>();

    return CodexAppServerClientFactory.of({
      probeSandbox: Effect.fn("CodexAppServerClientFactory.probeSandbox")(function* (input) {
        const launched = launchedSessions.get(input.providerSessionId);
        return launched === undefined ? undefined : yield* sandboxProbe(launched);
      }),
      // `openCodexAppServerClient` owns the `CodexAdapter.open` span.
      open: Effect.fnUntraced(function* (input) {
        const { openCodexAppServerClient } = yield* Effect.tryPromise({
          try: () => import("./CodexAdapter.ts"),
          catch: (cause) =>
            new ProviderAdapter.ProviderAdapterOpenSessionError({
              driver: CODEX_DRIVER_KIND,
              providerSessionId: input.providerSessionId,
              cause,
            }),
        });
        yield* Effect.addFinalizer(() =>
          Effect.sync(() => launchedSessions.delete(input.providerSessionId)),
        );
        return yield* openCodexAppServerClient(input, (launch) =>
          launchedSessions.set(input.providerSessionId, launch),
        ).pipe(
          Effect.provideService(ManagedToolStore.ManagedToolStore, store),
          Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
          Effect.provideService(ProviderEventLoggers.ProviderEventLoggers, eventLoggers),
          Effect.provideService(AgentScope, agentScope),
          Effect.provideService(PortScanner.PortDiscovery, portDiscovery),
        );
      }),
    });
  }),
);
