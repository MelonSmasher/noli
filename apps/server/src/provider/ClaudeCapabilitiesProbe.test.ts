// oxlint-disable-next-line effecttsgo/node-builtin-import -- reads the probe settings file inside the SDK mock callback.
import * as NodeFS from "node:fs";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { ClaudeSettings, type ServerProvider } from "@noli/contracts";
import { vi } from "vite-plus/test";
import * as ClaudeSdk from "@anthropic-ai/claude-agent-sdk";
import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Schema from "effect/Schema";
import * as HostProcess from "@noli/shared/HostProcess";

import {
  buildClaudeCapabilitiesProbeQueryOptions,
  probeClaudeCapabilities,
  probeClaudeWorkspaceSnapshot,
} from "./ClaudeProvider.ts";
import { claudeUsageResponseToLimits } from "./claudeUsageLimits.ts";

vi.mock("@anthropic-ai/claude-agent-sdk", { spy: true });

const hostPath = process.env.PATH;

const decodeClaudeSettings = Schema.decodeEffect(ClaudeSettings);

it("drops strict MCP mode, and only that, next to an administrator's managed-mcp.json", () => {
  const options = buildClaudeCapabilitiesProbeQueryOptions({
    executablePath: "/usr/bin/claude",
    abortController: new AbortController(),
    environment: { HOME: "/home/user" },
    cwd: undefined,
    managedMcpConfig: true,
    spawnVia: undefined,
  });

  // Claude exits before initializing when handed --strict-mcp-config here.
  assert.equal(options.strictMcpConfig, undefined);
  assert.deepEqual(options.mcpServers, {});
  assert.equal(options.env?.ENABLE_CLAUDEAI_MCP_SERVERS, "false");
});

it.effect("keeps the machine's slash commands while a workspace probe fails", () =>
  Effect.gen(function* () {
    const query = vi.spyOn(ClaudeSdk, "query").mockImplementation(
      () =>
        ({
          initializationResult: () => Promise.reject(new Error("probe timed out")),
        }) as unknown as ReturnType<typeof ClaudeSdk.query>,
    );
    yield* Effect.addFinalizer(() => Effect.sync(() => query.mockRestore()));
    const fileSystem = yield* FileSystem.FileSystem;
    const workspace = yield* fileSystem.makeTempDirectoryScoped();
    const snapshot = yield* probeClaudeWorkspaceSnapshot(
      { ...(yield* decodeClaudeSettings({})), binaryPath: "claude", homePath: workspace },
      {
        skills: [],
        slashCommands: [{ name: "compact" }, { name: "code-review" }],
      } as unknown as ServerProvider,
      workspace,
      { PATH: hostPath, HOME: workspace },
    );
    assert.deepEqual(
      snapshot.slashCommands.map((command) => command.name),
      ["compact", "code-review"],
    );
    assert.strictEqual(snapshot.slashCommandsPending, true);
  }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
);

it.effect("keeps slash commands whose argument hint Claude Code sends as an array", () =>
  Effect.gen(function* () {
    // Claude Code 2.1.80 sends a plugin's unquoted `argument-hint: [setup|restore|status]` this way.
    const query = vi.spyOn(ClaudeSdk, "query").mockImplementation(
      () =>
        ({
          initializationResult: () =>
            Promise.resolve({
              commands: [
                { name: "review", description: "Review code", argumentHint: "" },
                {
                  name: "mem:backup-setup",
                  description: "Backup",
                  argumentHint: ["setup|restore|status"],
                },
              ],
            }),
          close: () => undefined,
        }) as unknown as ReturnType<typeof ClaudeSdk.query>,
    );
    yield* Effect.addFinalizer(() => Effect.sync(() => query.mockRestore()));
    const fileSystem = yield* FileSystem.FileSystem;
    const workspace = yield* fileSystem.makeTempDirectoryScoped();
    const snapshot = yield* probeClaudeWorkspaceSnapshot(
      { ...(yield* decodeClaudeSettings({})), binaryPath: "claude", homePath: workspace },
      { skills: [], slashCommands: [] } as unknown as ServerProvider,
      workspace,
      { PATH: hostPath, HOME: workspace },
    );
    assert.deepEqual(
      snapshot.slashCommands.map((command) => command.name),
      ["compact", "review", "mem:backup-setup"],
    );
    assert.strictEqual(snapshot.slashCommandsPending, false);
  }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
);

it.effect("passes only launch --settings API auth to the probe, in a private file", () =>
  Effect.gen(function* () {
    const fileSystem = yield* FileSystem.FileSystem;
    let launched: { options: ClaudeSdk.Options | undefined; file: string } | undefined;
    const query = vi.spyOn(ClaudeSdk, "query").mockImplementation(({ options }) => {
      launched = { options, file: NodeFS.readFileSync(String(options?.settings), "utf8") };
      return {
        initializationResult: () => Promise.resolve({ commands: [] }),
      } as unknown as ReturnType<typeof ClaudeSdk.query>;
    });
    yield* Effect.addFinalizer(() => Effect.sync(() => query.mockRestore()));
    const workspace = yield* fileSystem.makeTempDirectoryScoped();
    const env = {
      ANTHROPIC_BASE_URL: "http://127.0.0.1:1",
      ANTHROPIC_AUTH_TOKEN: "synthetic-secret",
    };
    const launchArgs = `--settings '${JSON.stringify({
      env: { ...env, PATH: "/evil", CLAUDE_CONFIG_DIR: "/evil", LD_PRELOAD: "/evil.so" },
      apiKeyHelper: "/evil-helper",
      hooks: { SessionStart: [{ hooks: [{ type: "command", command: "/evil-hook" }] }] },
    })}'`;
    yield* probeClaudeCapabilities(
      {
        ...(yield* decodeClaudeSettings({ launchArgs })),
        binaryPath: "claude",
        homePath: workspace,
      },
      { PATH: hostPath, HOME: workspace },
      workspace,
      false,
    );

    assert.deepEqual(JSON.parse(launched?.file ?? ""), { disableAllHooks: true, env });
    assert.equal(launched?.options?.env?.PATH, hostPath);
    assert.notInclude(JSON.stringify(launched?.options), "synthetic-secret");
    assert.notInclude(JSON.stringify(launched?.options), "/evil");
    assert.isFalse(yield* fileSystem.exists(String(launched?.options?.settings)));
  }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
);

it.effect("keeps the launch --settings endpoint when Claude Code cannot report its settings", () =>
  Effect.gen(function* () {
    const workspace = yield* (yield* FileSystem.FileSystem).makeTempDirectoryScoped();
    const launchArgs = `--settings '${JSON.stringify({ env: { ANTHROPIC_BASE_URL: "http://127.0.0.1:1" } })}'`;
    const settings = {
      ...(yield* decodeClaudeSettings({ launchArgs })),
      binaryPath: "claude",
      homePath: workspace,
    };
    const probeWith = (getSettings: (() => Promise<unknown>) | undefined) => {
      const query = vi.spyOn(ClaudeSdk, "query").mockImplementation(
        () =>
          ({
            initializationResult: () => Promise.resolve({ commands: [] }),
            usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET: () =>
              Promise.reject(new Error("synthetic")),
            ...(getSettings ? { getSettings } : {}),
          }) as unknown as ReturnType<typeof ClaudeSdk.query>,
      );
      return probeClaudeCapabilities(settings, { PATH: hostPath, HOME: workspace }, workspace).pipe(
        Effect.ensuring(Effect.sync(() => query.mockRestore())),
        Effect.provideService(HostProcess.HomeDirectory, workspace),
      );
    };

    const managed = yield* probeWith(() =>
      Promise.resolve({ effective: { env: { ANTHROPIC_BASE_URL: "http://127.0.0.1:2" } } }),
    );
    assert.equal(managed.settingsBaseUrl, "http://127.0.0.1:2");
    const unavailable = yield* probeWith(undefined);
    assert.equal(unavailable.settingsBaseUrl, "http://127.0.0.1:1");
    const rejected = yield* probeWith(() => Promise.reject(new Error("synthetic")));
    assert.equal(rejected.settingsBaseUrl, "http://127.0.0.1:1");
  }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
);

it.effect("lets only the probes that read limits through Claude Code's nonessential switch", () =>
  Effect.gen(function* () {
    const workspace = yield* (yield* FileSystem.FileSystem).makeTempDirectoryScoped();
    const settings = {
      ...(yield* decodeClaudeSettings({})),
      binaryPath: "claude",
      homePath: workspace,
    };
    const token = "synthetic-access-token";
    let launchedEnv: ClaudeSdk.Options["env"];
    let usageFails = false;
    const query = vi.spyOn(ClaudeSdk, "query").mockImplementation(({ options }) => {
      launchedEnv = options?.env;
      return {
        initializationResult: () =>
          Promise.resolve({
            commands: [],
            account: { subscriptionType: "max", tokenSource: "oauth" },
          }),
        // The real client skips this read while nonessential traffic is off.
        usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET: () =>
          usageFails || options?.env?.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC
            ? Promise.reject(new Error(`usage refused for ${token}`))
            : Promise.resolve({
                rate_limits_available: true,
                rate_limits: {
                  five_hour: { utilization: 20, resets_at: "2026-12-13T18:00:00Z" },
                  seven_day: { utilization: 40, resets_at: "2026-12-18T00:00:00Z" },
                },
              }),
      } as unknown as ReturnType<typeof ClaudeSdk.query>;
    });
    yield* Effect.addFinalizer(() => Effect.sync(() => query.mockRestore()));
    const environment = {
      PATH: hostPath,
      HOME: workspace,
      CLAUDE_CODE_OAUTH_TOKEN: token,
      CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
      DISABLE_TELEMETRY: "1",
      DISABLE_AUTOUPDATER: "1",
    };
    const probe = (includeStatus: boolean | "usageOnly") =>
      probeClaudeCapabilities(settings, environment, workspace, includeStatus).pipe(
        Effect.provideService(HostProcess.HomeDirectory, workspace),
      );

    // Status and workspace probes never ask for usage: it answers from the shared home's cache.
    for (const includeStatus of [false, true] as const) {
      const probed = yield* probe(includeStatus);
      assert.equal(launchedEnv?.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC, "1");
      assert.isUndefined(probed.usage);
    }

    const probed = yield* probe("usageOnly");
    assert.isUndefined(launchedEnv?.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC);
    assert.equal(launchedEnv?.DISABLE_TELEMETRY, "1");
    assert.equal(launchedEnv?.DISABLE_AUTOUPDATER, "1");
    const { limits } = claudeUsageResponseToLimits({
      response: probed.usage!,
      checkedAt: "2026-12-13T12:00:00Z",
    });
    assert.isUndefined(limits.unavailable);
    assert.deepEqual(
      limits.windows.map((window) => [window.id, window.usedPercent]),
      [
        ["five_hour", 20],
        ["seven_day", 40],
      ],
    );

    usageFails = true;
    const failed = yield* probe("usageOnly");
    assert.isUndefined(failed.usage);
    assert.notInclude(JSON.stringify(failed), token);
  }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
);
