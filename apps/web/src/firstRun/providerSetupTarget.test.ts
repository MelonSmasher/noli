import {
  EnvironmentId,
  ProviderDriverKind,
  ProviderInstanceId,
  type ServerProvider,
} from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { providerSetupTarget } from "./providerSetupTarget";

const environmentId = EnvironmentId.make("env-a");

const provider = (instanceId: string, driver: string): ServerProvider => ({
  instanceId: ProviderInstanceId.make(instanceId),
  driver: ProviderDriverKind.make(driver),
  enabled: true,
  installed: true,
  version: "1.0.0",
  status: "ready",
  auth: { status: "authenticated" },
  checkedAt: "2026-12-01T00:00:00.000Z",
  models: [],
  slashCommands: [],
  skills: [],
});

describe("providerSetupTarget", () => {
  it("sends a harness driver with no account to the Welcome page to add one", () => {
    expect(providerSetupTarget(environmentId, ProviderInstanceId.make("codex"), [])).toEqual({
      to: "/welcome",
      search: { setup: "codex" },
      hash: "agents:env-a",
    });
  });

  it("sends a harness driver that has an account to its row in Settings", () => {
    const codex = ProviderInstanceId.make("codex");
    expect(providerSetupTarget(environmentId, codex, [provider("account-1", "codex")])).toEqual({
      to: "/settings/providers",
      search: { environmentId, instanceId: codex },
    });
  });

  it("sends any other instance to Settings", () => {
    const instanceId = ProviderInstanceId.make("devReplay");
    expect(providerSetupTarget(environmentId, instanceId, [])).toEqual({
      to: "/settings/providers",
      search: { environmentId, instanceId },
    });
  });
});
