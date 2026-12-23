import { describe, expect, it } from "@effect/vitest";
import {
  DEFAULT_SERVER_SETTINGS,
  type FleetDesiredValue,
  type McpServerConfig,
  type McpServers,
  ServerSettings,
  type FleetOperation,
  type TextGeneratorConfig,
  isMachineLocalMcpServer,
  isMachineLocalTextGenerator,
  mcpServerMissingSecrets,
  portablePolicyValue,
} from "@noli/contracts";

import { applyPolicySnapshot } from "./FleetPolicy.ts";
import {
  PORTABLE_POLICY_FIELDS,
  clientPolicyJson,
  decodePolicySetting,
  encodeClientPolicySetting,
  encodePolicyPointer,
  encodePolicySetting,
  parsePolicyPointer,
  policyFieldClass,
  validPolicyOperation as validPolicyOperationBy,
} from "./policyFields.ts";

const policyOp = (key: string, desired: unknown, profile = "fleet") => ({
  domain: "fleet.policy" as const,
  key,
  payload: { profile, desired } as never,
});

const set = (value: unknown) => ({ mode: "set", value });

// Authored by machine `m1`.
const validPolicyOperation = (op: Pick<FleetOperation, "domain" | "key" | "payload">) =>
  validPolicyOperationBy(op, "m1");

describe("policy field registry", () => {
  it("encodes JSON pointers canonically", () => {
    expect(encodePolicyPointer(["a/b", "c~d"])).toBe("/a~1b/c~0d");
    expect(parsePolicyPointer("/a~1b/c~0d")).toEqual(["a/b", "c~d"]);
    expect(parsePolicyPointer("branchNamePrefix")).toBeUndefined();
    expect(parsePolicyPointer("/a//b")).toBeUndefined();
    expect(parsePolicyPointer("/a/b/c/d")).toBeUndefined();
    expect(parsePolicyPointer(`/${"x".repeat(513)}`)).toBeUndefined();
    expect(policyFieldClass("/a~1b")).toBe("unknown");
    expect(policyFieldClass("/a~2b")).toBeUndefined();
    expect(policyFieldClass("/branchNamePrefix/")).toBeUndefined();
  });

  it("names only real settings as portable", () => {
    for (const name of PORTABLE_POLICY_FIELDS) {
      expect(Object.hasOwn(ServerSettings.fields, name)).toBe(true);
      expect(policyFieldClass(`/${name}`)).toBe("portable");
    }
  });

  it("shares the routing policy, which a machine can keep for itself", () => {
    expect(policyFieldClass("/accountRouting")).toBe("portable");
    const policy = {
      mode: "set",
      value: {
        schedules: { claudeAgent: "balanced" },
        apiKeyFallback: true,
        roles: { judge: { instanceId: "claudeAgent", model: "claude-haiku-4-5" } },
      },
    };
    expect(validPolicyOperation(policyOp("/accountRouting", policy))).toBe(true);
    expect(validPolicyOperation(policyOp("/accountRouting", policy, "machine:m1"))).toBe(true);
    // Only machine m2 writes its own profile.
    expect(validPolicyOperation(policyOp("/accountRouting", policy, "machine:m2"))).toBe(false);
    expect(
      validPolicyOperation(
        policyOp("/accountRouting", { mode: "set", value: { switchBack: "sometimes" } }),
      ),
    ).toBe(false);
  });

  it("keeps paths, project keys, credentials, endpoints, devices and identity on the machine", () => {
    for (const name of [
      "worktreesDirectory",
      "previousWorktreesDirectories",
      "addProjectBaseDirectory",
      "projectSettingsOverrides",
      "projectScriptOverrides",
      "projectAutoPullOverrides",
      "cloudSpeechCredentials",
      "secretProviders",
      "sourceControlHosts",
      "sourceControlProfiles",
      "sourceControlProfileIds",
      "sourceControlProfileNames",
      "localForgeHostAccounts",
      "pausedForgeHosts",
      "forgeHostTools",
      "usageLimitSources",
      "useOwnForgeLogin",
      "providerInstances",
      "observability",
      "speechModelId",
      "easDeviceHosts",
      "environmentName",
      "environmentIcon",
      "dismissedMcpSignIns",
      "compactIdleThreads",
      "defaultProjectScripts",
    ]) {
      expect(policyFieldClass(`/${name}`)).toBe("local_only");
      expect(validPolicyOperation(policyOp(`/${name}`, { mode: "default" }))).toBe(false);
      expect(validPolicyOperation(policyOp(`/${name}`, { mode: "default" }, "machine:m1"))).toBe(
        false,
      );
    }
  });

  it("replicates the preferences that mean the same on every machine", () => {
    const samples: Record<string, unknown> = {
      defaultTheme: "solarized",
      defaultThemeSetAt: "2026-12-01T00:00:00.000Z",
      defaultAppearance: "dark",
      defaultAppearanceSetAt: "2026-12-02T00:00:00.000Z",
      fastWorktreeCheckout: true,
      enableAgentBrowserAccess: false,
      hiddenThreadTags: ["later"],
      usageHistoryRetentionDays: "unlimited",
      sidebarAutoSettleAfterDays: 1.5,
      usagePriceOverrides: {
        "gpt-5": { inputCostPerMillionTokens: 1.25, outputCostPerMillionTokens: 10 },
      },
      usageModelFilter: { exclude: [{ model: "replay" }] },
    };
    const defaults: Record<string, unknown> = DEFAULT_SERVER_SETTINGS;
    for (const name of [
      "worktreeCleanup",
      "storageCleanup",
      "fastWorktreeCheckout",
      "worktreeSubmodules",
      "ghqCloneLayout",
      "defaultAutoPull",
      "responseStreamingMode",
      "continueThreadsAfterServerUpdate",
      "enableAgentBrowserAccess",
      "enablePreviewTunnel",
      "keepAwakeWhileAgentsWork",
      "sidebarAutoSettleAfterDays",
      "sidebarAutoSettleOnMerge",
      "sidebarAutoSettleKeepPullRequests",
      "snoozePresets",
      "hiddenThreadTags",
      "hideTaggedThreads",
      "threadGroupsEnabled",
      "autoEffortEnabled",
      "workflowsEnabled",
      "workflowSkippedRunsKept",
      "promptSuggestionsEnabled",
      "backgroundCompactionEnabled",
      "mcpGatewayEnabled",
      "disabledAgentMcpServers",
      "backgroundActivity",
      "backgroundActivityProfile",
      "automaticGitFetchInterval",
      "providerHealthRefreshInterval",
      "managedToolChecks",
      "defaultTheme",
      "defaultThemeSetAt",
      "defaultAppearance",
      "defaultAppearanceSetAt",
      "offeredSourceControlProviders",
      "forgeHostAccounts",
      "usageHistoryRetentionDays",
      "usagePriceOverrides",
      "usageModelFilter",
    ]) {
      const field = `/${name}`;
      expect(policyFieldClass(field)).toBe("portable");
      const value = Object.hasOwn(samples, name) ? samples[name] : defaults[name];
      const encoded = encodePolicySetting(field, value);
      expect(encoded, name).toBeDefined();
      expect(validPolicyOperation(policyOp(field, { mode: "set", value: encoded })), name).toBe(
        true,
      );
      expect(decodePolicySetting(field, JSON.parse(JSON.stringify(encoded))), name).toEqual({
        value,
      });
      const shown: Record<string, unknown> = applyPolicySnapshot(DEFAULT_SERVER_SETTINGS, {
        fleet: new Map([[field, { mode: "set", value: encoded } as FleetDesiredValue]]),
        machine: new Map(),
        excluded: new Set(),
      });
      expect(shown[name], name).toEqual(value);
    }
  });

  it("checks a known field's value against its setting", () => {
    expect(
      validPolicyOperation(policyOp("/branchNamePrefix", { mode: "set", value: "team" })),
    ).toBe(true);
    expect(validPolicyOperation(policyOp("/branchNamePrefix", { mode: "set", value: 3 }))).toBe(
      false,
    );
    expect(validPolicyOperation(policyOp("/snoozeLimitedThreads", { mode: "inherit" }))).toBe(true);
    expect(
      validPolicyOperation(policyOp("/snoozeLimitedThreads", { mode: "default" }, "/home/x")),
    ).toBe(false);
  });

  it("carries fractions as JSON text and still checks what the text holds", () => {
    const encoded = encodePolicySetting("/sidebarAutoSettleAfterDays", 2.25);
    expect(encoded).toEqual({ $json: "2.25" });
    expect(decodePolicySetting("/sidebarAutoSettleAfterDays", encoded)).toEqual({ value: 2.25 });
    expect(encodePolicySetting("/sidebarAutoSettleAfterDays", 3)).toBe(3);
    // A model alias may be named like the wrapper; it stays an alias.
    const aliases = { $json: "7" };
    expect(
      decodePolicySetting("/usageModelAliases", encodePolicySetting("/usageModelAliases", aliases)),
    ).toEqual({ value: aliases });
    // A private address inside the text is as local as one outside it.
    const tags = (values: ReadonlyArray<unknown>) =>
      policyOp("/hiddenThreadTags", { mode: "set", value: { $json: JSON.stringify(values) } });
    expect(validPolicyOperation(tags(["later", 0.5]))).toBe(true);
    expect(validPolicyOperation(tags(["http://localhost:3000", 0.5]))).toBe(false);
  });

  it("keeps and forwards a well-formed unknown field without applying it", () => {
    const op = policyOp("/newerSetting/part", { mode: "set", value: { enabled: true } });
    expect(validPolicyOperation(op)).toBe(true);
    expect(policyFieldClass("/newerSetting/part")).toBe("unknown");
    expect(
      validPolicyOperation(
        policyOp("/newerSetting", { mode: "set", value: "http://192.168.1.4:8080" }),
      ),
    ).toBe(false);
  });

  it("accepts a target set only in the fleet profile, sorted, for a replicated setting", () => {
    const except = (value: unknown) => ({ mode: "set", value: { except: value } });
    expect(policyFieldClass("/targets/branchNamePrefix")).toBe("targets");
    expect(validPolicyOperation(policyOp("/targets/branchNamePrefix", except(["m1", "m2"])))).toBe(
      true,
    );
    expect(validPolicyOperation(policyOp("/targets/branchNamePrefix", { mode: "default" }))).toBe(
      true,
    );
    // Unsorted or repeated machines would make two equal choices conflict.
    for (const value of [["m2", "m1"], ["m1", "m1"], "m1"]) {
      expect(validPolicyOperation(policyOp("/targets/branchNamePrefix", except(value)))).toBe(
        false,
      );
    }
    expect(
      validPolicyOperation(policyOp("/targets/branchNamePrefix", except([]), "machine:m1")),
    ).toBe(false);
    expect(validPolicyOperation(policyOp("/targets/branchNamePrefix", { mode: "inherit" }))).toBe(
      false,
    );
    // A local-only setting has no fleet value to target.
    expect(policyFieldClass("/targets/worktreesDirectory")).toBe("local_only");
    expect(validPolicyOperation(policyOp("/targets/worktreesDirectory", except([])))).toBe(false);
  });

  it("decodes a client setting against the client schema and keeps device settings local", () => {
    expect(policyFieldClass("/client/confirmQuit")).toBe("client");
    expect(validPolicyOperation(policyOp("/client/confirmQuit", set("hold")))).toBe(true);
    expect(validPolicyOperation(policyOp("/client/confirmQuit", set("hold"), "machine:m1"))).toBe(
      true,
    );
    expect(validPolicyOperation(policyOp("/client/confirmQuit", set("hold"), "machine:m2"))).toBe(
      false,
    );
    expect(validPolicyOperation(policyOp("/client/confirmQuit", set("sometimes")))).toBe(false);
    expect(validPolicyOperation(policyOp("/client/confirmQuit", { mode: "default" }))).toBe(true);
    // A fractional zoom travels as text and comes back as the number clients store.
    const zoom = encodeClientPolicySetting("browserDefaultZoomFactor", 1.25);
    expect(zoom).toEqual({ $json: "1.25" });
    expect(validPolicyOperation(policyOp("/client/browserDefaultZoomFactor", set(zoom)))).toBe(
      true,
    );
    expect(clientPolicyJson("browserDefaultZoomFactor", zoom)).toEqual({ value: 1.25 });
    expect(encodeClientPolicySetting("browserDefaultZoomFactor", 1.3)).toBeUndefined();
    // Hardware, browser data, OS permissions, device state and project-keyed maps stay local.
    for (const name of [
      "voiceMicrophone",
      "browserProfiles",
      "snapShotEnabled",
      "onboardingCompletedAt",
      "pullRequestMergeMethodOverrides",
      "loadBalancingWeights",
      "favorites",
    ]) {
      expect(policyFieldClass(`/client/${name}`)).toBe("local_only");
      expect(policyFieldClass(`/targets/client/${name}`)).toBe("local_only");
      expect(validPolicyOperation(policyOp(`/client/${name}`, { mode: "default" }))).toBe(false);
    }
    // A client setting a newer version added is kept and forwarded.
    expect(policyFieldClass("/client/newerClientSetting")).toBe("unknown");
    expect(validPolicyOperation(policyOp("/client/newerClientSetting", set(true)))).toBe(true);
  });

  it("accepts a client target set only in the fleet profile", () => {
    const except = { mode: "set", value: { except: ["m1"] } };
    expect(policyFieldClass("/targets/client/confirmQuit")).toBe("client_targets");
    expect(validPolicyOperation(policyOp("/targets/client/confirmQuit", except))).toBe(true);
    expect(
      validPolicyOperation(policyOp("/targets/client/confirmQuit", except, "machine:m1")),
    ).toBe(false);
    expect(
      validPolicyOperation(policyOp("/targets/client/confirmQuit", set({ except: "m1" }))),
    ).toBe(false);
  });

  it("keeps private endpoints local", () => {
    expect(portablePolicyValue("https://api.example.com/v1")).toBe(true);
    expect(portablePolicyValue("not a url")).toBe(true);
    for (const value of [
      "http://localhost:3000",
      "http://printer.local",
      "http://intranet",
      "http://10.0.0.1",
      "http://172.20.1.1",
      "http://[::1]:80",
      "http://[fd00::1]",
      "http://[::ffff:192.168.0.1]",
      "https://user:pass@api.example.com",
      ["https://api.example.com", "socks5://127.0.0.1:1080"],
      { proxy: "http://169.254.169.254" },
    ]) {
      expect(portablePolicyValue(value)).toBe(false);
    }
  });
});

const shared: McpServerConfig = {
  enabled: true,
  transport: {
    type: "http",
    url: "https://mcp.example.com/mcp",
    headers: [
      { name: "Authorization", value: "Bearer header-secret", sensitive: true },
      { name: "X-Team", value: "core", sensitive: false },
    ],
  },
};
const command: McpServerConfig = {
  enabled: true,
  transport: {
    type: "stdio",
    command: "npx",
    args: ["example-mcp"],
    env: [
      { name: "API_TOKEN", value: "env-secret", sensitive: true },
      { name: "REGION", value: "eu", sensitive: false },
    ],
  },
};
const onPrivateNetwork: McpServerConfig = {
  enabled: true,
  transport: { type: "http", url: "http://localhost:3000/mcp", headers: [] },
};
const servers = (entries: Record<string, McpServerConfig>) => entries as McpServers;
const replicated = (value: unknown) => ({
  fleet: new Map([["/mcpServers", { mode: "set", value } as FleetDesiredValue]]),
  machine: new Map<string, FleetDesiredValue>(),
  excluded: new Set<string>(),
});

describe("harness settings in the fleet policy", () => {
  it("replicates agent instructions, MCP servers, hidden skills and the runtime mode", () => {
    for (const name of [
      "agentInstructions",
      "mcpServers",
      "disabledSkills",
      "defaultRuntimeMode",
    ]) {
      expect(policyFieldClass(`/${name}`)).toBe("portable");
    }
    expect(
      validPolicyOperation(policyOp("/agentInstructions", { mode: "set", value: "Use pnpm." })),
    ).toBe(true);
    expect(
      validPolicyOperation(
        policyOp("/agentInstructions", { mode: "set", value: "x".repeat(20_001) }),
      ),
    ).toBe(false);
  });

  it("keeps an MCP server on a private network on this machine", () => {
    expect(isMachineLocalMcpServer(onPrivateNetwork)).toBe(true);
    expect(
      isMachineLocalMcpServer({
        ...command,
        transport: { ...command.transport, args: ["--upstream", "http://192.168.1.5:8080"] },
      } as McpServerConfig),
    ).toBe(true);
    expect(isMachineLocalMcpServer(shared)).toBe(false);
    expect(isMachineLocalMcpServer(command)).toBe(false);
  });

  it("keeps a machine-only server here when the fleet's list is empty, and never journals it", () => {
    const here: McpServerConfig = { ...command, machineOnly: true };
    const mcpServers = servers({ here, shared: { ...shared, machineOnly: false } });
    const encoded = encodePolicySetting("/mcpServers", mcpServers);
    expect(Object.keys(encoded as object)).toEqual(["shared"]);
    // An older peer reads the same journal value as before the flag existed.
    expect(JSON.stringify(encoded)).not.toContain("machineOnly");
    expect(
      applyPolicySnapshot({ ...DEFAULT_SERVER_SETTINGS, mcpServers }, replicated({})).mcpServers,
    ).toEqual({ here });
  });

  it("journals MCP servers without their secrets or private-network servers", () => {
    const encoded = encodePolicySetting(
      "/mcpServers",
      servers({ shared, command, private: onPrivateNetwork }),
    );
    const json = JSON.stringify(encoded);
    expect(Object.keys(encoded as object).toSorted()).toEqual(["command", "shared"]);
    expect(json).not.toContain("header-secret");
    expect(json).not.toContain("env-secret");
    expect(json).toContain("core");
    expect(validPolicyOperation(policyOp("/mcpServers", { mode: "set", value: encoded }))).toBe(
      true,
    );
    // A changed secret alone is no new journal value.
    const rotated = servers({
      shared: {
        ...shared,
        transport: {
          ...shared.transport,
          headers: [{ name: "Authorization", value: "Bearer rotated", sensitive: true }],
        },
      } as McpServerConfig,
    });
    expect(JSON.stringify(encodePolicySetting("/mcpServers", rotated))).toBe(
      JSON.stringify(
        encodePolicySetting(
          "/mcpServers",
          servers({
            shared: {
              ...shared,
              transport: {
                ...shared.transport,
                headers: [{ name: "Authorization", value: "", sensitive: true }],
              },
            } as McpServerConfig,
          }),
        ),
      ),
    );
  });

  it("fills the secrets this machine holds and shows the ones it lacks", () => {
    const snapshot = replicated(encodePolicySetting("/mcpServers", servers({ shared, command })));
    const origin = applyPolicySnapshot(
      {
        ...DEFAULT_SERVER_SETTINGS,
        mcpServers: servers({ shared, command, private: onPrivateNetwork }),
      },
      snapshot,
    );
    expect(origin.mcpServers).toEqual(servers({ shared, command, private: onPrivateNetwork }));

    const removedElsewhere: McpServerConfig = {
      enabled: true,
      transport: { type: "http", url: "https://old.example.com/mcp", headers: [] },
    };
    const other = applyPolicySnapshot(
      {
        ...DEFAULT_SERVER_SETTINGS,
        mcpServers: servers({ db: onPrivateNetwork, old: removedElsewhere }),
      },
      snapshot,
    );
    expect(Object.keys(other.mcpServers).toSorted()).toEqual(["command", "db", "shared"]);
    expect(mcpServerMissingSecrets(other.mcpServers["shared" as never]!)).toEqual([
      "Authorization",
    ]);
    expect(mcpServerMissingSecrets(other.mcpServers["command" as never]!)).toEqual(["API_TOKEN"]);
    expect(mcpServerMissingSecrets(origin.mcpServers["shared" as never]!)).toEqual([]);
    // A secret saved in the secret store shows as redacted, not missing.
    expect(
      mcpServerMissingSecrets({
        ...command,
        transport: {
          ...command.transport,
          env: [{ name: "API_TOKEN", value: "", sensitive: true, valueRedacted: true }],
        },
      } as McpServerConfig),
    ).toEqual([]);
  });
});

const generator = (baseUrl: string, apiKey: string): TextGeneratorConfig => ({
  kind: "openaiCompatible",
  baseUrl,
  apiKey,
  enabled: true,
});
const generators = (entries: Record<string, TextGeneratorConfig>) =>
  entries as ServerSettings["textGenerators"];
const TEAM_URL = "https://llm.example.com/v1";

describe("text generators in the fleet policy", () => {
  it("journals generators without their keys or private-network generators", () => {
    expect(policyFieldClass("/textGenerators")).toBe("portable");
    expect(isMachineLocalTextGenerator(generator("http://localhost:11434/v1", ""))).toBe(true);
    expect(isMachineLocalTextGenerator(generator("http://192.168.1.9:8000/v1", ""))).toBe(true);
    expect(isMachineLocalTextGenerator(generator(TEAM_URL, "sk-team"))).toBe(false);

    const encoded = encodePolicySetting(
      "/textGenerators",
      generators({
        team: generator(TEAM_URL, "sk-team"),
        ollama: generator("http://localhost:11434/v1", ""),
      }),
    );
    expect(Object.keys(encoded as object)).toEqual(["team"]);
    expect(JSON.stringify(encoded)).not.toContain("sk-team");
    expect(validPolicyOperation(policyOp("/textGenerators", { mode: "set", value: encoded }))).toBe(
      true,
    );
    // A changed key alone is no new journal value.
    expect(
      encodePolicySetting("/textGenerators", generators({ team: generator(TEAM_URL, "sk-new") })),
    ).toEqual(encoded);
  });

  it("uses this machine's key for the same endpoint and keeps its private generators", () => {
    const snapshot = {
      fleet: new Map([
        [
          "/textGenerators",
          {
            mode: "set",
            value: encodePolicySetting(
              "/textGenerators",
              generators({ team: generator(TEAM_URL, "sk-origin") }),
            ),
          } as FleetDesiredValue,
        ],
      ]),
      machine: new Map<string, FleetDesiredValue>(),
      excluded: new Set<string>(),
    };
    const lan = generator("http://192.168.1.9:8000/v1", "lan-key");
    const withKey = applyPolicySnapshot(
      {
        ...DEFAULT_SERVER_SETTINGS,
        textGenerators: generators({ team: generator(TEAM_URL, "sk-here"), lan }),
      },
      snapshot,
    );
    expect(withKey.textGenerators).toEqual(
      generators({ team: generator(TEAM_URL, "sk-here"), lan }),
    );

    // A key saved for another endpoint is never sent to the replicated one.
    const moved = applyPolicySnapshot(
      {
        ...DEFAULT_SERVER_SETTINGS,
        textGenerators: generators({ team: generator("https://old.example.com/v1", "sk-old") }),
      },
      snapshot,
    );
    expect(moved.textGenerators).toEqual(generators({ team: generator(TEAM_URL, "") }));
  });
});
