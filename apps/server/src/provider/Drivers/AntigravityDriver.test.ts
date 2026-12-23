import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import {
  AccountId,
  accountInstanceId,
  ANTIGRAVITY_DEFAULT_MODEL,
  EnvironmentId,
  MessageId,
  NodeId,
  ProjectId,
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderSessionId,
  RunAttemptId,
  RunId,
  ThreadId,
  type AntigravitySettings,
  type ManagedToolsState,
  type ServerProvider,
  type ServerProviderUsageLimits,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Redacted from "effect/Redacted";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import * as BackgroundPolicy from "../../background/BackgroundPolicy.ts";
import * as HostPowerMonitor from "../../background/HostPowerMonitor.ts";
import * as ServerConfig from "../../config.ts";
import * as ServerSettings from "../../serverSettings.ts";
import * as AntigravityInstallation from "../AntigravityInstallation.ts";
import {
  ANTIGRAVITY_AUTH_STDOUT_PREFIX,
  resolveAntigravityInstanceDirectories,
} from "../antigravityAuthSupport.ts";
import * as ProviderEventLoggers from "@noli/provider-core/server/ProviderEventLoggers";
import * as McpProviderSessions from "@noli/provider-core/server/McpProviderSessions";
import * as ForgeAgentReach from "../ForgeAgentReach.ts";
import * as ModelCatalog from "@noli/provider-core/server/ModelCatalog";
import * as ModelManifest from "../ModelManifest.ts";
import * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import { knownProviderFailureMessage } from "@noli/provider-core/server/failure";
import type { ProviderInstance } from "@noli/provider-core/server/driver";
import {
  ManagedToolNotInstalledError,
  ManagedToolsStateRef,
} from "../../managedTools/managedExecutable.ts";
import { resolveProviderCompatibility } from "../providerCompatibility.ts";
import { writeProviderStatusCache } from "../providerStatusCache.ts";
import { AntigravityDriver } from "./AntigravityDriver.ts";
import * as ProviderHostLive from "../ProviderHostLive.ts";
import * as ServerSecretStore from "../../auth/ServerSecretStore.ts";

const hostPlatform = HostProcess.Platform.defaultValue();
const windowsHost = hostPlatform === "win32";
const decodeRequest = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Struct({
      method: Schema.optional(Schema.String),
      params: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
    }),
  ),
);
const blockedCredentialKeys = new Set([
  "GEMINI_API_KEY",
  "GOOGLE_API_KEY",
  "GOOGLE_APPLICATION_CREDENTIALS",
  "GOOGLE_GENAI_USE_VERTEXAI",
]);

function shellQuote(value: string): string {
  return `'${value.replaceAll("'", `'"'"'`)}'`;
}

const makeHarness = Effect.fn("makeAntigravityDriverHarness")(function* (
  options: {
    readonly enabled?: boolean;
    readonly config?: Partial<AntigravitySettings>;
    /** Extra instance variables, such as ones a parent Noli turn already exported. */
    readonly environment?: ReadonlyArray<{ readonly name: string; readonly value: string }>;
    /** Provider status saved by an earlier server run. */
    readonly statusCache?: (instanceId: ProviderInstanceId) => ServerProvider;
    /** The version Settings → About → Tools offers, named by a not-installed status. */
    readonly offeredVersion?: string;
    /** Replaces the chat default that the bundled manifest names. */
    readonly defaultChatModel?: string;
    /** Whether the user allows usage reads. Absent leaves the driver default. */
    readonly usageAccess?: Effect.Effect<boolean>;
    /** Write a Google token so `agy usage` would run if the driver probed. */
    readonly signedIn?: boolean;
    /** Version reported by the acquired executable for usage-probe tests. */
    readonly usageVersion?: string;
    /** stdout for `agy usage --json`; omitted, the stub rejects the subcommand. */
    readonly usageStdout?: string;
    /** The only access token `agy usage` accepts; any other sign-in is asked to sign in again. */
    readonly usageAcceptsToken?: string;
    /** An account's instance id, so the driver reads that account's vault entries. */
    readonly instanceId?: ProviderInstanceId;
    /** The fleet's usage seam, as on a machine whose fleet reads this account. */
    readonly fleetUsage?: ProviderHost.ProviderFleetUsage;
  } = {},
) {
  const { usageStdout, usageAcceptsToken } = options;
  const host = yield* ProviderHost.ProviderHost;
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const config = yield* ServerConfig.ServerConfig;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const nodePath = yield* HostProcess.ExecutablePath;
  const baseEnv = yield* HostProcess.Environment;
  const bundledCatalog = yield* ModelCatalog.ModelCatalog;
  const root = yield* fs.makeTempDirectoryScoped({ prefix: "noli-antigravity-driver-" });
  const instanceId = options.instanceId ?? ProviderInstanceId.make(path.basename(root));
  const mockAgentPath = yield* path.fromFileUrl(
    new URL("../../../scripts/acp-mock-agent.ts", import.meta.url),
  );
  const requestLog = path.join(root, "requests.jsonl");
  const directories = yield* resolveAntigravityInstanceDirectories(config.stateDir, instanceId);
  const profileDirectory = directories.profile;
  // Ends with the vendor CLI folder, so the driver appends nothing whatever the host PATH holds.
  const instancePath = `${path.join(root, "instance-bin")}:${baseEnv.PATH ?? ""}:${baseEnv.HOME?.trim() || (yield* HostProcess.HomeDirectory)}/.local/bin`;

  const agentExecutables = new Set<string>();
  const makeExecutable = Effect.fn("AntigravityDriverTest.makeExecutable")(function* (
    name: string,
    options: {
      readonly loginRequired?: boolean;
      /** `data` of the agent's "Internal error" response to `session/new`. */
      readonly newSessionErrorData?: unknown;
      readonly initialMode?: string;
      readonly agentVersion?: string;
    } = {},
  ) {
    const directory = path.join(root, name);
    const executablePath = path.join(directory, "agy");
    yield* fs.makeDirectory(directory, { recursive: true });
    const authorizationUrl =
      "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&redirect_uri=http%3A%2F%2F127.0.0.1%3A51234%2F&state=fixture-state";
    yield* fs.writeFileString(
      executablePath,
      [
        "#!/bin/sh",
        usageStdout === undefined
          ? `if [ "$3" = "usage" ]; then echo 'Error: unexpected argument "usage".' >&2; exit 1; fi`
          : usageAcceptsToken === undefined
            ? `if [ "$3" = "usage" ]; then printf '%s\\n' ${shellQuote(usageStdout)}; exit 0; fi`
            : `if [ "$3" = "usage" ]; then if grep -qF ${shellQuote(JSON.stringify(usageAcceptsToken))} "$HOME/.gemini/antigravity-cli/antigravity-oauth-token" 2>/dev/null && ! grep -q refresh_token "$HOME/.gemini/antigravity-cli/antigravity-oauth-token"; then printf '%s\\n' ${shellQuote(usageStdout)}; exit 0; fi; echo 'Error: please sign in.' >&2; exit 1; fi`,
        ...(options.loginRequired
          ? [`printf '%s\\n' ${shellQuote(ANTIGRAVITY_AUTH_STDOUT_PREFIX + authorizationUrl)}`]
          : []),
        ...(options.newSessionErrorData === undefined
          ? []
          : [
              `export NOLI_ACP_NEW_SESSION_ERROR_DATA=${shellQuote(JSON.stringify(options.newSessionErrorData))}`,
            ]),
        ...(options.initialMode === undefined
          ? []
          : [`export NOLI_ACP_INITIAL_MODE=${shellQuote(options.initialMode)}`]),
        `export NOLI_ACP_AGENT_VERSION=${shellQuote(options.agentVersion ?? "1.5.12")}`,
        `exec ${shellQuote(nodePath)} ${shellQuote(mockAgentPath)} "$@"`,
        "",
      ].join("\n"),
    );
    yield* fs.chmod(executablePath, 0o755);
    agentExecutables.add(executablePath);
    return {
      executablePath,
      version: name,
    } satisfies AntigravityInstallation.AntigravityExecutable;
  });

  const first = yield* makeExecutable("runtime 'one");
  const second = yield* makeExecutable("runtime two");
  const signedOut = yield* makeExecutable("runtime signed-out", { loginRequired: true });
  const controls: {
    selected: AntigravityInstallation.AntigravityExecutable;
    failResolution: boolean;
    /** No active release, as `ManagedToolStore` reports one that was never installed. */
    notInstalled: boolean;
    beforeAcquire: Effect.Effect<void>;
  } = {
    selected: first,
    failResolution: false,
    notInstalled: false,
    beforeAcquire: Effect.void,
  };
  if (options.usageVersion !== undefined) {
    controls.selected = { ...controls.selected, version: options.usageVersion };
  }
  const acquisitions: Array<string> = [];
  const releases: Array<string> = [];
  const launches: Array<{
    command: string;
    args: ReadonlyArray<string>;
    cwd: string | undefined;
    extendEnv: boolean | undefined;
    environment: Record<string, string | undefined>;
    profileDirectory: string | undefined;
    forceFileStorage: string | undefined;
    credentialKeys: ReadonlyArray<string>;
    geminiApiKey: string | undefined;
    agent: boolean;
    handle: ChildProcessSpawner.ChildProcessHandle;
  }> = [];

  const unavailable = (operation: string) =>
    controls.notInstalled
      ? new AntigravityInstallation.AntigravityInstallationError({
          operation,
          detail: "Antigravity is not installed.",
          cause: new ManagedToolNotInstalledError({ tool: "antigravity", state: "missing" }),
        })
      : controls.failResolution
        ? new AntigravityInstallation.AntigravityInstallationError({
            operation,
            detail: "Fixture resolution failed.",
          })
        : undefined;
  const layerInstallation = Layer.mock(AntigravityInstallation.AntigravityInstallation)({
    compatibility: (version) =>
      Effect.succeed(
        resolveProviderCompatibility(
          ModelManifest.BUNDLED_MODEL_MANIFEST.compatibility,
          ProviderDriverKind.make("antigravity"),
          version,
        ),
      ),
    resolve: () =>
      Effect.suspend(() => {
        const error = unavailable("resolve");
        return error ? Effect.fail(error) : Effect.succeed(controls.selected);
      }),
    acquire: () =>
      Effect.gen(function* () {
        yield* controls.beforeAcquire;
        const error = unavailable("acquire");
        if (error) return yield* error;
        const selected = controls.selected;
        acquisitions.push(selected.version);
        yield* Effect.addFinalizer(() =>
          Effect.sync(() => {
            releases.push(selected.version);
          }),
        );
        return selected;
      }),
  });
  const managedToolsState = yield* SubscriptionRef.make<ManagedToolsState>({
    automaticChecks: true,
    tools:
      options.offeredVersion === undefined
        ? []
        : [
            {
              tool: "antigravity",
              label: "Antigravity",
              supported: true,
              installation: "missing",
              active: null,
              previous: null,
              offer: { id: "a".repeat(32), version: options.offeredVersion },
              checking: false,
              checkedAt: null,
              checkError: null,
              operation: null,
            },
          ],
  });
  const observedSpawner = ChildProcessSpawner.make((command) =>
    Effect.gen(function* () {
      if (command._tag !== "StandardCommand")
        return yield* Effect.die("Unexpected process pipeline.");
      const handle = yield* spawner.spawn(command);
      const environment = command.options.env ?? {};
      const env = (name: string) => {
        const value = environment[name];
        return Redacted.isRedacted(value) ? Redacted.value(value) : value;
      };
      launches.push({
        command: command.command,
        args: command.args.map(String),
        cwd: command.options.cwd,
        extendEnv: command.options.extendEnv,
        environment: Object.fromEntries(Object.keys(environment).map((name) => [name, env(name)])),
        profileDirectory: env("GEMINI_HOME"),
        forceFileStorage: env("AGY_ACP_FORCE_FILE_STORAGE"),
        credentialKeys: Object.keys(environment).filter((key) =>
          blockedCredentialKeys.has(key.toUpperCase()),
        ),
        geminiApiKey: env("GEMINI_API_KEY"),
        agent: agentExecutables.has(command.command),
        handle,
      });
      return handle;
    }),
  );
  if (options.statusCache) {
    yield* writeProviderStatusCache({
      filePath: path.join(config.providerStatusCacheDir, `${instanceId}.json`),
      provider: options.statusCache(instanceId),
    });
  }
  if (options.signedIn) {
    const tokenPath = path.join(profileDirectory, "antigravity-acp", "antigravity-oauth-token");
    yield* fs.makeDirectory(path.dirname(tokenPath), { recursive: true });
    yield* fs.writeFileString(
      tokenPath,
      JSON.stringify({
        token: { access_token: "fixture-token", refresh_token: "fixture-refresh" },
        auth_method: "oauth-personal",
        id_token_email: "person@example.com",
      }),
    );
  }
  const instance = yield* AntigravityDriver.create({
    instanceId,
    displayName: "Google test account",
    environment: [],
    enabled: options.enabled ?? true,
    ...(options.usageAccess !== undefined ? { usageAccess: options.usageAccess } : {}),
    config: { ...AntigravityDriver.defaultConfig(), ...options.config },
  }).pipe(
    // The driver starts from the environment the server runs in.
    Effect.provideService(HostProcess.Environment, {
      ...process.env,
      ...Object.fromEntries(
        [
          { name: "PATH", value: instancePath },
          { name: "NOLI_ACP_ANTIGRAVITY", value: "1" },
          { name: "NOLI_ACP_REQUEST_LOG_PATH", value: requestLog },
          { name: "GEMINI_API_KEY", value: "must-not-be-used" },
          { name: "google_api_key", value: "must-not-be-used" },
          { name: "GOOGLE_APPLICATION_CREDENTIALS", value: "/must-not-be-used.json" },
          { name: "GOOGLE_GENAI_USE_VERTEXAI", value: "true" },
          { name: "GEMINI_HOME", value: "/must-not-be-used" },
          { name: "BROWSER", value: "must-not-run" },
          ...(options.environment ?? []),
        ].map((variable) => [variable.name, variable.value]),
      ),
    }),
    Effect.provide(layerInstallation),
    Effect.provideService(ProviderHost.ProviderHost, {
      ...host,
      ...(options.fleetUsage ? { fleetUsage: options.fleetUsage } : {}),
    }),
    Effect.provideService(ManagedToolsStateRef, managedToolsState),
    Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, observedSpawner),
    Effect.provideService(
      ModelCatalog.ModelCatalog,
      options.defaultChatModel === undefined
        ? bundledCatalog
        : ModelCatalog.ModelCatalog.of({
            ...bundledCatalog,
            current: () =>
              Effect.succeed({ models: [], defaultChatModel: options.defaultChatModel }),
          }),
    ),
  );
  const refresh = instance.refreshModels;
  if (!refresh) return yield* Effect.die("Antigravity does not expose model refresh.");
  const readRequests = Effect.gen(function* () {
    if (!(yield* fs.exists(requestLog))) return [];
    const text = yield* fs.readFileString(requestLog);
    return yield* Effect.forEach(text.split(/\r?\n/u).filter(Boolean), (line) =>
      decodeRequest(line),
    );
  });
  const assertClosed = Effect.gen(function* () {
    for (const launch of launches) {
      yield* launch.handle.exitCode.pipe(Effect.ignore);
      expect(yield* launch.handle.isRunning).toBe(false);
      if (launch.cwd) expect(yield* fs.exists(launch.cwd)).toBe(false);
    }
  });
  return {
    instance,
    refresh,
    makeExecutable,
    fs,
    path,
    profileDirectory,
    instancePath,
    first,
    second,
    signedOut,
    controls,
    acquisitions,
    releases,
    launches,
    readRequests,
    assertClosed,
  };
});

const layerDeps = ServerConfig.layerTest(process.cwd(), {
  prefix: "noli-antigravity-driver-config-",
}).pipe(
  Layer.provideMerge(
    BackgroundPolicy.layer.pipe(
      Layer.provide(Layer.effect(HostPowerMonitor.HostPowerMonitor, HostPowerMonitor.make())),
    ),
  ),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(
    Layer.succeed(
      ProviderEventLoggers.ProviderEventLoggers,
      ProviderEventLoggers.NoOpProviderEventLoggers,
    ),
  ),
  Layer.provideMerge(ModelManifest.layerTest),
  Layer.provideMerge(IdAllocator.layer),
  Layer.provideMerge(Layer.merge(McpProviderSessions.layer, ForgeAgentReach.layerNone)),
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
);
const layerTest = ProviderHostLive.layerWithoutAccounts.pipe(
  Layer.provideMerge(ServerSecretStore.layer),
  Layer.provideMerge(layerDeps),
);

it.layer(layerTest)("AntigravityDriver", (it) => {
  it.effect.skipIf(windowsHost)(
    "refreshes the selected executable and limits form capabilities to chat",
    () =>
      Effect.gen(function* () {
        const h = yield* makeHarness();
        yield* h.refresh();
        const snapshot = yield* h.instance.snapshot.getSnapshot;
        expect(snapshot.status).toBe("ready");
        expect(snapshot.auth.status).toBe("authenticated");
        expect(snapshot.models.map((model) => model.slug)).toEqual([
          "gemini-test-low",
          "gemini-test-high",
        ]);
        expect(snapshot.models[0]?.aliases).toContain(ANTIGRAVITY_DEFAULT_MODEL);
        expect(snapshot.models.every((model) => model.isLegacy !== true)).toBe(true);
        expect(snapshot.slashCommands.map((command) => command.name)).toEqual(["plan", "logout"]);
        expect(snapshot.supportsTextGeneration).toBe(true);
        h.controls.selected = h.second;
        yield* h.refresh();

        expect(h.acquisitions).toEqual([h.first.version, h.second.version]);
        const agentLaunches = h.launches.filter((launch) => launch.agent);
        expect(agentLaunches.map((launch) => launch.command)).toEqual([
          h.first.executablePath,
          h.second.executablePath,
        ]);
        for (const launch of agentLaunches) {
          expect(launch.args).toEqual([
            "acp",
            "--disable-telemetry",
            "--gemini-dir",
            h.profileDirectory,
            "--app-data-dir",
            "antigravity-acp",
          ]);
          expect(launch.profileDirectory).toBe(h.profileDirectory);
          expect(launch.forceFileStorage).toBe("1");
          expect(launch.extendEnv).toBe(false);
          // The managed release is updated by Noli, never by agy itself.
          expect(launch.environment.AGY_CLI_DISABLE_AUTO_UPDATE).toBe("true");
        }
        for (const launch of h.launches) expect(launch.credentialKeys).toEqual([]);
        expect(h.releases).toEqual([h.first.version, h.second.version]);
        const requests = yield* h.readRequests;
        const refreshMethods = [
          "initialize",
          "auth/login",
          "session/new",
          "session/set_config_option",
          "session/set_config_option",
        ];
        expect(requests.map((request) => request.method)).toEqual([
          ...refreshMethods,
          ...refreshMethods,
        ]);
        // Each refresh reads the other model's levels, then restores the model it started on.
        expect(
          requests
            .filter((request) => request.method === "session/set_config_option")
            .map((request) => [request.params?.configId, request.params?.value]),
        ).toEqual([
          ["model", "gemini-test-high"],
          ["model", "gemini-test-low"],
          ["model", "gemini-test-high"],
          ["model", "gemini-test-low"],
        ]);
        expect(
          requests
            .filter((request) => request.method === "auth/login")
            .map((request) => request.params?.methodId),
        ).toEqual(["oauth-personal", "oauth-personal"]);
        expect(
          requests
            .filter((request) => request.method === "session/new")
            .map((request) => request.params?.mcpServers),
        ).toEqual([[], []]);
        yield* h.assertClosed;
        yield* h.instance.textGeneration
          .generateThreadTitle({
            cwd: h.profileDirectory,
            message: "Name this thread",
            modelSelection: { instanceId: h.instance.instanceId, model: "gemini-test-low" },
          })
          .pipe(Effect.ignore);
        const workspace = yield* h.fs.makeTempDirectoryScoped({ prefix: "noli-ag-chat-" });
        const threadId = ThreadId.make("thread-antigravity-capabilities");
        const runtimePolicy = ProviderAdapter.ProviderAdapterRuntimePolicy.make({
          runtimeMode: "approval-required",
          interactionMode: "default",
          cwd: workspace,
        });
        const modelSelection = { instanceId: h.instance.instanceId, model: "gemini-test-low" };
        const session = yield* h.instance.orchestrationAdapter.openSession({
          threadId,
          providerSessionId: ProviderSessionId.make("provider-session-antigravity-capabilities"),
          modelSelection,
          runtimePolicy,
        });
        yield* session.ensureThread({ threadId, modelSelection, runtimePolicy });

        const helper = {
          fs: { readTextFile: false, writeTextFile: false },
          terminal: false,
          session: { notices: {}, compaction: {} },
        };
        expect(
          (yield* h.readRequests)
            .filter((request) => request.method === "initialize")
            .map((request) => request.params?.clientCapabilities),
        ).toEqual([
          // Two model refreshes, then thread title generation.
          helper,
          helper,
          helper,
          {
            fs: { readTextFile: true, writeTextFile: false },
            terminal: false,
            session: { notices: {}, compaction: {} },
            elicitation: { form: {} },
          },
        ]);
      }),
  );

  it.effect.skipIf(windowsHost)(
    "keeps the user's own skills and permissions out of the profile in any runtime mode",
    () =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const userHome = yield* fs.makeTempDirectoryScoped();
        const skillSource = path.join(userHome, "dotfiles", "skills", "review");
        const configSkills = path.join(userHome, ".gemini", "config", "skills");
        yield* fs.makeDirectory(skillSource, { recursive: true });
        yield* fs.writeFileString(path.join(skillSource, "SKILL.md"), "---\nname: review\n---\n");
        yield* fs.makeDirectory(configSkills, { recursive: true });
        yield* fs.symlink(skillSource, path.join(configSkills, "review"));
        const h = yield* makeHarness({ environment: [{ name: "HOME", value: userHome }] });
        const workspace = yield* fs.makeTempDirectoryScoped();
        const modelSelection = { instanceId: h.instance.instanceId, model: "gemini-test-low" };
        const decodeJson = Schema.decodeUnknownEffect(Schema.fromJsonString(Schema.Unknown));
        // The agy CLI rejects `yolo` and `auto_edit`; it stays in `default` and Noli answers its requests.
        h.controls.selected = yield* h.makeExecutable("runtime cli", { initialMode: "auto_edit" });
        for (const runtimeMode of [
          "full-access",
          "auto-accept-edits",
          "auto",
          "approval-required",
        ] as const) {
          const requestsBefore = (yield* h.readRequests).length;
          const cliThreadId = ThreadId.make(`thread-antigravity-cli-${runtimeMode}`);
          const cliPolicy = ProviderAdapter.ProviderAdapterRuntimePolicy.make({
            runtimeMode,
            interactionMode: "default",
            cwd: workspace,
          });
          const cliSession = yield* h.instance.orchestrationAdapter.openSession({
            threadId: cliThreadId,
            providerSessionId: ProviderSessionId.make(`provider-session-cli-${runtimeMode}`),
            modelSelection,
            runtimePolicy: cliPolicy,
          });
          yield* cliSession.ensureThread({
            threadId: cliThreadId,
            modelSelection,
            runtimePolicy: cliPolicy,
          });
          // Noli's profile is private: nothing in it names the user's ~/.gemini.
          expect(yield* fs.exists(path.join(h.profileDirectory, "config", "skills.json"))).toBe(
            false,
          );
          expect(
            yield* decodeJson(
              yield* fs.readFileString(
                path.join(h.profileDirectory, "antigravity-acp", "settings.json"),
              ),
            ),
          ).not.toHaveProperty("permissions");
          expect(h.launches.at(-1)?.args).toEqual([
            "acp",
            "--disable-telemetry",
            "--gemini-dir",
            h.profileDirectory,
            "--app-data-dir",
            "antigravity-acp",
            "--log-file",
            expect.stringMatching(/[/\\]antigravity-acp[/\\]log[/\\]acp-server-noli-[^/\\]+\.log$/),
          ]);
          expect(
            (yield* h.readRequests)
              .slice(requestsBefore)
              .filter(
                (request) =>
                  request.method === "session/set_config_option" &&
                  request.params?.configId === "mode",
              )
              .map((request) => request.params?.value),
          ).toEqual(["default"]);
        }
      }),
  );

  it.effect.skipIf(windowsHost)(
    "gives a thread session its own Noli thread and MCP fallback environment",
    () =>
      Effect.gen(function* () {
        const h = yield* makeHarness({
          environment: [
            { name: "NOLI_THREAD_ID", value: "thread-antigravity-ambient" },
            { name: "NOLI_ACP_MCP_ENDPOINT", value: "http://127.0.0.1:9/ambient" },
            { name: "NOLI_ACP_MCP_AUTHORIZATION", value: "Bearer ambient-token" },
            { name: "NOLI_ACP_MCP_NODE", value: "/ambient/node" },
            { name: "NOLI_ACP_MCP_ENTRYPOINT", value: "/ambient/entrypoint.mjs" },
          ],
        });
        yield* h.refresh();
        const endpoint = "http://127.0.0.1:43126/mcp";
        const threadId = ThreadId.make("thread-antigravity-process-environment");
        yield* (yield* McpProviderSessions.McpProviderSessions).set({
          environmentId: EnvironmentId.make("environment-antigravity-process-environment"),
          threadId,
          providerSessionId: "mcp-session-antigravity-process-environment",
          providerInstanceId: h.instance.instanceId,
          endpoint,
          authorizationHeader: "Bearer antigravity-thread-token",
          browserToolsAvailable: false,
        });
        // Running from source, the fallback entrypoint is this process's script.
        const entrypoint = h.path.resolve(process.argv[1]!);
        yield* Effect.scoped(
          Effect.gen(function* () {
            const workspace = yield* h.fs.makeTempDirectoryScoped({
              prefix: "noli-ag-environment-",
            });
            const runtimePolicy = ProviderAdapter.ProviderAdapterRuntimePolicy.make({
              runtimeMode: "approval-required",
              interactionMode: "default",
              cwd: workspace,
            });
            const modelSelection = { instanceId: h.instance.instanceId, model: "gemini-test-low" };
            const session = yield* h.instance.orchestrationAdapter.openSession({
              threadId,
              providerSessionId: ProviderSessionId.make(
                "provider-session-antigravity-process-environment",
              ),
              modelSelection,
              runtimePolicy,
            });
            yield* session.ensureThread({ threadId, modelSelection, runtimePolicy });
          }),
        );

        // Gemini Enterprise can strip the native MCP servers, and the documented `acp-mcp-call`
        // fallback reads these from the shell.
        const agentLaunches = h.launches.filter(
          (launch) => launch.command === h.first.executablePath,
        );
        expect(agentLaunches).toHaveLength(2);
        expect(agentLaunches[1]?.environment).toMatchObject({
          NOLI_THREAD_ID: threadId,
          NOLI_ACP_MCP_ENDPOINT: endpoint,
          NOLI_ACP_MCP_AUTHORIZATION: "Bearer antigravity-thread-token",
          NOLI_ACP_MCP_NODE: process.execPath,
          NOLI_ACP_MCP_ENTRYPOINT: entrypoint,
        });
        // Model refresh and sign-in launches are not part of a thread.
        expect(agentLaunches[0]?.environment).toMatchObject({
          NOLI_THREAD_ID: "thread-antigravity-ambient",
          NOLI_ACP_MCP_ENDPOINT: "http://127.0.0.1:9/ambient",
          NOLI_ACP_MCP_AUTHORIZATION: "Bearer ambient-token",
          NOLI_ACP_MCP_NODE: "/ambient/node",
          NOLI_ACP_MCP_ENTRYPOINT: "/ambient/entrypoint.mjs",
        });
        yield* h.assertClosed;
      }),
  );

  const openThreadSession = Effect.fn("openThreadSession")(function* (
    h: { readonly instance: ProviderInstance; readonly fs: FileSystem.FileSystem },
    name: string,
  ) {
    const threadId = ThreadId.make(`thread-antigravity-${name}`);
    const modelSelection = { instanceId: h.instance.instanceId, model: "gemini-test-low" };
    const runtimePolicy = ProviderAdapter.ProviderAdapterRuntimePolicy.make({
      runtimeMode: "approval-required",
      interactionMode: "default",
      cwd: yield* h.fs.makeTempDirectoryScoped({ prefix: `noli-ag-${name}-` }),
    });
    const session = yield* h.instance.orchestrationAdapter.openSession({
      threadId,
      providerSessionId: ProviderSessionId.make(`provider-session-antigravity-${name}`),
      modelSelection,
      runtimePolicy,
    });
    yield* session.ensureThread({ threadId, modelSelection, runtimePolicy });
  });

  it.effect.skipIf(windowsHost)(
    "refuses to start without an active release and names the offered version",
    () =>
      Effect.gen(function* () {
        const h = yield* makeHarness({ offeredVersion: "1.5.29" });
        h.controls.notInstalled = true;
        const message =
          "Antigravity is not installed. Install it in Settings → About → Tools. Version 1.5.29 is available.";
        const error = yield* Effect.scoped(openThreadSession(h, "not-installed")).pipe(Effect.flip);
        expect(knownProviderFailureMessage(error)).toBe(message);
        expect((yield* h.refresh().pipe(Effect.flip)).detail).toBe(message);
        yield* h.instance.snapshot.refresh;
        const snapshot = yield* h.instance.snapshot.getSnapshot;
        expect(snapshot.installed).toBe(false);
        expect(snapshot.message).toBe(message);
        expect(snapshot.setup?.canInstall).toBe(true);
        expect(h.acquisitions).toEqual([]);
        expect(h.launches.filter((launch) => launch.agent)).toEqual([]);
      }),
  );

  it.effect.skipIf(windowsHost)("holds the release a session runs for the session's life", () =>
    Effect.gen(function* () {
      const h = yield* makeHarness();
      yield* Effect.scoped(
        Effect.gen(function* () {
          yield* openThreadSession(h, "lease");
          expect(h.acquisitions).toEqual([h.first.version]);
          // An update that lands while the session runs must not remove the files it runs.
          h.controls.selected = h.second;
          expect(h.releases).toEqual([]);
        }),
      );
      expect(h.releases).toEqual([h.first.version]);
      expect(h.launches.filter((launch) => launch.agent).map((launch) => launch.command)).toEqual([
        h.first.executablePath,
      ]);
      yield* h.assertClosed;
    }),
  );

  // 1.4.5 and 1.5.0 are withdrawn: 1.5.0 offers Claude and GPT only to allowlisted editors such as
  // Zed, so the manifest rates both broken.
  for (const [releaseVersion, message] of [
    [
      "1.4.5",
      "Antigravity 1.4.5 does not work with this Noli release. Update it in Settings → About → Tools to >=1.5.22 <2, then retry.",
    ],
    [
      "1.5.0",
      "Antigravity 1.5.0 does not work with this Noli release. Update it in Settings → About → Tools to >=1.5.22 <2, then retry.",
    ],
  ] as const) {
    it.effect.skipIf(windowsHost)(`never launches an installed release at ${releaseVersion}`, () =>
      Effect.gen(function* () {
        const h = yield* makeHarness();
        const old = yield* h.makeExecutable("runtime old", { agentVersion: releaseVersion });
        h.controls.selected = { ...old, version: releaseVersion };
        const error = yield* Effect.scoped(openThreadSession(h, "withdrawn")).pipe(Effect.flip);
        expect(knownProviderFailureMessage(error)).toBe(message);
        expect((yield* h.refresh().pipe(Effect.flip)).detail).toBe(message);
        expect(h.launches.filter((launch) => launch.agent)).toEqual([]);
        expect(yield* h.readRequests).toEqual([]);
        // The lease taken for the refused start is given back.
        expect(h.releases).toEqual(h.acquisitions);
      }),
    );
  }

  it.effect.skipIf(windowsHost)(
    "refuses at the handshake a runtime that reports a withdrawn version",
    () =>
      Effect.gen(function* () {
        const h = yield* makeHarness();
        // The release record says 1.5.22; the executable answers as 1.4.5.
        const old = yield* h.makeExecutable("runtime relabelled", { agentVersion: "1.4.5" });
        h.controls.selected = { ...old, version: "1.5.22" };
        const message =
          "Antigravity 1.4.5 does not work with this Noli release. Update it in Settings → About → Tools to >=1.5.22 <2, then retry.";
        const error = yield* Effect.scoped(openThreadSession(h, "relabelled")).pipe(Effect.flip);
        expect(knownProviderFailureMessage(error)).toBe(message);
        expect((yield* h.refresh().pipe(Effect.flip)).detail).toBe(message);
        const methods = (yield* h.readRequests).map((request) => request.method);
        expect(methods).toContain("initialize");
        expect(methods).not.toContain("session/new");
        yield* h.assertClosed;
      }),
  );

  it.effect.skipIf(windowsHost)(
    "closes refresh processes and clears account metadata when Google sign-in is required",
    () =>
      Effect.gen(function* () {
        const h = yield* makeHarness();
        yield* h.refresh();
        h.controls.selected = h.signedOut;
        const error = yield* h.refresh().pipe(Effect.flip);
        expect(error.detail).toContain("Sign in to Antigravity");
        const snapshot = yield* h.instance.snapshot.getSnapshot;
        expect(snapshot.auth.status).toBe("unauthenticated");
        expect(snapshot.models).toEqual([]);
        expect(snapshot.slashCommands).toEqual([]);
        expect(snapshot.supportsTextGeneration).toBe(false);
        expect(h.acquisitions).toHaveLength(2);
        expect(h.releases).toEqual([h.first.version, h.signedOut.version]);
        yield* h.assertClosed;
      }),
  );

  it.effect.skipIf(windowsHost)("keeps the previous catalog when executable resolution fails", () =>
    Effect.gen(function* () {
      const h = yield* makeHarness();
      yield* h.refresh();
      const before = yield* h.instance.snapshot.getSnapshot;
      h.controls.failResolution = true;
      const error = yield* h.refresh().pipe(Effect.flip);
      expect(error.detail).toBe("Fixture resolution failed.");
      const after = yield* h.instance.snapshot.getSnapshot;
      expect(after.models).toEqual(before.models);
      expect(after.auth).toEqual(before.auth);
      expect(h.acquisitions).toEqual([h.first.version]);
      expect(h.releases).toEqual([h.first.version]);
      yield* h.assertClosed;
    }),
  );

  it.effect.skipIf(windowsHost)(
    "never copies unrecognized agent error details into the refresh error",
    () =>
      Effect.gen(function* () {
        const h = yield* makeHarness();
        yield* h.refresh();
        const before = yield* h.instance.snapshot.getSnapshot;
        const generic =
          "Could not refresh Antigravity models. The previous model list is unchanged.";
        const secret = "https://accounts.example.test/o/oauth2?code=sk-secret-123";
        h.controls.selected = yield* h.makeExecutable("runtime socks with extra", {
          newSessionErrorData: {
            details: `Traceback (most recent call last):\n  proxy ${secret}\npython-socks is required to use a SOCKS proxy`,
          },
        });
        const known = yield* h.refresh().pipe(Effect.flip);
        expect(known.detail).toBe(
          `${generic} Antigravity reported: python-socks is required to use a SOCKS proxy`,
        );

        h.controls.selected = yield* h.makeExecutable("runtime unknown details", {
          newSessionErrorData: { details: `Token refresh failed for ${secret}` },
        });
        const error = yield* h.refresh().pipe(Effect.flip);
        expect(error.detail).toBe(generic);
        const after = yield* h.instance.snapshot.getSnapshot;
        expect(after.models).toEqual(before.models);
        expect(after.auth).toEqual(before.auth);
        expect(JSON.stringify(after)).not.toContain("sk-secret-123");
        yield* h.assertClosed;
      }),
  );

  it.effect.skipIf(windowsHost)(
    "removes runtime temp directories left by a previous server on create",
    () =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const config = yield* ServerConfig.ServerConfig;
        const instanceId = ProviderInstanceId.make("antigravity-orphan-sweep");
        const directories = yield* resolveAntigravityInstanceDirectories(
          config.stateDir,
          instanceId,
        );
        const legacyRoot = path.join(directories.profile, "antigravity-acp", "tmp");
        for (const root of [directories.runtimeTemp, legacyRoot]) {
          const orphan = path.join(root, "run-orphan", "_MEI123", "google3");
          yield* fs.makeDirectory(orphan, { recursive: true });
          yield* fs.writeFileString(path.join(orphan, "payload.bin"), "stale");
        }
        yield* AntigravityDriver.create({
          instanceId,
          displayName: "Sweep",
          environment: [],
          enabled: false,
          config: AntigravityDriver.defaultConfig(),
        }).pipe(
          Effect.provide(
            Layer.mock(AntigravityInstallation.AntigravityInstallation)({
              resolve: () => Effect.die("unused"),
              acquire: () => Effect.die("unused"),
            }),
          ),
          Effect.provideService(
            ManagedToolsStateRef,
            yield* SubscriptionRef.make<ManagedToolsState>({ automaticChecks: true, tools: [] }),
          ),
        );
        expect(yield* fs.exists(directories.runtimeTemp)).toBe(false);
        expect(yield* fs.exists(legacyRoot)).toBe(false);
      }),
  );

  it.effect.skipIf(windowsHost)(
    "discovers thinking levels when the default model has no effort selector",
    () =>
      Effect.gen(function* () {
        const h = yield* makeHarness({
          environment: [
            { name: "NOLI_ACP_ANTIGRAVITY_THOUGHT_LEVEL", value: "1" },
            { name: "NOLI_ACP_ANTIGRAVITY_DEFAULT_WITHOUT_THOUGHT_LEVEL", value: "1" },
          ],
        });
        yield* h.refresh();

        const { models } = yield* h.instance.snapshot.getSnapshot;
        expect(models.find((model) => model.slug === "gemini-test-low")).toMatchObject({
          isDefault: true,
          aliases: [ANTIGRAVITY_DEFAULT_MODEL],
          capabilities: { optionDescriptors: [] },
        });
        expect(models.find((model) => model.slug === "gemini-test-high")).toMatchObject({
          capabilities: {
            optionDescriptors: [
              {
                id: "thought_level",
                currentValue: "medium",
                options: [{ id: "auto" }, { id: "low" }, { id: "medium" }, { id: "high" }],
              },
            ],
          },
        });
        expect(
          (yield* h.readRequests)
            .filter((request) => request.method === "session/set_config_option")
            .map((request) => [request.params?.configId, request.params?.value]),
        ).toEqual([
          ["model", "gemini-test-high"],
          ["model", "gemini-test-low"],
        ]);
        yield* h.assertClosed;
      }),
  );

  it.effect.skipIf(windowsHost)(
    "shows and requests the listed family of a runtime 1.3 manifest default for the default alias",
    () =>
      Effect.gen(function* () {
        // The mock agent starts on `gemini-test-low` and also lists `gemini-test-high`.
        const h = yield* makeHarness({ defaultChatModel: "gemini-test-high-high" });
        yield* h.refresh();
        const snapshot = yield* h.instance.snapshot.getSnapshot;
        expect(
          snapshot.models
            .filter((model) => model.isDefault || model.aliases !== undefined)
            .map((model) => [model.slug, model.aliases]),
        ).toEqual([["gemini-test-high", [ANTIGRAVITY_DEFAULT_MODEL]]]);

        const threadId = ThreadId.make("thread-antigravity-default-alias");
        const modelSelection = {
          instanceId: h.instance.instanceId,
          model: ANTIGRAVITY_DEFAULT_MODEL,
        };
        const runtimePolicy = ProviderAdapter.ProviderAdapterRuntimePolicy.make({
          runtimeMode: "approval-required",
          interactionMode: "default",
          cwd: yield* h.fs.makeTempDirectoryScoped({ prefix: "noli-ag-default-" }),
        });
        const refreshRequestCount = (yield* h.readRequests).length;
        const session = yield* h.instance.orchestrationAdapter.openSession({
          threadId,
          providerSessionId: ProviderSessionId.make("provider-session-default-alias"),
          modelSelection,
          runtimePolicy,
        });
        yield* session.ensureThread({ threadId, modelSelection, runtimePolicy });
        const requests = yield* h.readRequests;
        const modelRequests = (from: number, to?: number) =>
          requests
            .slice(from, to)
            .filter(
              (request) =>
                request.method === "session/set_config_option" &&
                request.params?.configId === "model",
            )
            .map((request) => request.params?.value);
        // The refresh probe returns to the model the agent started on.
        expect(modelRequests(0, refreshRequestCount)).toEqual([
          "gemini-test-high",
          "gemini-test-low",
        ]);
        expect(modelRequests(refreshRequestCount)).toEqual(["gemini-test-high"]);
      }),
  );

  it.effect.skipIf(windowsHost)(
    "keeps catalog default thinking levels when a chat session selects another level",
    () =>
      Effect.gen(function* () {
        const h = yield* makeHarness({
          environment: [
            { name: "NOLI_ACP_ANTIGRAVITY_THOUGHT_LEVEL", value: "1" },
            { name: "NOLI_ACP_RESUME_THOUGHT_LEVEL", value: "xhigh" },
          ],
        });
        yield* h.refresh();
        const levelOf = (snapshot: ServerProvider, slug: string) => {
          const option = snapshot.models
            .find((model) => model.slug === slug)
            ?.capabilities?.optionDescriptors?.find(
              (descriptor) => descriptor.id === "thought_level",
            );
          return option?.type === "select" ? option.currentValue : undefined;
        };

        const refreshed = yield* h.instance.snapshot.getSnapshot;
        expect(levelOf(refreshed, "gemini-test-low")).toBe("high");
        expect(levelOf(refreshed, "gemini-test-high")).toBe("medium");

        const threadId = ThreadId.make("thread-antigravity-thought-level");
        const xhighSelection = {
          instanceId: h.instance.instanceId,
          model: "gemini-test-low",
          options: [{ id: "thought_level", value: "xhigh" }],
        };
        const nativeSessionId = yield* Effect.scoped(
          Effect.gen(function* () {
            const workspace = yield* h.fs.makeTempDirectoryScoped({ prefix: "noli-ag-thought-" });
            const runtimePolicy = ProviderAdapter.ProviderAdapterRuntimePolicy.make({
              runtimeMode: "approval-required",
              interactionMode: "default",
              cwd: workspace,
            });
            const session = yield* h.instance.orchestrationAdapter.openSession({
              threadId,
              providerSessionId: ProviderSessionId.make(
                "provider-session-antigravity-thought-level",
              ),
              modelSelection: xhighSelection,
              runtimePolicy,
            });
            const providerThread = yield* session.ensureThread({
              threadId,
              modelSelection: xhighSelection,
              runtimePolicy,
            });
            const now = yield* DateTime.now;
            yield* session.startTurn({
              appThread: {
                createdBy: "user",
                creationSource: "web",
                id: threadId,
                projectId: ProjectId.make("project-antigravity-thought-level"),
                title: "Antigravity thought level",
                providerInstanceId: h.instance.instanceId,
                modelSelection: xhighSelection,
                runtimeMode: "approval-required",
                interactionMode: "default",
                branch: null,
                worktreePath: null,
                activeProviderThreadId: providerThread.id,
                lineage: {
                  parentThreadId: null,
                  relationshipToParent: null,
                  rootThreadId: threadId,
                },
                forkedFrom: null,
                createdAt: now,
                updatedAt: now,
                archivedAt: null,
                settledOverride: null,
                settledAt: null,
                lastVisitedAt: null,
                deletedAt: null,
              },
              threadId,
              runId: RunId.make("run-antigravity-thought-level"),
              runOrdinal: 1,
              providerTurnOrdinal: 1,
              attemptId: RunAttemptId.make("attempt-antigravity-thought-level"),
              rootNodeId: NodeId.make("node-antigravity-thought-level"),
              providerThread,
              message: {
                createdBy: "user",
                creationSource: "web",
                messageId: MessageId.make("message-antigravity-thought-level"),
                text: "Say ok.",
                attachments: [],
              },
              modelSelection: xhighSelection,
              runtimePolicy,
            });
            yield* session.events.pipe(
              Stream.takeUntil((event) => event.type === "turn.terminal"),
              Stream.runDrain,
            );
            const nativeId = providerThread.nativeThreadRef?.nativeId;
            if (!nativeId) {
              return yield* Effect.die("Expected Antigravity session to have a native thread id");
            }
            return nativeId;
          }),
        );

        const afterLiveSession = yield* h.instance.snapshot.getSnapshot;
        expect(levelOf(afterLiveSession, "gemini-test-low")).toBe("high");
        expect(levelOf(afterLiveSession, "gemini-test-high")).toBe("medium");
        expect(
          afterLiveSession.models.find((model) => model.slug === "gemini-test-low")?.isDefault,
        ).toBe(true);
        expect(
          (yield* h.readRequests)
            .filter(
              (request) =>
                request.method === "session/set_config_option" &&
                request.params?.configId === "thought_level",
            )
            .map((request) => request.params?.value),
        ).toEqual(["xhigh"]);

        // Resuming a session whose saved level is xhigh must also keep the catalog default.
        yield* Effect.scoped(
          Effect.gen(function* () {
            const workspace = yield* h.fs.makeTempDirectoryScoped({
              prefix: "noli-ag-thought-resume-",
            });
            const runtimePolicy = ProviderAdapter.ProviderAdapterRuntimePolicy.make({
              runtimeMode: "approval-required",
              interactionMode: "default",
              cwd: workspace,
            });
            const resumed = yield* h.instance.orchestrationAdapter.openSession({
              threadId,
              providerSessionId: ProviderSessionId.make(
                "provider-session-antigravity-thought-level-resumed",
              ),
              modelSelection: xhighSelection,
              runtimePolicy,
              initialNativeThreadId: nativeSessionId,
            });
            yield* resumed.ensureThread({
              threadId,
              modelSelection: xhighSelection,
              runtimePolicy,
            });
          }),
        );
        expect(levelOf(yield* h.instance.snapshot.getSnapshot, "gemini-test-low")).toBe("high");
        yield* h.assertClosed;
      }),
  );

  const usageLimitsMatching = Effect.fn("usageLimitsMatching")(function* (
    h: {
      readonly instance: {
        readonly snapshot: {
          readonly getSnapshot: Effect.Effect<ServerProvider>;
          readonly streamChanges: Stream.Stream<ServerProvider>;
        };
      };
    },
    matches: (limits: NonNullable<ServerProvider["usageLimits"]>) => boolean = () => true,
  ) {
    const published = (snapshot: ServerProvider) =>
      snapshot.usageLimits !== undefined && matches(snapshot.usageLimits);
    // Subscribe before reading so a publish between the two is not missed.
    const pull = yield* Stream.toPull(
      h.instance.snapshot.streamChanges.pipe(Stream.filter(published)),
    );
    const current = yield* h.instance.snapshot.getSnapshot;
    if (published(current)) return current;
    const [next] = yield* pull;
    if (!next) return yield* Effect.die("Antigravity did not publish usage limits.");
    return next;
  });

  it.effect.skipIf(windowsHost)("does not run agy usage when usage access is denied", () =>
    Effect.gen(function* () {
      const h = yield* makeHarness({
        usageAccess: Effect.succeed(false),
        signedIn: true,
        usageVersion: "1.5.22",
      });
      const snapshot = yield* usageLimitsMatching(h);
      expect(snapshot.usageLimits?.needsUsageAccess).toBe(true);
      expect(snapshot.auth.email).toBeUndefined();
      expect(h.launches.filter((launch) => launch.args.includes("usage"))).toEqual([]);
      yield* h.assertClosed;
    }),
  );

  it.effect.skipIf(windowsHost)("keeps API-key limits unsupported without asking for access", () =>
    Effect.gen(function* () {
      const h = yield* makeHarness({
        config: { authMethod: "gemini-api-key", apiKey: "test-key" },
        usageAccess: Effect.succeed(false),
        signedIn: true,
        usageVersion: "1.5.22",
      });
      const snapshot = yield* usageLimitsMatching(h);
      expect(snapshot.usageLimits?.unavailable?.reason).toBe("unsupported");
      expect(snapshot.usageLimits?.needsUsageAccess).toBeUndefined();
      expect(snapshot.auth.email).toBeUndefined();
      expect(h.launches.filter((launch) => launch.args.includes("usage"))).toEqual([]);
      yield* h.assertClosed;
    }),
  );

  it.effect.skipIf(windowsHost)("stops reading usage as soon as usage access is denied", () =>
    Effect.gen(function* () {
      let allowed = true;
      const h = yield* makeHarness({
        usageAccess: Effect.sync(() => allowed),
        signedIn: true,
        usageVersion: "1.5.22",
        usageStdout: JSON.stringify({
          status: "SUCCESS",
          command: {
            name: "usage",
            data: {
              groups: [
                {
                  name: "Gemini Models",
                  buckets: [{ id: "gemini-weekly", window: "weekly", remaining_fraction: 0.5 }],
                },
              ],
            },
          },
        }),
      });
      const usageArgs = () =>
        h.launches
          .filter((launch) => launch.args.includes("usage"))
          .map((launch) => launch.args.slice(-2));
      const before = yield* usageLimitsMatching(h);
      expect(before.usageLimits?.windows.map((window) => window.id)).toEqual(["gemini-weekly"]);
      expect(before.auth.email).toBe("person@example.com");
      expect(usageArgs()).toEqual([["usage", "--json"]]);

      allowed = false;
      // A failed health check cannot publish limits, so it must not be what clears them.
      h.controls.failResolution = true;
      // What the registry runs when the permission changes; the clock stays inside the throttle.
      yield* h.instance.snapshot.refreshUsage!({ fresh: true });
      const after = yield* usageLimitsMatching(h, (limits) => limits.needsUsageAccess === true);
      expect(after.usageLimits?.windows).toEqual([]);
      // The address comes from the sign-in's own token file, which usage access does not gate.
      expect(after.auth.email).toBe("person@example.com");
      expect(usageArgs()).toEqual([["usage", "--json"]]);
      yield* h.assertClosed;
    }),
  );

  it.effect.skipIf(windowsHost)(
    "runs agy usage for a fleet account only as its reader, and a reading coming back runs nothing",
    () =>
      Effect.gen(function* () {
        const role = yield* Ref.make<ProviderHost.FleetUsageRole>("follow");
        const requests = yield* Ref.make(0);
        const published = yield* Queue.unbounded<ServerProviderUsageLimits>();
        const attempts = yield* Queue.unbounded<string>();
        const followed = yield* PubSub.unbounded<ProviderHost.FleetFollowedReading>();
        const demands = yield* PubSub.unbounded<boolean>();
        const firstAsk = yield* Deferred.make<void>();
        const h = yield* makeHarness({
          usageAccess: Effect.succeed(true),
          signedIn: true,
          usageVersion: "1.5.22",
          usageStdout: JSON.stringify({
            status: "SUCCESS",
            command: {
              name: "usage",
              data: {
                groups: [
                  {
                    name: "Gemini Models",
                    buckets: [{ id: "gemini-weekly", window: "weekly", remaining_fraction: 0.5 }],
                  },
                ],
              },
            },
          }),
          fleetUsage: {
            role: () => Ref.get(role),
            begin: () => Effect.succeed({ answered: {}, urgent: false }),
            publish: (_instanceId, reading) =>
              Queue.offer(published, reading.limits).pipe(Effect.asVoid),
            attempt: (_instanceId, status) => Queue.offer(attempts, status).pipe(Effect.asVoid),
            request: () =>
              Ref.update(requests, (count) => count + 1).pipe(
                Effect.andThen(Deferred.succeed(firstAsk, undefined)),
                Effect.as(undefined),
              ),
            followed: () => Stream.fromPubSub(followed),
            demands: () => Stream.fromPubSub(demands),
          },
        });
        const usageRuns = () => h.launches.filter((launch) => launch.args.includes("usage")).length;
        // A follower asks the reader instead of reading, and shows the reading it receives
        // without asking again.
        yield* Deferred.await(firstAsk);
        const asked = yield* Ref.get(requests);
        expect(asked).toBeGreaterThan(0);
        const weekly = {
          checkedAt: DateTime.formatIso(yield* DateTime.now),
          windows: [
            { id: "gemini-weekly", kind: "weekly" as const, label: "Weekly", usedPercent: 50 },
          ],
        };
        yield* PubSub.publish(followed, { limits: weekly });
        const shown = yield* usageLimitsMatching(h, (limits) => limits.windows.length > 0);
        expect(shown.usageLimits?.windows.map((window) => window.id)).toEqual(["gemini-weekly"]);
        expect(yield* Ref.get(requests)).toBe(asked);
        expect(usageRuns()).toBe(0);

        // As the reader, demand runs agy usage once; within the interval its reading answers.
        yield* Ref.set(role, "read");
        yield* PubSub.publish(demands, false);
        const shared = yield* Queue.take(published);
        expect(shared.windows.map((window) => window.id)).toEqual(["gemini-weekly"]);
        expect(usageRuns()).toBe(1);
        yield* PubSub.publish(followed, { limits: shared });
        yield* PubSub.publish(demands, false);
        expect(yield* Queue.take(published)).toEqual(shared);
        expect(usageRuns()).toBe(1);
        // Urgent demand, such as a quota check, always reads: never a reading from before it.
        yield* PubSub.publish(demands, true);
        yield* Queue.take(published);
        expect(usageRuns()).toBe(2);
        // A read that cannot run lets another machine take over: the old reading answers nothing.
        h.controls.failResolution = true;
        yield* PubSub.publish(demands, true);
        expect(yield* Queue.take(attempts)).toBe("incapable");
        yield* PubSub.publish(demands, false);
        expect(yield* Queue.take(attempts)).toBe("incapable");
        expect(yield* Queue.size(published)).toBe(0);
        // A read that could run after the capability check said no still answers the fleet.
        let acquires = 0;
        h.controls.beforeAcquire = Effect.sync(() => {
          acquires += 1;
          if (acquires === 2) h.controls.failResolution = false;
        });
        yield* PubSub.publish(demands, true);
        const outcome = yield* Effect.raceFirst(
          Queue.take(published).pipe(
            Effect.map((limits) => limits.windows.map((window) => window.id)),
          ),
          Queue.take(attempts),
        );
        expect(outcome).toEqual(["gemini-weekly"]);
        expect(usageRuns()).toBe(3);
        h.controls.beforeAcquire = Effect.void;
        h.controls.failResolution = false;
        yield* h.assertClosed;
      }),
  );

  it.effect.skipIf(windowsHost)(
    "a fleet account's reader whose agy cannot read says so instead of answering for the account",
    () =>
      Effect.gen(function* () {
        const attempts = yield* Queue.unbounded<string>();
        const published = yield* Queue.unbounded<ServerProviderUsageLimits>();
        // Version 1.5.22 passes the version check; this stub still rejects the `usage` command.
        const h = yield* makeHarness({
          usageAccess: Effect.succeed(true),
          signedIn: true,
          usageVersion: "1.5.22",
          fleetUsage: {
            role: () => Effect.succeed("read"),
            begin: () => Effect.succeed({ answered: {}, urgent: false }),
            publish: (_instanceId, reading) =>
              Queue.offer(published, reading.limits).pipe(Effect.asVoid),
            attempt: (_instanceId, status) => Queue.offer(attempts, status).pipe(Effect.asVoid),
            request: () => Effect.undefined,
            followed: () => Stream.never,
            demands: () => Stream.never,
          },
        });
        // Another machine with a working agy may read instead, so this is not the account's answer.
        expect(yield* Queue.take(attempts)).toBe("incapable");
        expect(yield* Queue.size(published)).toBe(0);
        yield* h.assertClosed;
      }),
  );

  it.effect.skipIf(windowsHost)(
    "launches an API-key account with the key from its vault entry, never from settings",
    () =>
      Effect.gen(function* () {
        const accountId = AccountId.make("6f1c2d3e-4a5b-4c6d-8e9f-0a1b2c3d4e5f");
        const secrets = yield* ServerSecretStore.ServerSecretStore;
        yield* secrets.set(
          `account:${accountId}:antigravity-api-key`,
          new TextEncoder().encode("vault-key"),
        );
        // What the account projection sets: the API-key method and no key.
        const h = yield* makeHarness({
          instanceId: accountInstanceId(accountId),
          config: { authMethod: "gemini-api-key" },
        });
        // The mock agent's answer does not matter: the launch is what carries the key.
        yield* h.refresh().pipe(Effect.ignore);
        const agentLaunches = h.launches.filter((launch) => launch.agent);
        expect(agentLaunches.length).toBeGreaterThan(0);
        for (const launch of agentLaunches) {
          expect(launch.geminiApiKey).toBe("vault-key");
          expect(launch.credentialKeys).toEqual(["GEMINI_API_KEY"]);
        }
        yield* h.assertClosed;
      }),
  );

  it.effect.skipIf(windowsHost)(
    "launches a Google account from its vault sign-in without the refresh token",
    () =>
      Effect.gen(function* () {
        const accountId = AccountId.make("7b2c3d4e-5a6b-4c7d-8e9f-0a1b2c3d4e5f");
        const instanceId = accountInstanceId(accountId);
        const secrets = yield* ServerSecretStore.ServerSecretStore;
        const config = yield* ServerConfig.ServerConfig;
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const tokenFile = (accessToken: string) => ({
          token: {
            access_token: accessToken,
            refresh_token: "vault-refresh",
            expiry: "2099-01-01T00:00:00Z",
          },
          id_token_email: "person@example.com",
        });
        const saveSignIn = (accessToken: string) =>
          secrets.set(
            `account:${accountId}:antigravity`,
            new TextEncoder().encode(
              JSON.stringify({ format: "antigravity", data: tokenFile(accessToken) }),
            ),
          );
        yield* saveSignIn("vault-access-1");
        // A profile from before access-only launch: the client's sign-in copy is still there.
        const { profile } = yield* resolveAntigravityInstanceDirectories(
          config.stateDir,
          instanceId,
        );
        const homeToken = path.join(
          profile,
          "home",
          ".gemini",
          "antigravity-cli",
          "antigravity-oauth-token",
        );
        yield* fs.makeDirectory(path.dirname(homeToken), { recursive: true });
        yield* fs.writeFileString(homeToken, JSON.stringify(tokenFile("vault-access-1")));
        const h = yield* makeHarness({ instanceId, signedIn: true });
        const launchToken = path.join(profile, "antigravity-acp", "antigravity-oauth-token");
        const { refresh_token: _refreshToken, ...accessOnly } = tokenFile("vault-access-1").token;

        expect(yield* fs.exists(homeToken)).toBe(false);
        expect(JSON.parse(yield* fs.readFileString(launchToken))).toEqual({
          ...tokenFile("vault-access-1"),
          token: accessOnly,
        });

        yield* Effect.scoped(
          Effect.gen(function* () {
            const workspace = yield* fs.makeTempDirectoryScoped({ prefix: "noli-ag-vault-" });
            const session = yield* h.instance.orchestrationAdapter.openSession({
              threadId: ThreadId.make("thread-antigravity-vault"),
              providerSessionId: ProviderSessionId.make("provider-session-antigravity-vault"),
              modelSelection: { instanceId, model: "gemini-test-low" },
              runtimePolicy: ProviderAdapter.ProviderAdapterRuntimePolicy.make({
                runtimeMode: "full-access",
                interactionMode: "default",
                cwd: workspace,
              }),
            });
            const credentialChanged =
              session.credentialChanged ?? Effect.die("The session does not watch its sign-in.");
            expect(yield* credentialChanged).toBe(false);
            // A renewal lands in the vault: the session asks to be reopened between turns.
            yield* saveSignIn("vault-access-2");
            expect(yield* credentialChanged).toBe(true);
          }),
        );

        // The next launch carries the renewed access token, still without the refresh token.
        yield* h.refresh();
        const relaunched = yield* fs.readFileString(launchToken);
        expect(relaunched).toContain("vault-access-2");
        expect(relaunched).not.toContain("refresh_token");
        yield* h.assertClosed;
      }),
  );

  it.effect.skipIf(windowsHost)(
    "reads a fleet account's limits with the sign-in its vault holds now, not the one it launched with",
    () =>
      Effect.gen(function* () {
        const accountId = AccountId.make("3c8d9e0f-1a2b-4c3d-9e4f-5a6b7c8d9e0f");
        const instanceId = accountInstanceId(accountId);
        const secrets = yield* ServerSecretStore.ServerSecretStore;
        const config = yield* ServerConfig.ServerConfig;
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const vaultKey = `account:${accountId}:antigravity`;
        // The first sign-in has expired; the renewal holds the only token Google still accepts.
        const saveSignIn = (accessToken: string, expiry: string) =>
          secrets.set(
            vaultKey,
            new TextEncoder().encode(
              JSON.stringify({
                format: "antigravity",
                data: {
                  token: { access_token: accessToken, refresh_token: "vault-refresh", expiry },
                  id_token_email: "person@example.com",
                },
              }),
            ),
          );
        yield* saveSignIn("access-1", "2000-01-01T00:00:00Z");
        const role = yield* Ref.make<ProviderHost.FleetUsageRole>("follow");
        const firstAsk = yield* Deferred.make<void>();
        const demands = yield* Queue.unbounded<boolean>();
        const outcomes = yield* Queue.unbounded<
          | { readonly _tag: "published"; readonly limits: ServerProviderUsageLimits }
          | { readonly _tag: "attempt"; readonly status: string }
        >();
        const h = yield* makeHarness({
          instanceId,
          usageVersion: "1.5.22",
          usageAcceptsToken: "access-2",
          usageStdout: JSON.stringify({
            status: "SUCCESS",
            command: {
              name: "usage",
              data: {
                groups: [
                  {
                    name: "Gemini Models",
                    buckets: [{ id: "gemini-weekly", window: "weekly", remaining_fraction: 0.5 }],
                  },
                ],
              },
            },
          }),
          fleetUsage: {
            role: () => Ref.get(role),
            begin: () => Effect.succeed({ answered: {}, urgent: false }),
            publish: (_instanceId, reading) =>
              Queue.offer(outcomes, { _tag: "published", limits: reading.limits }).pipe(
                Effect.asVoid,
              ),
            attempt: (_instanceId, status) =>
              Queue.offer(outcomes, { _tag: "attempt", status }).pipe(Effect.asVoid),
            request: () => Deferred.succeed(firstAsk, undefined).pipe(Effect.as(undefined)),
            followed: () => Stream.never,
            demands: () => Stream.fromQueue(demands),
          },
        });
        const usageRuns = () => h.launches.filter((launch) => launch.args.includes("usage")).length;
        const { profile } = yield* resolveAntigravityInstanceDirectories(
          config.stateDir,
          instanceId,
        );
        const launchToken = path.join(profile, "antigravity-acp", "antigravity-oauth-token");
        const usageToken = path.join(
          profile,
          "usage-home",
          ".gemini",
          "antigravity-cli",
          "antigravity-oauth-token",
        );
        // The start-up read goes to the reader as a follower; this machine reads from here on.
        yield* Deferred.await(firstAsk);
        yield* Ref.set(role, "read");

        yield* Queue.offer(demands, true);
        expect(yield* Queue.take(outcomes)).toEqual({ _tag: "attempt", status: "needs_sign_in" });
        expect(usageRuns()).toBe(1);

        // Renewed on this machine: only the vault changes, with no fleet install or session.
        yield* saveSignIn("access-2", "2099-01-01T00:00:00Z");
        expect(yield* fs.readFileString(launchToken)).toContain('"access-1"');
        yield* Queue.offer(demands, true);
        const renewed = yield* Queue.take(outcomes);
        expect(renewed._tag).toBe("published");
        if (renewed._tag === "published") {
          expect(renewed.limits.unavailable).toBeUndefined();
          expect(renewed.limits.windows.map((window) => window.id)).toEqual(["gemini-weekly"]);
        }
        expect(usageRuns()).toBe(2);
        // The read used its own copy, which holds no refresh token and does not outlive it.
        expect(yield* fs.exists(usageToken)).toBe(false);

        // Signed out: the launch token left behind is never read in its place.
        yield* secrets.remove(vaultKey);
        yield* Queue.offer(demands, true);
        expect(yield* Queue.take(outcomes)).toEqual({ _tag: "attempt", status: "needs_sign_in" });
        expect(usageRuns()).toBe(2);
        expect(yield* fs.exists(usageToken)).toBe(false);
        yield* h.assertClosed;
      }),
  );

  it.effect.skipIf(windowsHost)(
    "asks a Google account the vault holds no sign-in for to sign in, and drops agy's own token",
    () =>
      Effect.gen(function* () {
        // Gemini Enterprise signed in through agy's browser flow: a full token file, no vault entry.
        const accountId = AccountId.make("9d4e5f6a-7b8c-4d9e-8f0a-1b2c3d4e5f6a");
        const h = yield* makeHarness({ instanceId: accountInstanceId(accountId), signedIn: true });
        const launchToken = h.path.join(
          h.profileDirectory,
          "antigravity-acp",
          "antigravity-oauth-token",
        );
        expect(yield* h.fs.exists(launchToken)).toBe(false);
        const snapshot = yield* h.instance.snapshot.getSnapshot;
        expect(snapshot.auth.status).toBe("unauthenticated");
        expect(snapshot.message).toContain("Settings");
        yield* h.assertClosed;
      }),
  );
});
