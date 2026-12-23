import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as CodexInstallation from "./CodexInstallation.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import { describe, expect, it } from "@effect/vitest";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  AccountId,
  accountInstanceId,
  EnvironmentId,
  type ClaudeSettings,
  type CodexSettings,
  ProviderDriverKind,
  type ProviderInstanceConfig,
  type ProviderInstanceConfigMap,
  ProviderInstanceId,
  ProviderSessionId,
  ThreadId,
  SecretProviderId,
  SettingsSecretValue,
  type SecretReference,
} from "@noli/contracts";
import * as ProviderLatestVersions from "@noli/provider-core/server/ProviderLatestVersions";
import * as McpProviderSessions from "@noli/provider-core/server/McpProviderSessions";
import * as ForgeAgentReach from "./ForgeAgentReach.ts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Scope from "effect/Scope";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as PubSub from "effect/PubSub";
import * as Schema from "effect/Schema";
import * as TestClock from "effect/testing/TestClock";
import * as Option from "effect/Option";
import { HttpClient, HttpClientResponse } from "effect/http";

import * as BackgroundPolicy from "../background/BackgroundPolicy.ts";
import * as ServerConfig from "../config.ts";
import * as ServerSettings from "../serverSettings.ts";
import { ClaudeDriver, type ClaudeDriverEnv } from "./Drivers/ClaudeDriver.ts";
import { CodexDriver, type CodexDriverEnv } from "./Drivers/CodexDriver.ts";
import * as ModelManifest from "./ModelManifest.ts";
import { claudeManagedHome } from "./managedHomes.ts";
import { encodeClaudeCredential } from "./Drivers/ClaudeHome.ts";
import * as ResetCreditCoordinator from "./resetCreditCoordinator.ts";
import * as ProviderEventLoggers from "@noli/provider-core/server/ProviderEventLoggers";
import { makeProviderInstanceRegistry } from "./ProviderInstanceRegistry.ts";
import { layerManagedToolsTest } from "../managedTools/managedExecutable.testkit.ts";
import { ProviderDriverError } from "./Errors.ts";
import * as ProviderInstallationGate from "./ProviderInstallationGate.ts";
import * as ProviderOrchestrationAdapterInfrastructure from "./ProviderOrchestrationAdapterInfrastructure.ts";
import * as PortScanner from "../preview/PortScanner.ts";
import * as ProviderHostLive from "./ProviderHostLive.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as SecretResolver from "@noli/secret-provider-core/server/SecretResolver";
import type { AnyProviderDriver, ProviderInstance } from "@noli/provider-core/server/driver";

/** What Claude's usage endpoint returns for a subscription account at its 5-hour limit. */
const claudeOauthUsage = (fiveHourUsed: number) => ({
  five_hour: { utilization: fiveHourUsed, resets_at: null },
  seven_day: null,
});

const layerTestHttpClient = Layer.succeed(
  HttpClient.HttpClient,
  HttpClient.make((request) =>
    Effect.succeed(
      HttpClientResponse.fromWeb(
        request,
        Response.json(
          request.url.endsWith("/api/oauth/usage") ? claudeOauthUsage(100) : { version: "0.0.0" },
        ),
      ),
    ),
  ),
);

// The mock CLIs from makeManagedProviderFixtures are scripts Windows cannot execute.
const windowsHost = HostProcess.Platform.defaultValue() === "win32";

const TEST_EPOCH = DateTime.makeUnsafe("1970-01-01T00:00:00.000Z");

const layerBackgroundPolicyAlwaysRun = Layer.succeed(
  BackgroundPolicy.BackgroundPolicy,
  BackgroundPolicy.BackgroundPolicy.of({
    reportClientActivity: () => Effect.void,
    removeRpcClient: () => Effect.void,
    snapshot: Effect.succeed({
      hostPower: {
        source: "unknown",
        idle: "unknown",
        idleSeconds: null,
        locked: "unknown",
        suspended: false,
        onBattery: "unknown",
        lowPowerMode: "unknown",
        thermalState: "unknown",
        stale: true,
        updatedAt: TEST_EPOCH,
      },
      leases: [],
      activeForegroundLeaseCount: 0,
      activeScopeKeys: [],
      shouldRunOpportunisticWork: true,
      updatedAt: TEST_EPOCH,
    }),
    shouldRunScopeWork: () => Effect.succeed(true),
    shouldRunOpportunisticWork: Effect.succeed(true),
    shouldRunHostWork: Effect.succeed(true),
  }),
);

const makeCodexConfig = (overrides: Partial<CodexSettings>): CodexSettings => ({
  enabled: false,
  launchArgs: "",
  customModels: [],
  ...overrides,
});

const makeClaudeConfig = (overrides: Partial<ClaudeSettings>): ClaudeSettings => ({
  enabled: false,
  customModels: [],
  launchArgs: "",
  autoCompactWindow: "",
  idleCompaction: "default",
  ...overrides,
});

/** Mock Codex and Claude CLIs laid out as their active managed releases, and Claude's home. */
const makeManagedProviderFixtures = Effect.fn(
  "ProviderInstanceRegistry.test.makeManagedProviderFixtures",
)(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const fixtureDir = yield* fileSystem.makeTempDirectoryScoped({
    prefix: "noli-provider-managed-test-",
  });
  const codexDir = path.join(fixtureDir, "codex", "current", "bin");
  const claudeDir = path.join(fixtureDir, "claude-code", "current", "package");
  const codexPath = path.join(codexDir, "codex");
  const claudePath = path.join(claudeDir, "claude");
  const codexScriptPath = path.join(fixtureDir, "codex-script.json");
  const claudeHomePath = claudeManagedHome(path, (yield* ServerConfig.ServerConfig).stateDir);
  const codexFixtureDir = path.join(import.meta.dirname, "testFixtures");
  yield* fileSystem.makeDirectory(codexDir, { recursive: true });
  yield* fileSystem.makeDirectory(claudeDir, { recursive: true });

  yield* fileSystem.copyFile(path.join(codexFixtureDir, "codexCollabMockPeer.sh"), codexPath);
  yield* fileSystem.copyFile(
    path.join(codexFixtureDir, "codexCollabMockPeer.mjs"),
    path.join(codexDir, "codexCollabMockPeer.mjs"),
  );
  yield* fileSystem.copyFile(
    path.join(codexFixtureDir, "codexMultiAgentWire.json"),
    path.join(codexDir, "codexMultiAgentWire.json"),
  );
  yield* fileSystem.writeFileString(
    codexScriptPath,
    JSON.stringify({ rootThreadId: "probe-thread", notifications: [] }),
  );
  yield* fileSystem.chmod(codexPath, 0o755);

  // The managed executable has no extension, so its package marks it as a module.
  yield* fileSystem.writeFileString(
    path.join(claudeDir, "package.json"),
    JSON.stringify({ type: "module" }),
  );
  yield* fileSystem.copyFile(
    yield* path.fromFileUrl(
      new URL("./testing/ProviderInstanceRegistryLive.fixture.mjs", import.meta.url),
    ),
    claudePath,
  );
  yield* fileSystem.chmod(claudePath, 0o755);
  yield* fileSystem.makeDirectory(claudeHomePath, { recursive: true });

  return {
    managedTools: layerManagedToolsTest({ root: fixtureDir }),
    claudePath,
    claudeHomePath,
    codexScriptPath,
  };
});

// The vault is the only home of a Claude sign-in, so Claude instances here are accounts' instances.
const vault = new Map<string, Uint8Array>();
const layerVault = Layer.succeed(
  ServerSecretStore.ServerSecretStore,
  ServerSecretStore.ServerSecretStore.of({
    get: (name) => Effect.sync(() => Option.fromUndefinedOr(vault.get(name))),
    set: (name, value) => Effect.sync(() => void vault.set(name, value)),
    remove: (name) => Effect.sync(() => void vault.delete(name)),
    create: () => Effect.die("unused"),
    getOrCreateRandom: () => Effect.die("unused"),
  }),
);

/** A Claude account's instance, with its sign-in in the vault as a Claude sign-in leaves it. */
const claudeAccount = (uuid: string) => {
  const accountId = AccountId.make(uuid);
  return {
    instanceId: accountInstanceId(accountId),
    signIn: (organizationUuid: string) =>
      Effect.sync(() =>
        vault.set(
          `account:${accountId}:claude`,
          encodeClaudeCredential({
            oauth: { accessToken: "fake-token", refreshToken: "fake-refresh" },
            claudeAiOauth: { accessToken: "fake-token", refreshToken: "fake-refresh" },
            account: { organizationUuid },
          }),
        ),
      ),
  };
};

describe("ProviderInstanceRegistry — multi-instance codex slice", () => {
  const layerBaseInfra = Layer.mergeAll(
    NodeServices.layer,
    NodeCrypto.layer,
    layerTestHttpClient,
    ModelManifest.layerTest,
    ServerSettings.layerTest(),
    layerManagedToolsTest(),
    layerVault,
    ForgeAgentReach.layerNone,
    Layer.succeed(ServerEnvironment.ServerEnvironmentIdentity, {
      getEnvironmentId: Effect.succeed(EnvironmentId.make("00000000-0000-4000-8000-000000000001")),
    }),
    layerBackgroundPolicyAlwaysRun,
    Layer.succeed(
      ProviderEventLoggers.ProviderEventLoggers,
      ProviderEventLoggers.NoOpProviderEventLoggers,
    ),
    // A real lookup runs `npm view` with its cache in the temp base dir and can outlive that
    // dir's removal at teardown; no test here checks version advisories.
    Layer.succeed(ProviderLatestVersions.ProviderLatestVersions, {
      cached: () => Effect.succeed(null),
      lastKnown: () => Effect.succeed(null),
      invalidate: () => Effect.void,
      invalidateAll: Effect.void,
    }),
    McpProviderSessions.layer,
    ProviderInstallationGate.layer,
    ResetCreditCoordinator.layerTest,
  );
  const layerBaseDeps = Layer.mergeAll(
    SecretResolver.layer({ drivers: [], secretProviders: Effect.succeed({}) }),
    CodexInstallation.CodexInstallation.layer.pipe(
      Layer.provide(Layer.succeed(HostProcess.Environment, {})),
    ),
  ).pipe(
    Layer.provideMerge(
      ServerConfig.layerTest(process.cwd(), {
        prefix: "provider-instance-registry-test",
      }),
    ),
    Layer.provideMerge(layerBaseInfra),
  );
  const layerBase = ProviderHostLive.layerWithoutAccounts.pipe(Layer.provideMerge(layerBaseDeps));
  const layerTest = ProviderOrchestrationAdapterInfrastructure.layer.pipe(
    Layer.provide(SqlitePersistence.layerMemory),
    Layer.provideMerge(PortScanner.layerTest),
    Layer.provideMerge(layerBase),
  );

  it.effect.each(["replacement", "removal", "creation failure"] as const)(
    "detaches retired provider scopes after repeated %s",
    (scenario) =>
      Effect.gen(function* () {
        const parent = yield* Scope.make();
        let creates = 0;
        let closes = 0;
        const driver: typeof CodexDriver = {
          ...CodexDriver,
          create: Effect.fn("ProviderInstanceRegistry.test.create")(function* (
            input: Parameters<typeof CodexDriver.create>[0],
          ) {
            creates++;
            yield* Effect.addFinalizer(() =>
              Effect.sync(() => {
                closes++;
              }),
            );
            if (input.config.launchArgs === "creation-failure") {
              return yield* new ProviderDriverError({
                driver: CodexDriver.driverKind,
                instanceId: input.instanceId,
                detail: "fixture creation failed",
              });
            }
            return yield* CodexDriver.create(input);
          }),
        };
        const siblingId = ProviderInstanceId.make("sibling");
        const retiredId = ProviderInstanceId.make("retired");
        const entry = {
          driver: CodexDriver.driverKind,
          enabled: false,
          config: makeCodexConfig({}),
        };
        yield* Effect.gen(function* () {
          const { registry, mutator } = yield* makeProviderInstanceRegistry({
            drivers: [driver],
            configMap: { [siblingId]: entry },
          });
          const sibling = yield* registry.getInstance(siblingId);
          const finalizerCount = () => {
            const state = parent.state;
            return state._tag === "Open" ? (state.finalizers?.size ?? 1) : 0;
          };
          const baseline = finalizerCount();
          for (let index = 0; index < 20; index++) {
            yield* mutator.reconcile({
              [siblingId]: entry,
              [retiredId]: {
                ...entry,
                config: makeCodexConfig({
                  launchArgs: scenario === "creation failure" ? "creation-failure" : "",
                  customModels: [`revision-${index}`],
                }),
              },
            });
            if (scenario === "removal") yield* mutator.reconcile({ [siblingId]: entry });
          }
          yield* mutator.reconcile({ [siblingId]: entry });
          expect(yield* registry.getInstance(siblingId)).toBe(sibling);
          expect(closes).toBe(creates - 1);
          expect(parent.state._tag).toBe("Open");
          expect(finalizerCount()).toBe(baseline);
        }).pipe(
          Effect.provideService(Scope.Scope, parent),
          Effect.ensuring(Scope.close(parent, Exit.void)),
        );
        expect(closes).toBe(creates);
      }).pipe(Effect.provide(layerTest)),
  );

  it.effect("keeps the live instance when only displayName changes", () =>
    Effect.gen(function* () {
      let closed = 0;
      const driver: typeof CodexDriver = {
        ...CodexDriver,
        create: (input) =>
          Effect.gen(function* () {
            const instance = yield* CodexDriver.create(input);
            yield* Effect.addFinalizer(() => Effect.sync(() => closed++));
            return instance;
          }),
      };
      const instanceId = ProviderInstanceId.make("account-a");
      const entry = {
        driver: CodexDriver.driverKind,
        enabled: false,
        displayName: "Account A",
        config: makeCodexConfig({}),
      };
      const { registry, mutator } = yield* makeProviderInstanceRegistry({
        drivers: [driver],
        configMap: { [instanceId]: entry },
      });
      const instance = yield* registry.getInstance(instanceId);
      const changes = yield* registry.subscribeChanges;
      yield* mutator.reconcile({ [instanceId]: { ...entry, displayName: "Renamed" } });
      expect(closed).toBe(0);
      expect(yield* registry.getInstance(instanceId)).toBe(instance);
      yield* PubSub.take(changes);
      expect(yield* instance!.snapshot.getSnapshot).toMatchObject({ displayName: "Renamed" });
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("tells clients which instances can investigate a checkout", () =>
    Effect.gen(function* () {
      const reader = ProviderInstanceId.make("reader");
      const writer = ProviderInstanceId.make("writer");
      const writerDriver: typeof CodexDriver = {
        ...CodexDriver,
        driverKind: ProviderDriverKind.make("writerOnly"),
        create: (input) =>
          CodexDriver.create(input).pipe(
            Effect.map(({ investigatesCheckout: _, ...instance }) => instance),
          ),
      };
      const { registry } = yield* makeProviderInstanceRegistry({
        drivers: [CodexDriver, writerDriver],
        configMap: {
          [reader]: { driver: CodexDriver.driverKind, enabled: false, config: makeCodexConfig({}) },
          [writer]: {
            driver: writerDriver.driverKind,
            enabled: false,
            config: makeCodexConfig({}),
          },
        },
      });
      const readerSnapshot = yield* (yield* registry.getInstance(reader))!.snapshot.getSnapshot;
      const writerSnapshot = yield* (yield* registry.getInstance(writer))!.snapshot.getSnapshot;
      expect(readerSnapshot.investigatesCheckout).toBe(true);
      expect(writerSnapshot.investigatesCheckout).toBe(false);
    }).pipe(Effect.provide(layerTest)),
  );

  const drainCases = ["last session", "removal", "failed swap"];
  it.effect.each(drainCases)("drains old catalogs on %s", (reason) =>
    Effect.gen(function* () {
      const instanceId = ProviderInstanceId.make("account-a");
      let failCreate = false;
      const driver: typeof CodexDriver = {
        ...CodexDriver,
        create: (input) => {
          if (failCreate) {
            return Effect.fail(
              new ProviderDriverError({
                driver: CodexDriver.driverKind,
                instanceId,
                detail: "failed swap",
              }),
            );
          }
          return CodexDriver.create(input).pipe(
            Effect.map((instance) => ({
              ...instance,
              orchestrationAdapter: {
                ...instance.orchestrationAdapter,
                openSession: () => Effect.never,
              },
            })),
          );
        },
      };
      const entry = {
        driver: driver.driverKind,
        enabled: false,
        ...(reason !== "last session" && { config: { customModels: ["old"] } }),
      };
      const { registry, mutator } = yield* makeProviderInstanceRegistry({
        drivers: [driver],
        configMap: {},
      });
      yield* mutator.reconcile({ [instanceId]: entry });
      const first = (yield* registry.getInstance(instanceId))!.orchestrationAdapter;
      const ended = yield* first.retired!.pipe(Effect.forkChild({ startImmediately: true }));
      const open = (id: string) =>
        first
          .openSession({
            threadId: ThreadId.make(id),
            providerSessionId: ProviderSessionId.make(id),
            modelSelection: { instanceId, model: "old" },
            runtimePolicy: { runtimeMode: "full-access", interactionMode: "default", cwd: null },
          })
          .pipe(Effect.scoped);
      const a = yield* open("a").pipe(Effect.forkChild({ startImmediately: true }));
      const b = yield* open("b").pipe(Effect.forkChild({ startImmediately: true }));
      // One that changed to this account while it ran counts like one opened on it.
      const adopted = yield* Scope.make();
      const adopt = first.adoptSession!.pipe(Effect.provideService(Scope.Scope, adopted));
      expect(yield* adopt).toBe(true);
      const next = { ...entry, config: { customModels: ["new"] } };
      if (reason === "failed swap") {
        failCreate = true;
        yield* mutator.reconcile({ [instanceId]: next });
        expect(yield* registry.getInstance(instanceId)).toBeUndefined();
        failCreate = false;
      }
      yield* mutator.reconcile({ [instanceId]: next });
      expect((yield* registry.getInstance(instanceId))!.orchestrationAdapter).not.toBe(first);
      yield* first.superseded!;
      yield* Fiber.interrupt(a);
      expect(ended.pollUnsafe()).toBeUndefined();
      expect(yield* Effect.flip(open("stale"))).toMatchObject({
        _tag: "ProviderAdapterOpenSessionError",
        providerSessionId: "stale",
      });
      expect(yield* adopt).toBe(false);
      if (reason === "removal") yield* mutator.reconcile({});
      else {
        yield* Fiber.interrupt(b);
        expect(ended.pollUnsafe()).toBeUndefined();
        yield* Scope.close(adopted, Exit.void);
      }
      yield* Fiber.join(ended);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("retires the adapter only when a runtime setting changes", () =>
    Effect.gen(function* () {
      const instanceId = ProviderInstanceId.make("account-a");
      const entry = {
        driver: CodexDriver.driverKind,
        enabled: false,
        displayName: "Account A",
        config: makeCodexConfig({}),
      };
      const { registry, mutator } = yield* makeProviderInstanceRegistry({
        drivers: [CodexDriver],
        configMap: { [instanceId]: entry },
      });
      const retired = (yield* registry.getInstance(instanceId))!.orchestrationAdapter.retired!;
      const retiredFiber = yield* retired.pipe(Effect.forkChild({ startImmediately: true }));

      yield* mutator.reconcile({ [instanceId]: { ...entry, displayName: "Renamed" } });
      expect(retiredFiber.pollUnsafe()).toBeUndefined();

      yield* mutator.reconcile({
        [instanceId]: { ...entry, config: makeCodexConfig({ customModels: ["next"] }) },
      });
      yield* Fiber.join(retiredFiber);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("lists a blocked driver's instances as unavailable without running them", () =>
    Effect.gen(function* () {
      const instanceId = ProviderInstanceId.make("codex");
      const reason = "Example Corp's policy does not allow the Codex provider.";
      const { registry } = yield* makeProviderInstanceRegistry({
        drivers: [CodexDriver],
        configMap: { [instanceId]: { driver: ProviderDriverKind.make("codex") } },
        blockedReason: (driver) => (driver === "codex" ? reason : undefined),
      });

      expect(yield* registry.getInstance(instanceId)).toBeUndefined();
      const [unavailable] = yield* registry.listUnavailable;
      expect(unavailable?.instanceId).toBe(instanceId);
      expect(unavailable?.availability).toBe("unavailable");
      expect(unavailable?.unavailableReason).toBe(reason);
    }).pipe(Effect.provide(layerTest)),
  );

  it.live("runs Codex and Claude readiness probes from their managed releases", () =>
    Effect.gen(function* () {
      if (yield* HostProcess.isWindows) return;

      const fixtures = yield* makeManagedProviderFixtures();

      const codexId = ProviderInstanceId.make("codex_managed");
      const account = claudeAccount("00000000-0000-4000-8000-00000000c001");
      yield* account.signIn("org-managed");
      const claudeId = account.instanceId;
      const configMap: ProviderInstanceConfigMap = {
        [codexId]: {
          driver: ProviderDriverKind.make("codex"),
          enabled: true,
          config: makeCodexConfig({ enabled: true }),
        },
        [claudeId]: {
          driver: ProviderDriverKind.make("claudeAgent"),
          enabled: true,
          config: makeClaudeConfig({
            enabled: true,
          }),
        },
      };

      const { registry } = yield* makeProviderInstanceRegistry<CodexDriverEnv | ClaudeDriverEnv>({
        drivers: [CodexDriver, ClaudeDriver],
        configMap,
      }).pipe(
        Effect.provide(fixtures.managedTools),
        Effect.provideService(HostProcess.Environment, {
          ...process.env,
          NOLI_CODEX_COLLAB_SCRIPT: fixtures.codexScriptPath,
        }),
      );
      const codex = yield* registry.getInstance(codexId);
      const claude = yield* registry.getInstance(claudeId);
      expect(codex).toBeDefined();
      expect(claude).toBeDefined();

      const [codexSnapshot, claudeSnapshot] = yield* Effect.all(
        [codex!.snapshot.refresh, claude!.snapshot.refresh],
        { concurrency: "unbounded" },
      );
      expect(codexSnapshot).toMatchObject({ status: "ready", installed: true, version: "0.0.0" });
      expect(claudeSnapshot).toMatchObject({
        status: "ready",
        installed: true,
        version: "2.1.219",
      });
    }).pipe(Effect.provide(layerTest)),
  );

  it.live("keeps usage and uncapped efforts when the CLI rejects get_settings", () =>
    Effect.gen(function* () {
      if (yield* HostProcess.isWindows) return;

      const fixtures = yield* makeManagedProviderFixtures();
      const account = claudeAccount("00000000-0000-4000-8000-00000000c002");
      yield* account.signIn("org-settings");
      const claudeId = account.instanceId;
      const { registry } = yield* makeProviderInstanceRegistry<ClaudeDriverEnv>({
        drivers: [ClaudeDriver],
        configMap: {
          [claudeId]: {
            driver: ProviderDriverKind.make("claudeAgent"),
            enabled: true,
            config: makeClaudeConfig({
              enabled: true,
            }),
          },
        },
      }).pipe(
        Effect.provide(fixtures.managedTools),
        Effect.provideService(HostProcess.Environment, {
          ...process.env,
          NOLI_CLAUDE_SETTINGS_UNSUPPORTED: "1",
        }),
      );
      const claude = yield* registry.getInstance(claudeId);

      const snapshot = yield* claude!.snapshot.refresh;
      const effortLabels = snapshot.models.flatMap((model) =>
        (model.capabilities?.optionDescriptors ?? []).flatMap((descriptor) =>
          descriptor.id === "effort" && descriptor.type === "select"
            ? descriptor.options.map((option) => option.label)
            : [],
        ),
      );
      expect(effortLabels).toContain("Max");
      expect(effortLabels.some((label) => label.includes("capped"))).toBe(false);
      expect(snapshot.auth).toMatchObject({ status: "authenticated", email: "test@example.com" });
      expect(snapshot.usageLimits?.windows[0]?.usedPercent).toBe(100);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("scopes Claude's one-probe fallback to the logged-in organization", () =>
    Effect.gen(function* () {
      if (yield* HostProcess.isWindows) return;

      const fixtures = yield* makeManagedProviderFixtures();
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const account = claudeAccount("00000000-0000-4000-8000-00000000c003");
      yield* account.signIn("org-a");
      const claudeId = account.instanceId;
      const probeStatePath = path.join(fixtures.claudeHomePath, "probe-state.json");
      const probeLogPath = path.join(fixtures.claudeHomePath, "probes.log");
      let failUsage = false;
      const client = HttpClient.make((request) =>
        Effect.succeed(
          HttpClientResponse.fromWeb(
            request,
            failUsage
              ? Response.json({}, { status: 500 })
              : Response.json(
                  request.url.endsWith("/api/oauth/usage")
                    ? claudeOauthUsage(100)
                    : { version: "0.0.0" },
                ),
          ),
        ),
      );
      yield* fs.writeFileString(
        fixtures.claudePath,
        [
          "#!/usr/bin/env node",
          'import * as fs from "node:fs";',
          'import * as readline from "node:readline";',
          'if (process.argv.includes("--version")) { process.stdout.write("claude 2.1.219\\n"); process.exit(0); }',
          `const statePath = ${JSON.stringify(probeStatePath)};`,
          `const logPath = ${JSON.stringify(probeLogPath)};`,
          "const lines = readline.createInterface({ input: process.stdin });",
          'lines.on("line", (line) => {',
          "  const message = JSON.parse(line);",
          '  if (message.type !== "control_request") return;',
          "  const subtype = message.request?.subtype;",
          '  if (subtype === "initialize") {',
          '    fs.appendFileSync(logPath, "probe\\n");',
          '    const state = JSON.parse(fs.readFileSync(statePath, "utf8"));',
          "    if (state.fail) {",
          '      process.stdout.write(JSON.stringify({ type: "control_response", response: { subtype: "error", request_id: message.request_id, error: "initialization failed" } }) + "\\n");',
          "      return;",
          "    }",
          '    process.stdout.write(JSON.stringify({ type: "control_response", response: { subtype: "success", request_id: message.request_id, response: { commands: [{ name: state.command, description: "", argumentHint: "" }], agents: [], models: [], output_style: "default", available_output_styles: ["default"], account: { email: state.email, subscriptionType: "pro", tokenSource: "oauth" } } } }) + "\\n");',
          "    return;",
          "  }",
          '  if (subtype === "get_usage") {',
          '    process.stdout.write(JSON.stringify({ type: "control_response", response: { subtype: "success", request_id: message.request_id, response: { session: {}, subscription_type: "pro", rate_limits_available: true, rate_limits: { five_hour: { utilization: 12, resets_at: "2026-07-18T14:39:00Z" } } } } }) + "\\n");',
          "    return;",
          "  }",
          '  if (subtype === "get_settings") {',
          '    process.stdout.write(JSON.stringify({ type: "control_response", response: { subtype: "success", request_id: message.request_id, response: { effective: {}, sources: [] } } }) + "\\n");',
          "    return;",
          "  }",
          "});",
          "const keepAlive = setInterval(() => {}, 1_000);",
          'lines.on("close", () => { clearInterval(keepAlive); process.exit(0); });',
        ].join("\n"),
      );
      yield* fs.chmod(fixtures.claudePath, 0o755);
      const setProbeState = (state: {
        readonly fail: boolean;
        readonly command: string;
        readonly email: string;
      }) => fs.writeFileString(probeStatePath, JSON.stringify(state));
      const readProbeCount = fs.readFileString(probeLogPath).pipe(
        Effect.map((content) => content.trim().split("\n").filter(Boolean).length),
        Effect.orElseSucceed(() => 0),
      );
      yield* setProbeState({
        fail: false,
        command: "last-good",
        email: "account-a@example.com",
      });

      const { registry } = yield* makeProviderInstanceRegistry<ClaudeDriverEnv>({
        drivers: [ClaudeDriver],
        configMap: {
          [claudeId]: {
            driver: ProviderDriverKind.make("claudeAgent"),
            enabled: true,
            config: makeClaudeConfig({
              enabled: true,
            }),
          },
        },
      }).pipe(
        Effect.provideService(HttpClient.HttpClient, client),
        Effect.provide(fixtures.managedTools),
      );
      const claude = yield* registry.getInstance(claudeId);
      expect(claude).toBeDefined();

      const first = yield* claude!.snapshot.refresh;
      expect(first).toMatchObject({
        status: "ready",
        auth: { status: "authenticated", email: "account-a@example.com", workspaceId: "org-a" },
        slashCommands: expect.arrayContaining([expect.objectContaining({ name: "last-good" })]),
      });
      expect(first.usageLimits?.unavailable).toBeUndefined();
      expect(yield* readProbeCount).toBe(1);

      yield* TestClock.adjust("1 second");
      yield* account.signIn("org-b");
      yield* claude!.invalidateCaches ?? Effect.void;
      yield* setProbeState({
        fail: true,
        command: "recovered",
        email: "account-b@example.com",
      });
      failUsage = true;
      const accountChangedFailure = yield* claude!.snapshot.refresh;

      expect(accountChangedFailure).toMatchObject({
        status: "warning",
        auth: { status: "unknown" },
        message: "Claude Agent CLI failed while checking account status.",
      });
      expect(accountChangedFailure.checkedAt).not.toBe(first.checkedAt);
      // The new sign-in's failed read names it, so the previous organization's windows go.
      expect(accountChangedFailure.auth.workspaceId).toBe("org-b");
      expect(accountChangedFailure.usageLimits?.unavailable?.reason).toBe("probeFailed");
      expect(accountChangedFailure.usageLimits?.windows).toEqual([]);
      expect(accountChangedFailure.slashCommands).not.toEqual(
        expect.arrayContaining([expect.objectContaining({ name: "last-good" })]),
      );
      const failedProbeCount = yield* readProbeCount;
      expect(failedProbeCount).toBeGreaterThan(1);

      yield* setProbeState({
        fail: false,
        command: "recovered",
        email: "account-b@example.com",
      });
      failUsage = false;
      const recovered = yield* claude!.snapshot.refresh;
      expect(recovered).toMatchObject({
        status: "ready",
        auth: { status: "authenticated", email: "account-b@example.com", workspaceId: "org-b" },
        slashCommands: expect.arrayContaining([expect.objectContaining({ name: "recovered" })]),
      });
      expect(recovered.usageLimits?.unavailable).toBeUndefined();
      const recoveredProbeCount = yield* readProbeCount;
      expect(recoveredProbeCount).toBeGreaterThan(failedProbeCount);

      yield* TestClock.adjust("1 second");
      yield* claude!.invalidateCaches ?? Effect.void;
      yield* setProbeState({
        fail: true,
        command: "recovered",
        email: "account-b@example.com",
      });
      const sameAccountFailure = yield* claude!.snapshot.refresh;
      expect(sameAccountFailure).toMatchObject({
        status: "ready",
        auth: { status: "authenticated", email: "account-b@example.com", workspaceId: "org-b" },
        slashCommands: expect.arrayContaining([expect.objectContaining({ name: "recovered" })]),
      });
      expect(sameAccountFailure.usageLimits?.unavailable).toBeUndefined();
      expect(sameAccountFailure.usageLimits?.windows).toEqual(recovered.usageLimits?.windows);
      const sameAccountFailureProbeCount = yield* readProbeCount;
      expect(sameAccountFailureProbeCount).toBeGreaterThan(recoveredProbeCount);

      const repeatedFailure = yield* claude!.snapshot.refresh;
      expect(repeatedFailure).toMatchObject({
        status: "warning",
        auth: { status: "unknown" },
        message: "Claude Agent CLI failed while checking account status.",
      });
      expect(repeatedFailure.slashCommands).not.toEqual(
        expect.arrayContaining([expect.objectContaining({ name: "recovered" })]),
      );
      expect(yield* readProbeCount).toBeGreaterThan(sameAccountFailureProbeCount);
    }).pipe(Effect.provide(layerTest)),
  );

  const makeClaudeResetRegistry = () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const fixtures = yield* makeManagedProviderFixtures();
      const marker = path.join(fixtures.claudeHomePath, "redeemed");
      let usageReads = 0;
      const account = claudeAccount("00000000-0000-4000-8000-00000000c004");
      yield* account.signIn("fake-org");
      const client = HttpClient.make((request) =>
        Effect.gen(function* () {
          if (request.url.endsWith("/api/oauth/usage")) {
            usageReads += 1;
            const redeemed = yield* fs.exists(marker);
            return HttpClientResponse.fromWeb(
              request,
              Response.json({
                ...claudeOauthUsage(redeemed ? 0 : 100),
                cedar_ember: {
                  eligible: true,
                  next_grant_id: "grant_a",
                  grants: [{ id: "grant_a", resets_left: 1, usable_now: true }],
                },
              }),
            );
          }
          if (request.url.endsWith("/reset_rate_limits")) {
            yield* fs.writeFileString(marker, "redeemed");
            return HttpClientResponse.fromWeb(request, Response.json({ result: "reset" }));
          }
          return HttpClientResponse.fromWeb(request, Response.json({ version: "0.0.0" }));
        }).pipe(Effect.orDie),
      );
      const instanceId = account.instanceId;
      const entry: ProviderInstanceConfig = {
        driver: ProviderDriverKind.make("claudeAgent"),
        enabled: true,
        config: makeClaudeConfig({
          enabled: true,
        }),
      };
      const { registry } = yield* makeProviderInstanceRegistry({
        drivers: [ClaudeDriver],
        configMap: { [instanceId]: entry },
      }).pipe(
        Effect.provideService(HttpClient.HttpClient, client),
        Effect.provide(fixtures.managedTools),
      );
      return { registry, instanceId, usageReads: () => usageReads };
    });

  it.live.skipIf(windowsHost)(
    "reads a vault-held Claude sign-in's limits, organization and resets without usage access",
    () =>
      Effect.gen(function* () {
        const { registry, instanceId, usageReads } = yield* makeClaudeResetRegistry();
        const instance = yield* registry.getInstance(instanceId);
        const before = yield* instance!.snapshot.refresh;
        expect(before.usageLimits?.windows[0]?.usedPercent).toBe(100);
        expect(before.usageLimits?.resetCredits?.nextCreditId).toBe("grant_a");
        expect(before.auth.workspaceId).toBe("fake-org");
        expect(usageReads()).toBeGreaterThan(0);
      }).pipe(Effect.provideService(HostProcess.Platform, "linux"), Effect.provide(layerTest)),
  );

  it.live.skipIf(windowsHost)("refreshes Claude usage after redeeming a reset", () =>
    Effect.gen(function* () {
      const { registry, instanceId } = yield* makeClaudeResetRegistry();
      const instance = yield* registry.getInstance(instanceId);
      expect(instance).toBeDefined();
      const before = yield* instance!.snapshot.refresh;
      expect(before.usageLimits?.windows[0]?.usedPercent).toBe(100);
      expect(before.usageLimits?.resetCredits?.nextCreditId).toBe("grant_a");
      const outcome = yield* instance!.consumeResetCredit!(undefined).pipe(Effect.result);
      const after = yield* instance!.snapshot.getSnapshot;
      expect(outcome).toMatchObject({ _tag: "Success", success: "reset" });
      expect(after.usageLimits?.windows[0]?.usedPercent).toBe(0);
    }).pipe(
      // macOS logins live in the Keychain, where resets are never read.
      Effect.provideService(HostProcess.Platform, "linux"),
      Effect.provide(layerTest),
    ),
  );

  it.live.skipIf(windowsHost)(
    "never shows another sign-in's Claude reading, nor reads again while backing off",
    () =>
      Effect.gen(function* () {
        const fixtures = yield* makeManagedProviderFixtures();
        const account = claudeAccount("00000000-0000-4000-8000-00000000c006");
        yield* account.signIn("org-fence");
        let reads = 0;
        let mode: "ok" | "replaced" | "limited" = "ok";
        const client = HttpClient.make((request) =>
          Effect.gen(function* () {
            if (!request.url.endsWith("/api/oauth/usage")) {
              return HttpClientResponse.fromWeb(request, Response.json({ version: "0.0.0" }));
            }
            reads += 1;
            if (mode === "limited") {
              return HttpClientResponse.fromWeb(
                request,
                new Response("{}", { status: 429, headers: { "retry-after": "0" } }),
              );
            }
            // Another sign-in lands in the vault while this read is in flight.
            if (mode === "replaced") yield* account.signIn("org-other");
            return HttpClientResponse.fromWeb(
              request,
              Response.json(claudeOauthUsage(mode === "replaced" ? 7 : 100)),
            );
          }),
        );
        const { registry } = yield* makeProviderInstanceRegistry({
          drivers: [ClaudeDriver],
          configMap: {
            [account.instanceId]: {
              driver: ProviderDriverKind.make("claudeAgent"),
              enabled: true,
              config: makeClaudeConfig({ enabled: true }),
            },
          },
        }).pipe(
          Effect.provideService(HttpClient.HttpClient, client),
          Effect.provide(fixtures.managedTools),
        );
        const instance = yield* registry.getInstance(account.instanceId);
        const first = yield* instance!.snapshot.refresh;
        expect(first.usageLimits?.windows[0]?.usedPercent).toBe(100);

        mode = "replaced";
        yield* instance!.snapshot.refreshUsage!({ fresh: true });
        const replaced = yield* instance!.snapshot.getSnapshot;
        expect(replaced.usageLimits?.windows[0]?.usedPercent).toBe(100);
        expect(replaced.usageLimits?.checkedAt).toBe(first.usageLimits?.checkedAt);

        yield* account.signIn("org-fence");
        mode = "limited";
        yield* instance!.snapshot.refreshUsage!({ fresh: true });
        const limited = yield* instance!.snapshot.getSnapshot;
        // A refused read keeps the last good reading at its own age.
        expect(limited.usageLimits?.checkedAt).toBe(first.usageLimits?.checkedAt);
        const readsWhenLimited = reads;
        // Even "retry-after: 0" backs off for the minimum interval.
        yield* instance!.snapshot.refreshUsage!({ fresh: true });
        expect(reads).toBe(readsWhenLimited);
        // The backoff was that login's: a sign-in that replaces it reads at once.
        yield* account.signIn("org-next");
        yield* instance!.snapshot.refreshUsage!({ fresh: true });
        expect(reads).toBe(readsWhenLimited + 1);
      }).pipe(Effect.provideService(HostProcess.Platform, "linux"), Effect.provide(layerTest)),
  );

  const makeClaudeCacheFixture = Effect.fnUntraced(function* (
    state: "signed-out" | "usage-failed",
  ) {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const fixtures = yield* makeManagedProviderFixtures();
    const recovered = path.join(fixtures.claudeHomePath, "recovered");
    const account = claudeAccount("00000000-0000-4000-8000-00000000c005");
    yield* account.signIn("org-cache");
    const instanceId = account.instanceId;
    // The account's own usage read fails until the fixture recovers.
    const client = HttpClient.make((request) =>
      Effect.gen(function* () {
        const failing =
          state === "usage-failed" && !(yield* fs.exists(recovered).pipe(Effect.orDie));
        return HttpClientResponse.fromWeb(
          request,
          failing
            ? Response.json({}, { status: 500 })
            : Response.json(
                request.url.endsWith("/api/oauth/usage")
                  ? claudeOauthUsage(100)
                  : { version: "0.0.0" },
              ),
        );
      }),
    );
    const { registry } = yield* makeProviderInstanceRegistry({
      drivers: [ClaudeDriver],
      configMap: {
        [instanceId]: {
          driver: ProviderDriverKind.make("claudeAgent"),
          enabled: true,
          config: makeClaudeConfig({
            enabled: true,
          }),
        },
      },
    }).pipe(
      Effect.provideService(HttpClient.HttpClient, client),
      Effect.provide(fixtures.managedTools),
      Effect.provideService(HostProcess.Environment, {
        ...process.env,
        ...(state === "signed-out" ? { NOLI_CLAUDE_LOGIN_MARKER: recovered } : {}),
      }),
    );
    const instance = yield* registry.getInstance(instanceId);
    expect(instance).toBeDefined();
    return {
      refresh: instance!.snapshot.refresh,
      recover: fs.writeFileString(recovered, ""),
    };
  });

  for (const state of ["signed-out", "usage-failed"] as const) {
    it.effect.skipIf(windowsHost)(
      state === "signed-out"
        ? "shows Claude usage on the first refresh after signing back in"
        : "retries Claude usage on the first refresh after a failed usage read",
      () =>
        Effect.gen(function* () {
          const fixture = yield* makeClaudeCacheFixture(state);
          const before = yield* fixture.refresh;
          if (state === "signed-out") {
            expect(before.auth.status).toBe("unauthenticated");
            expect(before.usageLimits).toBeUndefined();
          } else {
            expect(before.auth.status).toBe("authenticated");
            expect(before.usageLimits?.unavailable?.reason).toBe("probeFailed");
          }

          yield* fixture.recover;
          const after = yield* fixture.refresh;
          expect(after.auth.status).toBe("authenticated");
          expect(after.usageLimits?.unavailable).toBeUndefined();
          expect(after.usageLimits?.windows.map((window) => window.id)).toEqual(["five_hour"]);
        }).pipe(Effect.provide(layerTest)),
    );
  }

  it.effect(
    "shadows instances whose driver is not registered in this build without failing boot",
    () =>
      Effect.gen(function* () {
        const codexId = ProviderInstanceId.make("codex_main");
        const ghostId = ProviderInstanceId.make("ghost_main");

        const configMap: ProviderInstanceConfigMap = {
          [codexId]: {
            driver: ProviderDriverKind.make("codex"),
            enabled: false,
            config: makeCodexConfig({}),
          },
          [ghostId]: {
            driver: ProviderDriverKind.make("ghostDriver"),
            displayName: "A fork-only driver we don't ship",
            enabled: false,
            config: { arbitrary: "payload", preserved: true },
          },
        };

        const { registry } = yield* makeProviderInstanceRegistry<CodexDriverEnv>({
          drivers: [CodexDriver],
          configMap,
        });

        const instances = yield* registry.listInstances;
        expect(instances).toHaveLength(1);
        expect(instances[0]!.instanceId).toBe(codexId);

        const unavailable = yield* registry.listUnavailable;
        expect(unavailable).toHaveLength(1);
        const ghost = unavailable[0]!;
        expect(ghost.instanceId).toBe(ghostId);
        expect(ghost.driver).toBe("ghostDriver");
        expect(ghost.availability).toBe("unavailable");
        expect(ghost.unavailableReason).toMatch(/ghostDriver/);
      }).pipe(Effect.provide(layerTest)),
  );
});

describe("ProviderInstanceRegistry config secrets", () => {
  const driverKind = ProviderDriverKind.make("fake");
  const instanceId = ProviderInstanceId.make("fake_main");
  const secret: SecretReference = {
    provider: SecretProviderId.make("personal"),
    reference: "op://Private/OpenAI/credential",
  };

  function setup(
    initial: Record<string, string>,
    configSchema: AnyProviderDriver["configSchema"] = Schema.Struct({
      apiKey: SettingsSecretValue,
    }),
    config: unknown = { apiKey: secret },
  ) {
    const vault = new Map(Object.entries(initial));
    const reads: Array<ReadonlyArray<string>> = [];
    const invalidated: Array<ReadonlyArray<string>> = [];
    const configs: Array<unknown> = [];
    const driver: AnyProviderDriver = {
      driverKind,
      metadata: { displayName: "Fake" },
      configSchema,
      defaultConfig: () => ({}),
      create: (input) =>
        Effect.sync(() => {
          configs.push(input.config);
          return { instanceId: input.instanceId, enabled: input.enabled } as ProviderInstance;
        }),
    };
    const gate = Deferred.makeUnsafe<void>();
    const resolver = Layer.succeed(SecretResolver.SecretResolver, {
      label: (provider) => Effect.succeed(provider),
      read: (references) =>
        Deferred.await(gate).pipe(
          Effect.andThen(
            Effect.sync(() => {
              reads.push(references.map((reference) => reference.reference));
              return references.map((reference) => vault.get(reference.reference));
            }),
          ),
        ),
      invalidate: (references = []) =>
        Effect.sync(() => {
          invalidated.push(references.map((reference) => reference.reference));
        }),
    });
    const configMap: ProviderInstanceConfigMap = {
      [instanceId]: { driver: driverKind, config },
    };
    const makeGated = makeProviderInstanceRegistry({ drivers: [driver], configMap }).pipe(
      Effect.provide(resolver),
    );
    // Secrets are read after startup, so wait for the change that applies them.
    const make = Effect.gen(function* () {
      const built = yield* makeGated;
      const changes = yield* built.registry.subscribeChanges;
      yield* Deferred.succeed(gate, undefined);
      yield* PubSub.take(changes);
      return built;
    });
    return { vault, reads, invalidated, configs, configMap, make, makeGated, gate };
  }

  it.effect("starts an instance with the secret its config points at", () => {
    const fixture = setup({ [secret.reference]: "sk-live" });
    return Effect.gen(function* () {
      const { registry } = yield* fixture.make;

      expect(yield* registry.getInstance(instanceId)).toBeDefined();
      expect(fixture.configs).toEqual([{ apiKey: "sk-live" }]);
    });
  });

  // An empty secret must not let a driver fall back to a credential the server inherited.
  it.effect.each([
    ["missing", {}],
    ["empty", { [secret.reference]: " " }],
  ] as const)("marks an instance unavailable when its secret is %s", ([, initial]) => {
    const fixture = setup(initial);
    return Effect.gen(function* () {
      const { registry, mutator } = yield* fixture.make;
      const readsAtStartup = fixture.reads.length;

      expect(yield* registry.getInstance(instanceId)).toBeUndefined();
      expect(fixture.configs).toEqual([]);
      const [unavailable] = yield* registry.listUnavailable;
      expect(unavailable?.instanceId).toBe(instanceId);
      expect(unavailable?.unavailableReason).toContain("apiKey");

      // A settings save that leaves it alone does not read the vault again.
      yield* mutator.reconcile({ ...fixture.configMap });
      expect(fixture.reads).toHaveLength(readsAtStartup);
      expect(yield* registry.listUnavailable).toHaveLength(1);
    });
  });

  it.effect("re-reads secrets on reload and rebuilds only when they changed", () => {
    const fixture = setup({});
    return Effect.gen(function* () {
      const { registry, mutator } = yield* fixture.make;

      fixture.vault.set(secret.reference, "sk-live");
      yield* mutator.reloadSecrets();
      expect(fixture.invalidated).toEqual([[secret.reference]]);
      expect(yield* registry.getInstance(instanceId)).toBeDefined();
      expect(yield* registry.listUnavailable).toEqual([]);

      yield* mutator.reloadSecrets(instanceId);
      expect(fixture.configs).toHaveLength(1);

      fixture.vault.set(secret.reference, "sk-rotated");
      yield* mutator.reloadSecrets(instanceId);
      expect(fixture.configs).toEqual([{ apiKey: "sk-live" }, { apiKey: "sk-rotated" }]);
    });
  });

  it.effect("reads every secret field of a config and rebuilds when one rotates", () => {
    const apiKey: SecretReference = { ...secret, reference: "op://Private/Gateway/key" };
    const fixture = setup(
      { [secret.reference]: "sk-live", [apiKey.reference]: "gw-live" },
      Schema.Struct({
        token: SettingsSecretValue,
        apiKey: SettingsSecretValue,
        model: Schema.String,
      }),
      { token: secret, apiKey, model: "m" },
    );
    return Effect.gen(function* () {
      const { mutator } = yield* fixture.make;
      expect(fixture.reads.at(-1)).toEqual([secret.reference, apiKey.reference]);

      fixture.vault.set(apiKey.reference, "gw-rotated");
      yield* mutator.reloadSecrets();
      expect(fixture.configs).toEqual([
        { token: "sk-live", apiKey: "gw-live", model: "m" },
        { token: "sk-live", apiKey: "gw-rotated", model: "m" },
      ]);
    });
  });

  it.effect("keeps a working instance live when a reload cannot read its secret", () => {
    const fixture = setup({ [secret.reference]: "sk-live" });
    return Effect.gen(function* () {
      const { registry, mutator } = yield* fixture.make;

      fixture.vault.delete(secret.reference);
      yield* mutator.reloadSecrets();

      expect(yield* registry.getInstance(instanceId)).toBeDefined();
      expect(yield* registry.listUnavailable).toEqual([]);
      expect(fixture.configs).toHaveLength(1);
    });
  });

  it.effect("starts without waiting for secrets to be read", () => {
    const fixture = setup({ [secret.reference]: "sk-live" });
    return Effect.gen(function* () {
      const { registry } = yield* fixture.makeGated;
      const changes = yield* registry.subscribeChanges;

      expect(yield* registry.getInstance(instanceId)).toBeUndefined();
      const [pending] = yield* registry.listUnavailable;
      expect(pending?.unavailableReason).toBe("Reading secrets…");

      yield* Deferred.succeed(fixture.gate, undefined);
      yield* PubSub.take(changes);
      expect(yield* registry.getInstance(instanceId)).toBeDefined();
      expect(yield* registry.listUnavailable).toEqual([]);
    });
  });
});
