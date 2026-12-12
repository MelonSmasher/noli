import * as CodexInstallation from "../CodexInstallation.ts";
import * as CodexManagedTokenBroker from "../CodexManagedTokenBroker.ts";
import * as ServerSecretStore from "../../auth/ServerSecretStore.ts";
import * as ServerEnvironment from "../../environment/ServerEnvironment.ts";
// oxlint-disable effecttsgo/node-builtin-import -- mocks node:fs watch to drive parent-directory events; fixture paths are joined inline
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as NodePath from "node:path";
import { expect, it } from "@effect/vitest";
import {
  AccountId,
  accountInstanceId,
  EnvironmentId,
  ProviderInstanceId,
  ProviderSessionId,
  ThreadId,
} from "@noli/contracts";
import type * as Cause from "effect/Cause";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Deferred from "effect/Deferred";
import * as Fiber from "effect/Fiber";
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
import { HttpClient, HttpClientResponse } from "effect/http";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import { vi } from "vite-plus/test";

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
import { CodexDriver } from "./CodexDriver.ts";
import { codexManagedShadowHome, codexManagedSharedHome } from "../managedHomes.ts";
import * as CodexAdapterV2 from "../../orchestration-v2/Adapters/CodexAdapterV2.ts";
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
    Layer.mock(CodexAdapterV2.CodexAppServerClientFactory)({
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
    Layer.mock(CodexManagedTokenBroker.CodexManagedTokenBroker)({
      endpoint: Effect.succeed("unused-private-pipe"),
      awaitIdle: Effect.void,
    }),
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
const layerTest = ProviderHostLive.layer.pipe(Layer.provideMerge(layerDeps));

const noSpawn = ChildProcessSpawner.make(() =>
  Effect.die("Disabled Codex must not spawn a process"),
);
const encodeCredentials = Schema.encodeEffect(Schema.fromJsonString(Schema.Unknown));

// An adjust waits for the work its timers wake, so an event sent from a timer reaches the
// debounce within the same adjust, however many fibers the watch pipeline hands it through.
const fromTimer = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  effect.pipe(Effect.delay("1 millis"), Effect.forkChild);

// Parent folders registered here are watched silently; a test reports their changes itself.
const parentWatches = vi.hoisted(
  () => new Map<string, ((event: string, filename: string | null) => void) | undefined>(),
);

vi.mock("node:fs", async (importOriginal) => {
  const actual = await importOriginal<typeof import("node:fs")>();
  const watch = (...args: Parameters<typeof actual.watch>) => {
    const [path, listener] = args;
    if (typeof path !== "string" || !parentWatches.has(path)) return actual.watch(...args);
    parentWatches.set(path, listener as (event: string, filename: string | null) => void);
    return { on: () => undefined, close: () => undefined };
  };
  return { ...actual, watch };
});

it.layer(layerTest)("CodexDriver", (it) => {
  const checkManagedAccount = (replacementTiming: "unchanged" | "during-probe") =>
    Effect.gen(function* () {
      const instanceId = ProviderInstanceId.make("restored-managed-account");
      const credentials = new Map<string, Uint8Array>();
      const catalogTokens: Array<string | undefined> = [];
      const probeEntered = yield* Deferred.make<void>();
      const resumeProbe = yield* Deferred.make<void>();
      const secrets = ServerSecretStore.ServerSecretStore.of({
        get: (key) => Effect.sync(() => Option.fromUndefinedOr(credentials.get(key))),
        set: (key, value) =>
          Effect.sync(() => {
            credentials.set(key, value);
          }),
        remove: (key) =>
          Effect.sync(() => {
            credentials.delete(key);
          }),
        create: () => Effect.die("unused"),
        getOrCreateRandom: () => Effect.die("unused"),
      });
      yield* Effect.gen(function* () {
        const store = yield* ProviderCredentialStore.make("codex-chatgpt", instanceId);
        const json = yield* encodeCredentials({
          clientId: "oaiapp_test",
          accessToken: "dummy-owned-access",
          refreshToken: "dummy-refresh",
          expiresAt: Number.MAX_SAFE_INTEGER,
          earliestRefreshAt: null,
          scopes: ["chatgpt.tokens.use.direct"],
          subject: "test-user",
          email: "account@example.test",
        });
        yield* store.set(new TextEncoder().encode(json));
        const replacement = yield* encodeCredentials({
          clientId: "oaiapp_replacement",
          subject: "replacement-user",
          email: "replacement@example.test",
          accessToken: "replacement-access",
          refreshToken: "replacement-refresh",
          expiresAt: Number.MAX_SAFE_INTEGER,
          earliestRefreshAt: null,
          scopes: ["chatgpt.tokens.use.direct"],
        });
        const replaceAccount = store.set(new TextEncoder().encode(replacement)).pipe(Effect.orDie);
        const executable = { executablePath: "/user/bin/codex", version: "0.156.1" };
        const installation = yield* CodexInstallation.CodexInstallation;
        const serverConfig = yield* ServerConfig.ServerConfig;
        const path = yield* Path.Path;
        const sharedHome = codexManagedSharedHome(path, serverConfig.stateDir);
        const launches: Array<
          Parameters<CodexAdapterV2.CodexAppServerClientFactoryShape["open"]>[0]
        > = [];

        let interruptedChecks = 0;
        let failAcquire = false;
        const startupChecksInterrupted = yield* Deferred.make<void>();
        // The first two startup checks are interrupted while they look up the release.
        const resolve = () =>
          Effect.suspend(() => {
            if (interruptedChecks === 2) return Effect.succeed(executable);
            interruptedChecks += 1;
            return (
              interruptedChecks === 2
                ? Deferred.succeed(startupChecksInterrupted, undefined)
                : Effect.void
            ).pipe(Effect.andThen(Effect.interrupt));
          });
        const acquire = () =>
          failAcquire
            ? Effect.fail(
                new CodexInstallation.CodexInstallationError({
                  operation: "acquire",
                  detail: "The fixture runtime is unavailable",
                }),
              )
            : Effect.succeed(executable);
        const instance = yield* CodexDriver.create({
          instanceId,
          displayName: "Restored account",
          enabled: true,
          config: { ...CodexDriver.defaultConfig(), setupMode: "managed" },
        }).pipe(
          Effect.provideService(
            CodexAdapterV2.CodexAppServerClientFactory,
            CodexAdapterV2.CodexAppServerClientFactory.of({
              open: (launch) =>
                Effect.sync(() => launches.push(launch)).pipe(
                  Effect.andThen(Effect.die("The fixture stops after recording the launch")),
                ),
            }),
          ),
          Effect.provideService(
            CodexInstallation.CodexInstallation,
            CodexInstallation.CodexInstallation.of({
              ...installation,
              resolve,
              acquire,
            }),
          ),
          Effect.provideService(
            ChildProcessSpawner.ChildProcessSpawner,
            ChildProcessSpawner.make(() =>
              Effect.gen(function* () {
                if (replacementTiming === "during-probe") {
                  yield* Deferred.succeed(probeEntered, undefined);
                  yield* Deferred.await(resumeProbe);
                }
                return yield* PlatformError.badArgument({
                  module: "ChildProcessSpawner",
                  method: "spawn",
                  description: "The fixture app-server is unavailable",
                });
              }),
            ),
          ),
        );
        const observedAccount = yield* Deferred.make<void>();
        const disconnected = yield* instance.snapshot.streamChanges.pipe(
          Stream.tap((provider) =>
            provider.auth.status === "authenticated"
              ? Deferred.succeed(observedAccount, undefined).pipe(Effect.asVoid)
              : Effect.void,
          ),
          Stream.filter((provider) => provider.auth.status === "unauthenticated"),
          Stream.runHead,
          Effect.forkScoped,
        );
        yield* Deferred.await(startupChecksInterrupted);
        const refresh = yield* instance.snapshot.refresh.pipe(Effect.forkChild);
        if (replacementTiming === "during-probe") {
          yield* Deferred.await(probeEntered);
          yield* replaceAccount;
          yield* Deferred.succeed(resumeProbe, undefined);
        }
        const restored = yield* Fiber.join(refresh);
        if (replacementTiming === "during-probe") {
          expect(catalogTokens).toEqual([]);
          expect(restored.models).toEqual([]);
          expect(restored.auth.email).toBe("replacement@example.test");
          expect(restored.auth.profileId).toBe("oaiapp_replacement");
          return;
        }
        expect(catalogTokens).toEqual(["Bearer dummy-owned-access"]);
        expect(restored.auth.email).toBe("account@example.test");
        expect(restored.runtimePaths?.homePath).toBe(sharedHome);
        expect(restored.runtimePaths?.shadowHomePath).toBe(
          codexManagedShadowHome(path, serverConfig.stateDir, instanceId),
        );
        const scan = yield* instance.snapshotForCwd!(serverConfig.stateDir).pipe(Effect.exit);
        expect(Exit.isFailure(scan)).toBe(true);
        failAcquire = true;
        const runtimeScan = yield* instance.snapshotForCwd!(serverConfig.stateDir).pipe(
          Effect.exit,
        );
        failAcquire = false;
        expect(Exit.isFailure(runtimeScan)).toBe(true);
        yield* Deferred.await(observedAccount);

        const threadId = ThreadId.make("managed-account-thread");
        yield* instance.orchestrationAdapter
          .openSession({
            threadId,
            providerSessionId: ProviderSessionId.make("managed-account-session"),
            modelSelection: { instanceId, model: "gpt-5.4" },
            runtimePolicy: ProviderAdapter.ProviderAdapterV2RuntimePolicy.make({
              runtimeMode: "full-access",
              interactionMode: "default",
              cwd: serverConfig.stateDir,
            }),
          })
          .pipe(Effect.scoped, Effect.exit);
        expect(launches).toHaveLength(1);
        const launch = launches[0]!;
        expect(launch.settings.launchArgs).toContain("openai_token_sharing");
        expect(launch.environment.ACCESS_TOKEN).toBeUndefined();
        expect(launch.settings.launchArgs).toContain("__managed-chatgpt-token");
        expect(launch.settings.launchArgs).not.toContain("dummy-owned-access");
        expect(launch.environment.CODEX_HOME).toBe(launch.settings.homePath);
        const before = yield* instance.auth!.subscribe("test-owner").pipe(Stream.runHead);
        expect(Option.getOrThrow(before).phase).toBe("idle");
        yield* instance.auth!.logout(Effect.void);
        const after = Option.getOrThrow(yield* Fiber.join(disconnected));
        expect(after.auth.status).toBe("unauthenticated");
        expect(after.auth.email).toBeUndefined();
        expect(after.installed).toBe(true);
        expect(after.models).toEqual([]);
        expect(Option.isNone(yield* store.get)).toBe(true);
        const signedOutScan = yield* instance.snapshotForCwd!(serverConfig.stateDir);
        expect(signedOutScan.skills).toEqual([]);
      }).pipe(
        Effect.provideService(ServerSecretStore.ServerSecretStore, secrets),
        Effect.provideService(
          HttpClient.HttpClient,
          HttpClient.make((request) =>
            Effect.sync(() => {
              expect([
                "https://auth.openai.com/.well-known/openid-configuration",
                "https://auth.openai.com/revoke",
                "https://api.openai.com/v1/models",
              ]).toContain(request.url);
              if (request.url.endsWith("/models")) {
                catalogTokens.push(request.headers.authorization);
                return HttpClientResponse.fromWeb(request, Response.json({ models: [] }));
              }
              return HttpClientResponse.fromWeb(
                request,
                request.url.endsWith("/revoke")
                  ? new Response(null, { status: 200 })
                  : Response.json({
                      issuer: "https://auth.openai.com",
                      authorization_endpoint: "https://auth.openai.com/api/accounts/authorize",
                      token_endpoint: "https://auth.openai.com/api/accounts/oauth/token",
                      jwks_uri: "https://auth.openai.com/jwks",
                      revocation_endpoint: "https://auth.openai.com/revoke",
                    }),
              );
            }),
          ),
        ),
      );
    }).pipe(Effect.scoped);
  // regression: a sign-in that replaces the account mid-probe must not label the old
  // account's catalog with the new identity.
  it.effect.each(["unchanged", "during-probe"] as const)(
    "managed catalog keeps its account label and token together: %s",
    checkManagedAccount,
  );

  it.effect("points a shadow home's bundled marketplace at the shadow CODEX_HOME", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const { stateDir } = yield* ServerConfig.ServerConfig;
      const tempDir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-codex-driver-" });
      const instanceId = ProviderInstanceId.make("codex-shadow");
      const shadowHome = codexManagedShadowHome(path, stateDir, instanceId);
      const launches: Array<
        Parameters<CodexAdapterV2.CodexAppServerClientFactoryShape["open"]>[0]
      > = [];
      const instance = yield* CodexDriver.create({
        instanceId,
        displayName: "Codex test",
        enabled: false,
        config: {
          ...CodexDriver.defaultConfig(),
          launchArgs: "-c model_auto_compact_token_limit=250000",
        },
      }).pipe(
        Effect.provideService(
          CodexAdapterV2.CodexAppServerClientFactory,
          CodexAdapterV2.CodexAppServerClientFactory.of({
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
          runtimePolicy: ProviderAdapter.ProviderAdapterV2RuntimePolicy.make({
            runtimeMode: "full-access",
            interactionMode: "default",
            cwd: tempDir,
          }),
        })
        .pipe(Effect.scoped, Effect.exit);

      expect(launches).toHaveLength(1);
      const settings = launches[0]!.settings;
      expect(settings.homePath).toBe(shadowHome);
      const bundledSource = NodePath.join(
        shadowHome,
        ".tmp",
        "bundled-marketplaces",
        "openai-bundled",
      );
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
      const layerVaultHost = Layer.fresh(ProviderHostLive.layer).pipe(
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
      const layerVaultHost = Layer.fresh(ProviderHostLive.layer).pipe(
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
        enabled: false,
        config: CodexDriver.defaultConfig(),
      }).pipe(Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner));
      const ask = instance.textGeneration.judge({
        system: 'Return JSON: {"turn": <number>}.',
        prompt: "Which turn?",
        outputSchema: Schema.Struct({ turn: Schema.Number }),
        modelSelection: {
          instanceId: ProviderInstanceId.make("codex-judge"),
          model: "gpt-5.4-mini",
        },
        deadline: Duration.millis(2500),
      });

      expect(yield* ask).toEqual({ turn: 1 });
      expect(yield* ask).toEqual({ turn: 1 });
      // Both turns ran on one warm app-server thread.
      expect(appServers).toEqual([{ turns: 2, closed: false }]);

      yield* instance.beforeUpdate ?? Effect.void;
      expect(appServers).toEqual([{ turns: 2, closed: true }]);
    }).pipe(Effect.scoped),
  );

  it.effect("probes again when auth.json in the Codex home changes", () =>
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
      yield* CodexDriver.create({
        instanceId,
        displayName: "Codex auth watch",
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

      yield* fromTimer(Queue.offer(homeEvents, { _tag: "Update", path: "auth.json" }));
      yield* TestClock.adjust("251 millis");

      yield* Queue.take(probes);
    }),
  );

  it.effect("does not rewatch the Codex home when files inside it change", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const instanceId = ProviderInstanceId.make("codex-home-change");
      const codexHome = codexManagedShadowHome(
        yield* Path.Path,
        (yield* ServerConfig.ServerConfig).stateDir,
        instanceId,
      );
      const parent = NodePath.dirname(codexHome);
      parentWatches.set(parent, undefined);
      let homeWatches = 0;
      const firstWatch = yield* Deferred.make<void>();
      const probes = yield* Queue.unbounded<void>();
      yield* CodexDriver.create({
        instanceId,
        displayName: "Codex home change",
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

      // Windows reports "change" for the home on its parent whenever Codex writes inside it.
      yield* fromTimer(
        Effect.sync(() => parentWatches.get(parent)?.("change", NodePath.basename(codexHome))),
      );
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
      parentWatches.set(NodePath.dirname(codexHome), undefined);
      // The driver creates its home; the fixture hides it, as when the user deletes it.
      let homeMissing = true;
      const homeExists = (path: string) =>
        path === codexHome && homeMissing ? Effect.succeed(false) : fs.exists(path);
      const watchFoundNoHome = yield* Deferred.make<void>();
      const homeFound = yield* Deferred.make<void>();
      const watchedPath = yield* Deferred.make<string>();
      const watchRegistered = yield* Deferred.make<void>();
      let registered = false;
      const probes = yield* Queue.unbounded<boolean>();
      yield* CodexDriver.create({
        instanceId,
        displayName: "Codex missing home",
        enabled: true,
        config: CodexDriver.defaultConfig(),
      }).pipe(
        Effect.provideService(FileSystem.FileSystem, {
          ...fs,
          exists: (path) =>
            path === codexHome
              ? homeExists(path).pipe(
                  Effect.tap((exists) =>
                    exists ? Deferred.succeed(homeFound, undefined) : Effect.void,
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
      yield* Deferred.await(watchFoundNoHome);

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
});
