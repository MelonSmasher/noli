import { describe, expect, it } from "@effect/vitest";
import {
  DEFAULT_SERVER_SETTINGS,
  type FleetDesiredValue,
  type McpServerConfig,
  type McpServers,
  ServerSettings,
  isMachineLocalMcpServer,
  mcpServerMissingSecrets,
  portablePolicyValue,
} from "@noli/contracts";

import { applyPolicySnapshot } from "./FleetPolicy.ts";
import {
  PORTABLE_POLICY_FIELDS,
  encodePolicyPointer,
  encodePolicySetting,
  parsePolicyPointer,
  policyFieldClass,
  validPolicyOperation,
} from "./policyFields.ts";

const policyOp = (key: string, desired: unknown, profile = "fleet") => ({
  domain: "fleet.policy" as const,
  key,
  payload: { profile, desired } as never,
});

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
    expect(
      validPolicyOperation(
        policyOp("/accountRouting", { mode: "set", value: { switchBack: "sometimes" } }),
      ),
    ).toBe(false);
  });

  it("keeps paths, project keys, credentials, secret sources, proxies and grants on the machine", () => {
    for (const name of [
      "worktreesDirectory",
      "previousWorktreesDirectories",
      "addProjectBaseDirectory",
      "projectSettingsOverrides",
      "projectScriptOverrides",
      "cloudSpeechCredentials",
      "secretProviders",
      "sourceControlHosts",
      "providerInstances",
      "textGenerators",
      "observability",
      "enableAgentBrowserAccess",
      "linkedEnvironmentsEnabled",
      "environmentName",
      "usagePriceOverrides",
    ]) {
      expect(policyFieldClass(`/${name}`)).toBe("local_only");
      expect(validPolicyOperation(policyOp(`/${name}`, { mode: "default" }))).toBe(false);
      expect(validPolicyOperation(policyOp(`/${name}`, { mode: "default" }, "machine:m1"))).toBe(
        false,
      );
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
