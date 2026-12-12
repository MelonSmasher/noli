import { describe, expect, it } from "@effect/vitest";
import { ServerSettings } from "@noli/contracts";

import {
  PORTABLE_POLICY_FIELDS,
  encodePolicyPointer,
  parsePolicyPointer,
  policyApplication,
  policyFieldClass,
  portablePolicyValue,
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
      "mcpServers",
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
    expect(policyApplication("/newerSetting/part", { mode: "set", value: true }, new Set())).toBe(
      "keep",
    );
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

  it("applies a model selection only when its instance exists here", () => {
    const selection = { mode: "set", value: { instanceId: "codex-work", model: "gpt-5" } } as const;
    expect(policyApplication("/defaultModelSelection", selection, new Set(["codex-work"]))).toBe(
      "apply",
    );
    expect(policyApplication("/defaultModelSelection", selection, new Set())).toBe("keep");
    const favorites = { mode: "set", value: [{ provider: "claude-a", model: "opus" }] } as const;
    expect(policyApplication("/favorites", favorites, new Set(["codex-work"]))).toBe("keep");
    const preferences = { mode: "set", value: { "claude-a": { hiddenModels: [] } } } as const;
    expect(policyApplication("/providerModelPreferences", preferences, new Set(["claude-a"]))).toBe(
      "apply",
    );
    expect(policyApplication("/defaultModelSelection", { mode: "default" }, new Set())).toBe(
      "apply",
    );
    expect(policyApplication("/branchNamePrefix", { mode: "set", value: "team" }, new Set())).toBe(
      "apply",
    );
  });
});
