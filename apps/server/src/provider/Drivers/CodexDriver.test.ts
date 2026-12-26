import * as CodexInstallation from "../CodexInstallation.ts";
import * as ServerSecretStore from "../../auth/ServerSecretStore.ts";
import * as ServerEnvironment from "../../environment/ServerEnvironment.ts";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import {
  AccountId,
  accountInstanceId,
  EnvironmentId,
  ProviderInstanceId,
  ProviderSessionId,
  ThreadId,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import type * as Cause from "effect/Cause";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Deferred from "effect/Deferred";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as PlatformError from "effect/PlatformError";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Sink from "effect/Sink";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { HttpClient } from "effect/http";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import * as BackgroundPolicy from "../../background/BackgroundPolicy.ts";
import * as ServerConfig from "../../config.ts";
import * as ServerSettings from "../../serverSettings.ts";
import * as ResetCreditCoordinator from "../resetCreditCoordinator.ts";
import * as McpProviderSessions from "@noli/provider-core/server/McpProviderSessions";
import * as ForgeAgentReach from "../ForgeAgentReach.ts";
import * as ProviderEventLoggers from "@noli/provider-core/server/ProviderEventLoggers";
import * as ModelManifest from "../ModelManifest.ts";
import { layerManagedToolsTest } from "../../managedTools/managedExecutable.testkit.ts";
import { codexAppServerArgs } from "../codexLaunchArgs.ts";
import { CodexDriver, CodexHomeParentWatcher } from "./CodexDriver.ts";
import { codexManagedShadowHome, codexManagedSharedHome } from "../managedHomes.ts";
import * as CodexAdapterSupport from "../../orchestration-v2/Adapters/CodexAdapterSupport.ts";
import * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as PortScanner from "../../preview/PortScanner.ts";
import * as ProviderCredentialStore from "../ProviderCredentialStore.ts";
import * as ProviderHostLive from "../ProviderHostLive.ts";

const layerDeps = ServerConfig.layerTest(process.cwd(), {
  prefix: "noli-codex-driver-maintenance-",
}).pipe(
  Layer.provideMerge(IdAllocator.layer),
  Layer.provideMerge(Layer.merge(McpProviderSessions.layer, ForgeAgentReach.layerNone)),
  Layer.provideMerge(PortScanner.layerTest),
  Layer.provideMerge(
    Layer.mock(CodexAdapterSupport.CodexAppServerClientFactory)({
      open: () => Effect.die("Maintenance resolution must not open a Codex session"),
    }),
  ),
  Layer.provideMerge(
    Layer.mock(CodexInstallation.CodexInstallation)({
      compatibility: () => Effect.undefined,
    }),
  ),
  Layer.provideMerge(layerManagedToolsTest()),
  // An empty vault: a ChatGPT instance with no sign-in launches signed out.
  Layer.provideMerge(
    Layer.mock(ServerSecretStore.ServerSecretStore)({ get: () => Effect.succeedNone }),
  ),
  Layer.provideMerge(
    Layer.succeed(ServerEnvironment.ServerEnvironmentIdentity, {
      getEnvironmentId: Effect.succeed(EnvironmentId.make("00000000-0000-4000-8000-000000000001")),
    }),
  ),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(ModelManifest.layerTest),
  Layer.provideMerge(ResetCreditCoordinator.layerTest),
  Layer.provideMerge(
    Layer.mock(BackgroundPolicy.BackgroundPolicy)({
      shouldRunScopeWork: () => Effect.succeed(false),
    }),
  ),
  Layer.provideMerge(
    Layer.succeed(
      ProviderEventLoggers.ProviderEventLoggers,
      ProviderEventLoggers.NoOpProviderEventLoggers,
    ),
  ),
  Layer.provideMerge(
    Layer.succeed(
      HttpClient.HttpClient,
      HttpClient.make(() => Effect.die("Disabled Codex must not make an HTTP request")),
    ),
  ),
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
);
const layerTest = ProviderHostLive.layerWithoutAccounts.pipe(Layer.provideMerge(layerDeps));

const windowsHost = HostProcess.Platform.defaultValue() === "win32";

const noSpawn = ChildProcessSpawner.make(() =>
  Effect.die("Disabled Codex must not spawn a process"),
);

// An adjust waits for the work its timers wake, so an event sent from a timer reaches the
// debounce within the same adjust, however many fibers the watch pipeline hands it through.
const fromTimer = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  effect.pipe(Effect.delay("1 millis"), Effect.forkChild);

const silentParentWatcher = (_path: string, ready: Deferred.Deferred<void>) =>
  Stream.unwrap(Deferred.succeed(ready, undefined).pipe(Effect.as(Stream.never)));

it.layer(layerTest)("CodexDriver", (it) => {
  it.effect("points a shadow home's bundled marketplace at the shadow CODEX_HOME", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const tempDir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-codex-driver-" });
      const instanceId = ProviderInstanceId.make("codex-shadow");
      const shadowHome = codexManagedShadowHome(path, stateDir, instanceId);
      const launches: Array<
        Parameters<CodexAdapterSupport.CodexAppServerClientFactoryShape["open"]>[0]
      > = [];
      const instance = yield* CodexDriver.create({
        instanceId,
        displayName: "Codex test",
        environment: [],
        enabled: false,
        config: {
          ...CodexDriver.defaultConfig(),
          launchArgs: "-c model_auto_compact_token_limit=250000",
        },
      }).pipe(
        Effect.provideService(
          CodexAdapterSupport.CodexAppServerClientFactory,
          CodexAdapterSupport.CodexAppServerClientFactory.of({
            open: (launch) =>
              Effect.sync(() => launches.push(launch)).pipe(
                Effect.andThen(Effect.die("The fixture stops after recording the launch")),
              ),
          }),
        ),
      );

      yield* instance.orchestrationAdapter
        .openSession({
          threadId: ThreadId.make("shadow-home-thread"),
          providerSessionId: ProviderSessionId.make("shadow-home-session"),
          modelSelection: { instanceId: instance.instanceId, model: "gpt-5.4" },
          runtimePolicy: ProviderAdapter.ProviderAdapterRuntimePolicy.make({
            runtimeMode: "full-access",
            interactionMode: "default",
            cwd: tempDir,
          }),
        })
        .pipe(Effect.scoped, Effect.exit);

      expect(launches).toHaveLength(1);
      const settings = launches[0]!.settings;
      expect(settings.homePath).toBe(shadowHome);
      const bundledSource = path.join(shadowHome, ".tmp", "bundled-marketplaces", "openai-bundled");
      expect(codexAppServerArgs(settings.launchArgs)).toEqual([
        "app-server",
        "-c",
        "thread_unload_delay_secs=0",
        // The managed release is updated by Noli, never by Codex itself, and stays quiet.
        "-c",
        "check_for_update_on_startup=false",
        "-c",
        "analytics.enabled=false",
        "-c",
        "feedback.enabled=false",
        "-c",
        'cli_auth_credentials_store="file"',
        "-c",
        `marketplaces.openai-bundled.source=${JSON.stringify(bundledSource)}`,
        "-c",
        "model_auto_compact_token_limit=250000",
      ]);
    }).pipe(Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, noSpawn), Effect.scoped),
  );

  it.effect("runs an API-key account on Codex's own API-key login in its shadow home", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const accountId = AccountId.make("0b7f3c2e-1d4a-4b5c-8d6e-7f8091a2b3c4");
      const instanceId = accountInstanceId(accountId);
      const vault = new Map([
        [`account:${accountId}:codex-api-key`, new TextEncoder().encode("sk-test-key")],
      ]);
      const layerVaultHost = Layer.fresh(ProviderHostLive.layerWithoutAccounts).pipe(
        Layer.provide(
          Layer.succeed(
            ServerSecretStore.ServerSecretStore,
            ServerSecretStore.ServerSecretStore.of({
              get: (key) => Effect.sync(() => Option.fromUndefinedOr(vault.get(key))),
              set: () => Effect.die("unused"),
              remove: () => Effect.die("unused"),
              create: () => Effect.die("unused"),
              getOrCreateRandom: () => Effect.die("unused"),
            }),
          ),
        ),
      );

      const instance = yield* CodexDriver.create({
        instanceId,
        displayName: "OpenAI key",
        environment: [],
        enabled: false,
        config: CodexDriver.defaultConfig(),
      }).pipe(Effect.provide(layerVaultHost));

      const authPath = path.join(codexManagedShadowHome(path, stateDir, instanceId), "auth.json");
      expect(JSON.parse(yield* fs.readFileString(authPath))).toEqual({
        auth_mode: "apikey",
        OPENAI_API_KEY: "sk-test-key",
      });
      expect((yield* fs.stat(authPath)).mode & 0o777).toBe(0o600);
      expect((yield* instance.snapshot.getSnapshot).setup?.canAuthenticate).toBe(false);
    }).pipe(Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, noSpawn), Effect.scoped),
  );

  it.effect("moves an old full auth.json into the vault and launches access-only", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const accountId = AccountId.make("5d4c3b2a-1f0e-4d9c-8b7a-6f5e4d3c2b1a");
      const instanceId = accountInstanceId(accountId);
      const vault = new Map<string, Uint8Array>();
      const layerVaultHost = Layer.fresh(ProviderHostLive.layerWithoutAccounts).pipe(
        Layer.provide(
          Layer.succeed(
            ServerSecretStore.ServerSecretStore,
            ServerSecretStore.ServerSecretStore.of({
              get: (key) => Effect.sync(() => Option.fromUndefinedOr(vault.get(key))),
              set: (key, value) => Effect.sync(() => void vault.set(key, value)),
              remove: (key) => Effect.sync(() => void vault.delete(key)),
              create: () => Effect.die("unused"),
              getOrCreateRandom: () => Effect.die("unused"),
            }),
          ),
        ),
      );
      const authPath = path.join(codexManagedShadowHome(path, stateDir, instanceId), "auth.json");
      const signIn = {
        auth_mode: "chatgpt",
        tokens: {
          access_token: "access-token-1",
          refresh_token: "refresh-token-1",
          account_id: "account-1",
        },
      };
      yield* fs.makeDirectory(path.dirname(authPath), { recursive: true });
      yield* fs.writeFileString(authPath, JSON.stringify(signIn));

      yield* CodexDriver.create({
        instanceId,
        displayName: "ChatGPT",
        environment: [],
        enabled: false,
        config: CodexDriver.defaultConfig(),
      }).pipe(Effect.provide(layerVaultHost));

      const stored = vault.get(
        `account:${accountId}:${ProviderCredentialStore.CODEX_CREDENTIAL_NAMESPACE}`,
      );
      expect(JSON.parse(new TextDecoder().decode(stored))).toEqual({
        format: "codex",
        data: signIn,
      });
      // What every launch reads: the refresh token present and empty.
      expect(JSON.parse(yield* fs.readFileString(authPath))).toEqual({
        ...signIn,
        tokens: { ...signIn.tokens, refresh_token: "" },
      });
      expect((yield* fs.stat(authPath)).mode & 0o777).toBe(0o600);

      // A refresh lands in the vault; the next launch writes the renewed token, still access-only.
      vault.set(
        `account:${accountId}:${ProviderCredentialStore.CODEX_CREDENTIAL_NAMESPACE}`,
        new TextEncoder().encode(
          JSON.stringify({
            format: "codex",
            data: { ...signIn, tokens: { ...signIn.tokens, access_token: "access-token-2" } },
          }),
        ),
      );
      yield* CodexDriver.create({
        instanceId,
        displayName: "ChatGPT",
        environment: [],
        enabled: false,
        config: CodexDriver.defaultConfig(),
      }).pipe(Effect.provide(layerVaultHost));
      expect(JSON.parse(yield* fs.readFileString(authPath)).tokens).toEqual({
        access_token: "access-token-2",
        refresh_token: "",
        account_id: "account-1",
      });
    }).pipe(Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, noSpawn), Effect.scoped),
  );

  it.effect("gives every instance the one continuation key of the shared home", () =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      for (const account of ["work", "personal"]) {
        const instance = yield* CodexDriver.create({
          instanceId: ProviderInstanceId.make(`account-${account}`),
          displayName: account,
          environment: [],
          enabled: false,
          config: CodexDriver.defaultConfig(),
        });
        expect(instance.continuationIdentity.continuationKey).toBe(
          `codex:home:${codexManagedSharedHome(path, stateDir)}`,
        );
      }
    }).pipe(Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, noSpawn)),
  );

  it.effect("keeps one judge app-server warm and closes it before an update", () =>
    Effect.gen(function* () {
      const encoder = new TextEncoder();
      const appServers: Array<{ turns: number; closed: boolean }> = [];
      const judgeTokens = {
        inputTokens: 1050,
        cachedInputTokens: 1000,
        outputTokens: 9,
        reasoningOutputTokens: 4,
        totalTokens: 1059,
      };
      // `mcp list` names no servers; `app-server` answers each judge turn with one word of JSON.
      const spawner = ChildProcessSpawner.make((command) =>
        Effect.gen(function* () {
          const output = yield* Queue.unbounded<Uint8Array, Cause.Done>();
          const exited = yield* Deferred.make<ChildProcessSpawner.ExitCode>();
          const write = (frame: unknown) =>
            Queue.offer(output, encoder.encode(`${JSON.stringify(frame)}\n`));
          const args = ChildProcess.isStandardCommand(command) ? command.args : [];
          const server = { turns: 0, closed: false };
          if (args.includes("app-server")) {
            appServers.push(server);
            yield* Effect.addFinalizer(() => Effect.sync(() => (server.closed = true)));
          } else {
            yield* write([]);
            yield* Queue.end(output);
            yield* Deferred.succeed(exited, ChildProcessSpawner.ExitCode(0));
          }
          const turn = (id: string, status: string) => ({ id, items: [], status });
          const answer = (frame: {
            readonly id?: number;
            readonly method: string;
          }): Effect.Effect<unknown> => {
            if (frame.id === undefined) return Effect.void;
            if (frame.method === "initialize") {
              return write({
                id: frame.id,
                result: {
                  codexHome: "/codex-home",
                  platformFamily: "unix",
                  platformOs: "linux",
                  userAgent: "codex/0.0.0",
                },
              });
            }
            if (frame.method === "thread/start") {
              return write({
                id: frame.id,
                result: {
                  thread: {
                    id: "judge-thread",
                    sessionId: "judge-thread",
                    projectId: null,
                    forkedFromId: null,
                    preview: "",
                    ephemeral: true,
                    modelProvider: "openai",
                    createdAt: 1782622440,
                    updatedAt: 1782622440,
                    status: { type: "idle" },
                    path: null,
                    cwd: "/judge",
                    cliVersion: "0.174.0",
                    source: "vscode",
                    threadSource: null,
                    agentNickname: null,
                    agentRole: null,
                    gitInfo: null,
                    name: null,
                    turns: [],
                  },
                  model: "gpt-5.4-mini",
                  modelProvider: "openai",
                  serviceTier: null,
                  cwd: "/judge",
                  instructionSources: [],
                  approvalPolicy: "never",
                  approvalsReviewer: "user",
                  sandbox: { type: "readOnly" },
                  reasoningEffort: "low",
                },
              });
            }
            if (frame.method === "turn/start") {
              server.turns += 1;
              const turnId = `judge-turn-${server.turns}`;
              return Effect.all([
                write({ id: frame.id, result: { turn: turn(turnId, "inProgress") } }),
                write({
                  method: "item/completed",
                  params: {
                    threadId: "judge-thread",
                    turnId,
                    completedAtMs: 1782622450000,
                    item: { type: "agentMessage", id: `${turnId}-answer`, text: '{"turn": 1}' },
                  },
                }),
                write({
                  method: "thread/tokenUsage/updated",
                  params: {
                    threadId: "judge-thread",
                    turnId,
                    tokenUsage: { last: judgeTokens, total: judgeTokens },
                  },
                }),
                write({
                  method: "turn/completed",
                  params: { threadId: "judge-thread", turn: turn(turnId, "completed") },
                }),
              ]);
            }
            return write({ id: frame.id, error: { code: -32601, message: frame.method } });
          };
          return ChildProcessSpawner.makeHandle({
            pid: ChildProcessSpawner.ProcessId(910_000_000 + appServers.length),
            exitCode: Deferred.await(exited),
            exitStatus: Effect.map(Deferred.await(exited), (code) => ({ _tag: "Exited", code })),
            isRunning: Effect.map(Deferred.isDone(exited), (done) => !done),
            kill: () =>
              Deferred.succeed(exited, ChildProcessSpawner.ExitCode(0)).pipe(Effect.asVoid),
            unref: Effect.succeed(Effect.void),
            stdin: Sink.forEach((chunk: string | Uint8Array) =>
              Effect.forEach(
                (typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk))
                  .split("\n")
                  .filter(Boolean),
                (line) =>
                  answer(JSON.parse(line) as { readonly id?: number; readonly method: string }),
                { discard: true },
              ),
            ),
            stdout: Stream.fromQueue(output),
            stderr: Stream.empty,
            all: Stream.empty,
            getInputFd: () => Sink.drain,
            getOutputFd: () => Stream.empty,
          });
        }),
      );
      const instance = yield* CodexDriver.create({
        instanceId: ProviderInstanceId.make("codex-judge"),
        displayName: "Judge",
        environment: [],
        enabled: false,
        config: CodexDriver.defaultConfig(),
      }).pipe(Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner));
      const { judge } = instance.textGeneration;
      if (judge === undefined) return expect.unreachable("Codex text generation must judge");
      const ask = judge({
        system: 'Return JSON: {"turn": <number>}.',
        prompt: "Which turn?",
        outputSchema: Schema.Struct({ turn: Schema.Number }),
        modelSelection: {
          instanceId: ProviderInstanceId.make("codex-judge"),
          model: "gpt-5.4-mini",
        },
        deadline: Duration.millis(2500),
      });

      const tokens = {
        uncachedInputTokens: 50,
        cachedInputTokens: 1000,
        cacheCreationTokens: 0,
        outputTokens: 9,
        reasoningTokens: 4,
      };
      expect(yield* ask).toEqual({ opinion: { turn: 1 }, tokens });
      expect(yield* ask).toEqual({ opinion: { turn: 1 }, tokens });
      // Both turns ran on one warm app-server thread.
      expect(appServers).toEqual([{ turns: 2, closed: false }]);

      yield* instance.beforeUpdate ?? Effect.void;
      expect(appServers).toEqual([{ turns: 2, closed: true }]);
    }).pipe(Effect.scoped),
  );

  it.effect("ends idle retention and probes again when auth.json in the Codex home changes", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const instanceId = ProviderInstanceId.make("codex-auth-watch");
      const codexHome = codexManagedShadowHome(
        yield* Path.Path,
        (yield* ServerConfig.ServerConfig).stateDir,
        instanceId,
      );
      const watchedPath = yield* Deferred.make<string>();
      const homeEvents = yield* Queue.unbounded<FileSystem.WatchEvent>();
      const probes = yield* Queue.unbounded<void>();
      const instance = yield* CodexDriver.create({
        instanceId,
        displayName: "Codex auth watch",
        environment: [],
        enabled: true,
        config: CodexDriver.defaultConfig(),
      }).pipe(
        // OS watchers can miss events written right after they start, so the test supplies them.
        Effect.provideService(FileSystem.FileSystem, {
          ...fs,
          watch: (path) =>
            Stream.unwrap(
              Deferred.succeed(watchedPath, path).pipe(Effect.as(Stream.fromQueue(homeEvents))),
            ),
        }),
        Effect.provideService(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make((command) =>
            (ChildProcess.isStandardCommand(command) && command.args.includes("app-server")
              ? Queue.offer(probes, undefined)
              : Effect.void
            ).pipe(
              Effect.andThen(
                PlatformError.badArgument({
                  module: "ChildProcessSpawner",
                  method: "spawn",
                  description: "The fixture has no Codex executable",
                }),
              ),
            ),
          ),
        ),
      );
      expect(yield* Deferred.await(watchedPath)).toBe(codexHome);
      yield* Queue.take(probes);
      const policy = instance.orchestrationAdapter.viewedIdlePolicy!();
      const invalidated = yield* Effect.forkScoped(policy.invalidated);

      yield* fromTimer(Queue.offer(homeEvents, { _tag: "Update", path: "auth.json" }));
      yield* TestClock.adjust("251 millis");

      yield* Queue.take(probes);
      expect(invalidated.pollUnsafe()).toEqual(Exit.void);
    }),
  );

  it.effect("does not rewatch the Codex home when files inside it change", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const instanceId = ProviderInstanceId.make("codex-home-change");
      const codexHome = codexManagedShadowHome(
        path,
        (yield* ServerConfig.ServerConfig).stateDir,
        instanceId,
      );
      let homeWatches = 0;
      const firstWatch = yield* Deferred.make<void>();
      const probes = yield* Queue.unbounded<void>();
      yield* CodexDriver.create({
        instanceId,
        displayName: "Codex home change",
        environment: [],
        enabled: true,
        config: CodexDriver.defaultConfig(),
      }).pipe(
        Effect.provideService(FileSystem.FileSystem, {
          ...fs,
          watch: (_path, options) =>
            Stream.unwrap(
              Effect.sync(() => {
                homeWatches += 1;
                options?.onReady?.();
                return Stream.never;
              }).pipe(Effect.tap(() => Deferred.succeed(firstWatch, undefined))),
            ),
        }),
        Effect.provideService(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make((command) =>
            (ChildProcess.isStandardCommand(command) && command.args.includes("app-server")
              ? Queue.offer(probes, undefined)
              : Effect.void
            ).pipe(
              Effect.andThen(
                PlatformError.badArgument({
                  module: "ChildProcessSpawner",
                  method: "spawn",
                  description: "The fixture has no Codex executable",
                }),
              ),
            ),
          ),
        ),
      );
      yield* Queue.take(probes);
      yield* Deferred.await(firstWatch);
      expect(homeWatches).toBe(1);

      // Writing inside the home or changing its metadata without replacing the directory
      // must not trigger a parent-watch replacement rebuild.
      yield* fs.writeFileString(path.join(codexHome, "note.txt"), "hello");
      if (!windowsHost) {
        yield* fs.chmod(codexHome, 0o700);
      }
      yield* TestClock.adjust("2 seconds");

      // A rewatch rechecks sign-in status, which starts another Codex app-server.
      expect(homeWatches).toBe(1);
    }),
  );

  it.effect("probes again once a missing Codex home is created and watched", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const instanceId = ProviderInstanceId.make("codex-missing-home");
      const codexHome = codexManagedShadowHome(
        yield* Path.Path,
        (yield* ServerConfig.ServerConfig).stateDir,
        instanceId,
      );
      // The driver creates its home; the fixture hides it, as when the user deletes it.
      let homeMissing = true;
      // The driver repeats one effect, so each run has to look again.
      const homeExists = (path: string) =>
        Effect.suspend(() =>
          path === codexHome && homeMissing ? Effect.succeed(false) : fs.exists(path),
        );
      const watchFoundNoHome = yield* Deferred.make<void>();
      const homeStillMissing = yield* Deferred.make<void>();
      const homeFound = yield* Deferred.make<void>();
      const watchedPath = yield* Deferred.make<string>();
      const watchRegistered = yield* Deferred.make<void>();
      let registered = false;
      const probes = yield* Queue.unbounded<boolean>();
      yield* CodexDriver.create({
        instanceId,
        displayName: "Codex missing home",
        environment: [],
        enabled: true,
        config: CodexDriver.defaultConfig(),
      }).pipe(
        Effect.provideService(CodexHomeParentWatcher, silentParentWatcher),
        Effect.provideService(FileSystem.FileSystem, {
          ...fs,
          exists: (path) =>
            path === codexHome
              ? homeExists(path).pipe(
                  Effect.tap((exists) =>
                    exists
                      ? Deferred.succeed(homeFound, undefined)
                      : Deferred.isDone(watchFoundNoHome).pipe(
                          Effect.flatMap((watched) =>
                            watched ? Deferred.succeed(homeStillMissing, undefined) : Effect.void,
                          ),
                        ),
                  ),
                )
              : fs.exists(path),
          // The test controls when the watch is ready; a login written before then has no event.
          watch: (path, options) =>
            Stream.unwrap(
              homeExists(path).pipe(
                Effect.flatMap((exists) =>
                  exists
                    ? Deferred.await(watchRegistered).pipe(
                        Effect.andThen(
                          Effect.sync(() => {
                            registered = true;
                            options?.onReady?.();
                          }),
                        ),
                        Effect.forkDetach,
                        Effect.andThen(Deferred.succeed(watchedPath, path)),
                        Effect.as(Stream.never),
                      )
                    : Deferred.succeed(watchFoundNoHome, undefined).pipe(
                        Effect.as(
                          Stream.fail(
                            PlatformError.systemError({
                              _tag: "NotFound",
                              module: "FileSystem",
                              method: "watch",
                              pathOrDescriptor: path,
                            }),
                          ),
                        ),
                      ),
                ),
              ),
            ),
        }),
        Effect.provideService(
          ChildProcessSpawner.ChildProcessSpawner,
          ChildProcessSpawner.make((command) =>
            (ChildProcess.isStandardCommand(command) && command.args.includes("app-server")
              ? Queue.offer(probes, registered)
              : Effect.void
            ).pipe(
              Effect.andThen(
                PlatformError.badArgument({
                  module: "ChildProcessSpawner",
                  method: "spawn",
                  description: "The fixture has no Codex executable",
                }),
              ),
            ),
          ),
        ),
      );
      expect(yield* Queue.take(probes)).toBe(false);
      // The driver sleeps after this check, so the clock may only move once it has run.
      yield* Deferred.await(homeStillMissing);

      homeMissing = false;
      yield* fs.makeDirectory(codexHome, { recursive: true });
      yield* TestClock.adjust("1 second");
      yield* Deferred.await(homeFound);
      expect(yield* Deferred.await(watchedPath)).toBe(codexHome);
      yield* TestClock.adjust("250 millis");

      yield* Deferred.succeed(watchRegistered, undefined);
      yield* TestClock.adjust("250 millis");
      expect(yield* Queue.take(probes)).toBe(true);
    }),
  );

  it.effect("stops the warm app-server helper on beforeUpdate and invalidateCaches", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const workspace = yield* fs.makeTempDirectoryScoped({ prefix: "noli-codex-helper-update-" });
      const skillHelpers: Array<{ closed: boolean; readonly gone: Deferred.Deferred<void> }> = [];
      const spawner = ChildProcessSpawner.make((command) =>
        Effect.gen(function* () {
          if (ChildProcess.isStandardCommand(command) && command.args.includes("--version")) {
            const code = ChildProcessSpawner.ExitCode(0);
            return ChildProcessSpawner.makeHandle({
              pid: ChildProcessSpawner.ProcessId(1),
              exitCode: Effect.succeed(code),
              exitStatus: Effect.succeed({ _tag: "Exited", code } as const),
              isRunning: Effect.succeed(false),
              kill: () => Effect.void,
              unref: Effect.succeed(Effect.void),
              stdin: Sink.drain,
              stdout: Stream.make(new TextEncoder().encode("codex-cli 0.156.1\n")),
              stderr: Stream.empty,
              all: Stream.empty,
              getInputFd: () => Sink.drain,
              getOutputFd: () => Stream.empty,
            });
          }
          const output = yield* Queue.unbounded<Uint8Array, Cause.Done>();
          const exited = yield* Deferred.make<ChildProcessSpawner.ExitCode>();
          const helper = { closed: false, gone: yield* Deferred.make<void>() };
          const close = Deferred.succeed(exited, ChildProcessSpawner.ExitCode(0)).pipe(
            Effect.andThen(Queue.end(output)),
            Effect.andThen(Effect.sync(() => (helper.closed = true))),
            Effect.andThen(Deferred.succeed(helper.gone, undefined)),
            Effect.asVoid,
          );
          yield* Effect.addFinalizer(() => close);
          const respond = (id: unknown, result: unknown) =>
            Queue.offer(output, new TextEncoder().encode(`${JSON.stringify({ id, result })}\n`));
          return ChildProcessSpawner.makeHandle({
            pid: ChildProcessSpawner.ProcessId(900_000 + skillHelpers.length + 1),
            exitCode: Deferred.await(exited),
            exitStatus: Effect.map(Deferred.await(exited), (code) => ({ _tag: "Exited", code })),
            isRunning: Effect.map(Deferred.isDone(exited), (done) => !done),
            kill: () => close,
            unref: Effect.succeed(Effect.void),
            stdin: Sink.forEach((chunk: string | Uint8Array) =>
              Effect.forEach(
                (typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk))
                  .split("\n")
                  .filter(Boolean),
                (line) => {
                  const frame = JSON.parse(line) as {
                    readonly id?: number;
                    readonly method: string;
                    readonly params?: {
                      readonly cwds?: ReadonlyArray<string>;
                      readonly forceReload?: boolean;
                    };
                  };
                  if (frame.id === undefined) return Effect.void;
                  if (frame.method === "initialize") {
                    return respond(frame.id, {
                      codexHome: "/codex-home",
                      platformFamily: "unix",
                      platformOs: "linux",
                      userAgent: "codex/test",
                    });
                  }
                  if (frame.method === "account/read") {
                    return respond(frame.id, { account: null, requiresOpenaiAuth: false });
                  }
                  if (frame.method === "model/list") {
                    return respond(frame.id, { data: [] });
                  }
                  if (frame.method === "skills/list") {
                    // Only the warm helper forces a reload; the provider check spawns its own.
                    if (frame.params?.forceReload && !skillHelpers.includes(helper)) {
                      skillHelpers.push(helper);
                    }
                    return respond(frame.id, {
                      data: (frame.params?.cwds ?? []).map((cwd) => ({
                        cwd,
                        errors: [],
                        skills: [],
                      })),
                    });
                  }
                  return respond(frame.id, {});
                },
                { discard: true },
              ),
            ),
            stdout: Stream.fromQueue(output),
            stderr: Stream.empty,
            all: Stream.empty,
            getInputFd: () => Sink.drain,
            getOutputFd: () => Stream.empty,
          });
        }),
      );
      yield* Effect.gen(function* () {
        const instance = yield* CodexDriver.create({
          instanceId: ProviderInstanceId.make("codex-helper-update"),
          displayName: "Codex helper update",
          enabled: true,
          environment: [],
          config: CodexDriver.defaultConfig(),
        }).pipe(
          Effect.provideService(CodexHomeParentWatcher, silentParentWatcher),
          Effect.provideService(FileSystem.FileSystem, {
            ...fs,
            watch: () => Stream.never,
          }),
        );

        yield* instance.snapshotForCwd!(workspace);
        expect(skillHelpers.map((helper) => helper.closed)).toEqual([false]);
        yield* instance.beforeUpdate ?? Effect.void;
        expect(skillHelpers.map((helper) => helper.closed)).toEqual([true]);

        yield* instance.snapshotForCwd!(workspace);
        expect(skillHelpers.map((helper) => helper.closed)).toEqual([true, false]);
        yield* instance.invalidateCaches ?? Effect.void;
        // A background limits read may still be on the helper, which closes once that ends.
        yield* Deferred.await(skillHelpers[1]!.gone);
        expect(skillHelpers.map((helper) => helper.closed)).toEqual([true, true]);
      }).pipe(Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner));
    }),
  );
});
