import {
  AccountId,
  accountInstanceId,
  AuthProvidersManageScope,
  EnvironmentId,
  ProjectId,
  ProviderInstanceId,
  type ServerSettings,
} from "@noli/contracts";
import { DEFAULT_UNIFIED_SETTINGS } from "@noli/contracts/settings";
import { describe, expect, it } from "vite-plus/test";

import {
  buildProviderEnvironmentOptions,
  buildProviderInstanceOverridePatch,
  resolveRemoteOperateAccess,
  resolveSelectedProviderEnvironmentId,
  textGenerationSelectionAfterDisable,
} from "./ProviderSettingsPanel.logic";

describe("textGenerationSelectionAfterDisable", () => {
  const settingsInstance = ProviderInstanceId.make("acp_work");
  const accountInstance = accountInstanceId(AccountId.make("6f1d3c2b-8a4e-4f5d-9c7b-0e1a2b3c4d5e"));

  it("resets text generation when the instance it runs on, entry or account, is turned off", () => {
    for (const instanceId of [settingsInstance, accountInstance]) {
      expect(
        textGenerationSelectionAfterDisable({
          instanceId,
          wasEnabled: true,
          enabled: false,
          textGenerationInstanceId: instanceId,
        }),
      ).toEqual(DEFAULT_UNIFIED_SETTINGS.textGenerationModelSelection);
    }
  });

  it("leaves it alone for another instance, an instance already off, or one turned back on", () => {
    const keep = [
      { wasEnabled: true, enabled: false, textGenerationInstanceId: settingsInstance },
      { wasEnabled: false, enabled: false, textGenerationInstanceId: accountInstance },
      { wasEnabled: false, enabled: true, textGenerationInstanceId: accountInstance },
    ];
    for (const input of keep) {
      expect(
        textGenerationSelectionAfterDisable({ instanceId: accountInstance, ...input }),
      ).toBeUndefined();
    }
  });
});

describe("buildProviderInstanceOverridePatch", () => {
  const projectId = ProjectId.make("project-a");
  const instanceId = ProviderInstanceId.make("codex_work");

  it("writes the same choice to every checkout of the project", () => {
    const siblingId = ProjectId.make("project-a-worktree");
    const settings: Pick<ServerSettings, "projectSettingsOverrides"> = {
      projectSettingsOverrides: {
        [siblingId]: { newWorktreesStartFromOrigin: true },
      },
    };

    expect(
      buildProviderInstanceOverridePatch(settings, [projectId, siblingId], instanceId, false),
    ).toEqual({
      [projectId]: { providerInstances: { [instanceId]: { enabled: false } } },
      [siblingId]: {
        newWorktreesStartFromOrigin: true,
        providerInstances: { [instanceId]: { enabled: false } },
      },
    });
  });

  it("sends providerInstances: {} explicitly when clearing the last instance override leaves other keys", () => {
    const settings: Pick<ServerSettings, "projectSettingsOverrides"> = {
      projectSettingsOverrides: {
        [projectId]: {
          newWorktreesStartFromOrigin: true,
          providerInstances: { [instanceId]: { enabled: true } },
        },
      },
    };

    expect(
      buildProviderInstanceOverridePatch(settings, [projectId], instanceId, undefined),
    ).toEqual({
      [projectId]: { newWorktreesStartFromOrigin: true, providerInstances: {} },
    });
  });
});

describe("remote operate access", () => {
  it("accepts the orchestration grant from a server that predates providers:manage", () => {
    expect(
      resolveRemoteOperateAccess({
        session: { authenticated: true, scopes: ["orchestration:operate"] },
        isPending: false,
        hasError: false,
      }),
    ).toBe("granted");
  });
  it("derives access from the environment session's granted scopes", () => {
    expect(
      resolveRemoteOperateAccess({
        session: { authenticated: true, scopes: [AuthProvidersManageScope] },
        isPending: false,
        hasError: false,
      }),
    ).toBe("granted");
    expect(
      resolveRemoteOperateAccess({
        session: { authenticated: true, scopes: ["orchestration:read"] },
        isPending: false,
        hasError: false,
      }),
    ).toBe("denied");
    expect(
      resolveRemoteOperateAccess({
        session: { authenticated: false },
        isPending: false,
        hasError: false,
      }),
    ).toBe("denied");
  });
});

describe("buildProviderEnvironmentOptions", () => {
  it("orders pinned environments ahead of the primary and unpinned environments", () => {
    const primary = EnvironmentId.make("env-primary");
    const alpha = EnvironmentId.make("env-alpha");
    const zeta = EnvironmentId.make("env-zeta");
    const beta = EnvironmentId.make("env-beta");

    const ordered = buildProviderEnvironmentOptions(
      [
        { environmentId: alpha, label: "Alpha" },
        { environmentId: primary, label: "Primary" },
        { environmentId: zeta, label: "Zeta", pinned: true },
        { environmentId: beta, label: "Beta", pinned: true },
      ],
      primary,
    );

    expect(ordered.map((env) => env.environmentId)).toEqual([beta, zeta, primary, alpha]);
    // Implicit selection ignores pin order so pinning does not silently switch the active server.
    expect(resolveSelectedProviderEnvironmentId(ordered, null, null)).toBe(alpha);
  });
});
