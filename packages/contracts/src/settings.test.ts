import { describe, expect, it } from "vite-plus/test";
import * as Schema from "effect/Schema";

import { fallbackModelChain } from "./accountRouting.ts";
import { DEFAULT_READ_ALOUD_SETTINGS } from "./readAloud.ts";
import { AccountId, accountInstanceId } from "./accounts.ts";
import { type CommandId, ProjectId } from "./baseSchemas.ts";
import { ProviderDriverKind, ProviderInstanceId } from "./providerInstance.ts";
import {
  ANTIGRAVITY_AUTH_METHODS,
  AntigravitySettings,
  ClientSettingsSchema,
  ClaudeSettings,
  CodexSettings,
  DEFAULT_SERVER_SETTINGS,
  requiredScopesForProjectMutation,
  resolveIdleCompaction,
  resolveProjectProviderInstanceEnabled,
  resolveProviderInstanceEnabled,
  resolveReportedProviderEnabled,
  ServerSettings,
  ServerSettingsPatch,
  withIdleCompaction,
} from "./settings.ts";

const decodeClientSettings = Schema.decodeUnknownSync(ClientSettingsSchema);
const encodeClientSettings = Schema.encodeSync(ClientSettingsSchema);
const decodeServerSettings = Schema.decodeUnknownSync(ServerSettings);
const decodeCodexSettings = Schema.decodeUnknownSync(CodexSettings);
const decodeServerSettingsPatch = Schema.decodeUnknownSync(ServerSettingsPatch);
const encodeServerSettings = Schema.encodeSync(ServerSettings);
const encodeServerSettingsPatch = Schema.encodeSync(ServerSettingsPatch);
const decodeClaudeSettings = Schema.decodeUnknownSync(ClaudeSettings);
const decodeAntigravitySettings = Schema.decodeSync(AntigravitySettings);

describe("storage cleanup settings", () => {
  it("keeps cleanup disabled for existing installations", () => {
    expect(decodeServerSettings({}).worktreeCleanup).toBeNull();
    expect(decodeServerSettings({}).storageCleanup).toEqual({
      worktreeAfterDays: null,
      worktreeSettledAfterDays: null,
      worktreeOnMerge: false,
      worktreeOnDelete: false,
      worktreeUnchanged: false,
      worktreeKeepWhen: "uncommitted-changes",
      browserArtifactsAfterDays: null,
      logsAfterDays: null,
    });
  });

  it("decodes older custom rules with the default local-file policy", () => {
    const settings = decodeServerSettings({
      worktreeCleanup: {
        mode: "custom",
        rules: {
          worktreeAfterDays: 8,
          worktreeOnMerge: false,
          worktreeOnDelete: false,
          worktreeUnchanged: false,
        },
      },
    });
    expect(settings.worktreeCleanup).toMatchObject({
      rules: { worktreeKeepWhen: "uncommitted-changes" },
    });
    expect(
      decodeServerSettingsPatch({ storageCleanup: { worktreeKeepWhen: "tracked-changes" } }),
    ).toEqual({ storageCleanup: { worktreeKeepWhen: "tracked-changes" } });
    expect(() =>
      decodeServerSettingsPatch({ storageCleanup: { worktreeKeepWhen: "unknown" } }),
    ).toThrow();
  });
});

describe("settings from before Noli owned the homes", () => {
  it("still decode, and their home paths, setup mode and environment are dropped", () => {
    const settings = decodeServerSettings({
      providerInstances: {
        codex: {
          driver: "codex",
          environment: [
            { name: "CODEX_HOME", value: "~/.codex" },
            { name: "OPENAI_API_KEY", sensitive: true, value: "", secret: { provider: "p" } },
          ],
          config: {
            setupMode: "existing",
            homePath: "~/.codex",
            shadowHomePath: "~/.codex-noli/personal",
            launchArgs: "--verbose",
          },
        },
        claudeAgent: { driver: "claudeAgent", config: { homePath: "~/.claude" } },
      },
    });
    const codex = settings.providerInstances[ProviderInstanceId.make("codex")];
    expect(codex).toEqual({
      driver: "codex",
      config: {
        setupMode: "existing",
        homePath: "~/.codex",
        shadowHomePath: "~/.codex-noli/personal",
        launchArgs: "--verbose",
      },
    });
    expect(decodeCodexSettings(codex?.config)).toEqual({
      enabled: true,
      launchArgs: "--verbose",
      customModels: [],
    });
    // A retired managed ChatGPT instance still decodes, as a plain Codex instance.
    expect(decodeCodexSettings({ setupMode: "managed" })).toEqual({
      enabled: true,
      launchArgs: "",
      customModels: [],
    });
    expect(
      decodeClaudeSettings(
        settings.providerInstances[ProviderInstanceId.make("claudeAgent")]?.config,
      ),
    ).not.toHaveProperty("homePath");
  });

  it("offers no Gemini Enterprise sign-in and reads a saved one as a Google account", () => {
    expect(ANTIGRAVITY_AUTH_METHODS.map((method) => method.value)).not.toContain("oauth-business");
    expect(
      decodeAntigravitySettings({
        authMethod: "oauth-business",
        gcpProject: "proj",
        gcpLocation: "us-central1",
      }).authMethod,
    ).toBe("oauth-personal");
  });
});

describe("custom model settings", () => {
  const capabilities = {
    optionDescriptors: [
      {
        id: "effort",
        label: "Reasoning",
        type: "select",
        options: [{ id: "high", label: "High", isDefault: true }],
      },
    ],
  };

  it("accepts legacy bare slugs alongside full entries", () => {
    const decoded = decodeClaudeSettings({
      customModels: ["bare-slug", { slug: "named", name: "Named", capabilities }],
    });
    expect(decoded.customModels).toEqual([
      "bare-slug",
      { slug: "named", name: "Named", capabilities },
    ]);
  });
});

describe("resolveIdleCompaction", () => {
  it("lets a Claude instance override the global default", () => {
    const settings = decodeServerSettings({
      idleCompaction: "off",
      providerInstances: {
        claude_work: { driver: "claudeAgent", config: { idleCompaction: "onReturn" } },
        claude_personal: { driver: "claudeAgent" },
      },
    });
    expect(resolveIdleCompaction(settings, ProviderInstanceId.make("claude_work"))).toBe(
      "onReturn",
    );
    expect(resolveIdleCompaction(settings, ProviderInstanceId.make("claude_personal"))).toBe("off");
    expect(resolveIdleCompaction(settings, ProviderInstanceId.make("claudeAgent"))).toBe("off");
  });

  it("keeps the legacy switch a boolean, as shipped clients decode it", () => {
    const encode = Schema.encodeSync(Schema.toCodecJson(ServerSettings));
    for (const mode of ["onReturn", "beforeCacheExpires", "off"] as const) {
      const encoded = encode(withIdleCompaction(DEFAULT_SERVER_SETTINGS, mode)) as {
        readonly compactIdleThreads: unknown;
        readonly idleCompaction: unknown;
      };
      expect(encoded.compactIdleThreads).toBe(mode === "beforeCacheExpires");
      expect(encoded.idleCompaction).toBe(mode);
    }
  });
});

describe("ClientSettings quit confirmation", () => {
  it.each([
    [true, "hold"],
    [false, "direct"],
  ] as const)("migrates the legacy %s value to %s", (legacyValue, mode) => {
    const settings = decodeClientSettings({ confirmQuit: legacyValue });

    expect(settings.confirmQuit).toBe(mode);
    expect(encodeClientSettings(settings).confirmQuit).toBe(mode);
  });
});

describe("provider enabled defaults", () => {
  it("resolves instance enabled state with explicit false winning", () => {
    const cursor = ProviderDriverKind.make("cursor");
    const codex = ProviderDriverKind.make("codex");
    expect(resolveProviderInstanceEnabled({ driver: cursor, config: {} })).toBe(false);
    expect(resolveProviderInstanceEnabled({ driver: codex, config: {} })).toBe(true);
    expect(
      resolveProviderInstanceEnabled({ driver: ProviderDriverKind.make("ollama"), config: {} }),
    ).toBe(true);
    expect(resolveProviderInstanceEnabled({ driver: cursor, enabled: true, config: {} })).toBe(
      true,
    );
    expect(resolveProviderInstanceEnabled({ driver: codex, enabled: false, config: {} })).toBe(
      false,
    );
    expect(resolveProviderInstanceEnabled({ driver: cursor, config: { enabled: true } })).toBe(
      true,
    );
    expect(
      resolveProviderInstanceEnabled({ driver: cursor, enabled: true, config: { enabled: false } }),
    ).toBe(false);
    expect(
      resolveProviderInstanceEnabled({ driver: codex, enabled: false, config: { enabled: true } }),
    ).toBe(false);
  });
});

describe("ServerSettings.sourceControlWritingStyle", () => {
  it.each([
    { legacy: "", mode: "repo_conventions", customInstructions: "" },
    {
      legacy: "  Prefer concise wording.\nKeep issue references.  ",
      mode: "custom",
      customInstructions: "Prefer concise wording.\nKeep issue references.",
    },
  ])("normalizes legacy writing style $legacy in snapshots only", ({ legacy, ...expected }) => {
    const style = { ...expected, followChangeRequestTemplates: true };
    for (const [input, normalized] of [
      [{ sourceControlWritingStyle: legacy }, { sourceControlWritingStyle: style }],
      [
        { projectSettingsOverrides: { project: { sourceControlWritingStyle: legacy } } },
        { projectSettingsOverrides: { project: { sourceControlWritingStyle: style } } },
      ],
    ] as const) {
      const settings = decodeServerSettings(input);
      expect(settings).toMatchObject(normalized);
      expect(encodeServerSettings(settings)).toMatchObject(normalized);
      expect(() => decodeServerSettingsPatch(input)).toThrow();
    }
  });
});

describe("ServerSettings project overrides across versions", () => {
  it("sends back an override key from a newer server when an older client edits the entry", () => {
    const projectId = ProjectId.make("project-a");
    // As an older client reads a newer server's settings, with one key it does not know.
    const entry = decodeServerSettings({
      projectSettingsOverrides: {
        [projectId]: { defaultAutoPull: true, addedByNewerServer: { mode: "kept" } },
      },
    }).projectSettingsOverrides[projectId];

    const sent = encodeServerSettingsPatch({
      projectSettingsOverrides: { [projectId]: { ...entry, defaultAutoPull: false } },
    });

    expect(decodeServerSettingsPatch(sent).projectSettingsOverrides?.[projectId]).toEqual({
      defaultAutoPull: false,
      addedByNewerServer: { mode: "kept" },
    });
  });
});

describe("resolveReportedProviderEnabled", () => {
  const instanceId = ProviderInstanceId.make("grok");
  const projectId = ProjectId.make("project-a");
  const grok = { driver: ProviderDriverKind.make("grok"), enabled: true };
  const settings: ServerSettings = {
    ...DEFAULT_SERVER_SETTINGS,
    providerInstances: { [instanceId]: grok },
  };
  // Older servers omit `availability`.
  const live = {
    instanceId,
    driver: "grok",
    enabled: true,
    installed: true,
    auth: { status: "authenticated" },
  };

  it("keeps a legacy Grok an older server still runs selectable", () => {
    expect(resolveReportedProviderEnabled(settings, null, live)).toBe(true);
    expect(
      resolveReportedProviderEnabled(settings, null, { ...live, auth: { status: "unknown" } }),
    ).toBe(true);
    expect(
      resolveReportedProviderEnabled(settings, null, {
        ...live,
        auth: { status: "unauthenticated" },
      }),
    ).toBe(false);
    expect(
      resolveReportedProviderEnabled(settings, null, {
        ...live,
        installed: false,
        availability: "unavailable",
      }),
    ).toBe(false);
  });

  it("still honors every off switch for a live legacy Grok", () => {
    const off = (instance: ServerSettings["providerInstances"][ProviderInstanceId]) =>
      resolveReportedProviderEnabled(
        { ...settings, providerInstances: { [instanceId]: instance } },
        null,
        live,
      );
    expect(off({ ...grok, enabled: false })).toBe(false);
    expect(off({ driver: grok.driver, config: { enabled: false } })).toBe(false);
    expect(
      resolveReportedProviderEnabled(
        {
          ...settings,
          projectSettingsOverrides: {
            [projectId]: { providerInstances: { [instanceId]: { enabled: false } } },
          },
        },
        projectId,
        live,
      ),
    ).toBe(false);
  });
});

describe("resolveProjectProviderInstanceEnabled", () => {
  const projectId = "project-a" as ProjectId;
  const instanceId = ProviderInstanceId.make("codex_work");

  it("lets a project disable an instance the machine enabled", () => {
    const settings: ServerSettings = {
      ...DEFAULT_SERVER_SETTINGS,
      providerInstances: {
        [instanceId]: { driver: ProviderDriverKind.make("codex"), enabled: true },
      },
      projectSettingsOverrides: {
        [projectId]: { providerInstances: { [instanceId]: { enabled: false } } },
      },
    };
    expect(resolveProjectProviderInstanceEnabled(settings, projectId, instanceId)).toBe(false);
  });

  it("enables an account's instance, which settings never list, unless the project turns it off", () => {
    const accountInstance = accountInstanceId(
      AccountId.make("6f1c2d3e-4a5b-4c6d-8e9f-0a1b2c3d4e5f"),
    );
    expect(
      resolveProjectProviderInstanceEnabled(DEFAULT_SERVER_SETTINGS, projectId, accountInstance),
    ).toBe(true);
    const settings: ServerSettings = {
      ...DEFAULT_SERVER_SETTINGS,
      projectSettingsOverrides: {
        [projectId]: { providerInstances: { [accountInstance]: { enabled: false } } },
      },
    };
    expect(resolveProjectProviderInstanceEnabled(settings, projectId, accountInstance)).toBe(false);
  });

  it("keeps an account's instance on when its settings entry only holds other fields", () => {
    // Antigravity is off by default as a driver; turning on usage access writes such an entry.
    const accountInstance = accountInstanceId(
      AccountId.make("6f1c2d3e-4a5b-4c6d-8e9f-0a1b2c3d4e5f"),
    );
    const antigravity = ProviderDriverKind.make("antigravity");
    const withEntry = (enabled?: boolean): ServerSettings => ({
      ...DEFAULT_SERVER_SETTINGS,
      providerInstances: {
        [accountInstance]: { driver: antigravity, ...(enabled === undefined ? {} : { enabled }) },
      },
    });
    expect(resolveProjectProviderInstanceEnabled(withEntry(), projectId, accountInstance)).toBe(
      true,
    );
    expect(
      resolveProjectProviderInstanceEnabled(withEntry(false), projectId, accountInstance),
    ).toBe(false);
  });
});

describe("requiredScopesForProjectMutation", () => {
  it("adds the settings scope only when a mutation carries scripts", () => {
    const projectId = "project-1" as ProjectId;
    const commandId = "command-1" as CommandId;
    expect(
      requiredScopesForProjectMutation({ type: "project.update", commandId, projectId }),
    ).toEqual(["orchestration:operate"]);
    expect(
      requiredScopesForProjectMutation({
        type: "project.update",
        commandId,
        projectId,
        scripts: [],
      }),
    ).toEqual(["orchestration:operate", "settings:write"]);
  });
});

describe("server model preferences", () => {
  it("distinguishes unmigrated lists from deliberately cleared lists", () => {
    expect(decodeServerSettings({})).toMatchObject({
      favorites: null,
      providerModelPreferences: null,
    });
    const input = { favorites: [], providerModelPreferences: {} };
    expect(encodeServerSettings(decodeServerSettings(input))).toMatchObject(input);
    expect(decodeServerSettingsPatch(input)).toEqual(input);
  });
});

it.each(["chatgpt", "openai"])(
  "disables retired %s read aloud without resetting other preferences",
  (provider) => {
    const settings = decodeClientSettings({
      speechCorrectionWord: "correct",
      readAloud: {
        ...DEFAULT_READ_ALOUD_SETTINGS,
        provider,
        speed: 1.25,
        backgroundPlayback: false,
      },
    });
    expect(settings.readAloud).toEqual({
      ...DEFAULT_READ_ALOUD_SETTINGS,
      provider: "off",
      speed: 1.25,
      backgroundPlayback: false,
    });
    expect(settings.speechCorrectionWord).toBe("correct");
  },
);

describe("ServerSettings.accountRouting, the routing policy", () => {
  it("defaults to Your order, no API-key fallback, moving on limits and outages only, and no automatic selection", () => {
    expect(decodeServerSettings({}).accountRouting).toEqual({
      schedules: {},
      apiKeyFallback: false,
      fallbackModels: [],
      switchWhen: { limitReached: true, unavailable: true, overloaded: false },
      switchBack: "when_available",
      roles: {},
      prewalk: { auto: "off" },
      autoEffort: { forNewThreads: false, maxEffort: "xhigh" },
    });
    expect(decodeServerSettings({}).autoEffortEnabled).toBe(false);
  });

  it("decodes the account routing settings saved before the policy grew", () => {
    const fallback = { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5.4" };
    const settings = decodeServerSettings({
      fallbackModelSelection: fallback,
      accountRouting: { schedules: { claudeAgent: "balanced" }, apiKeyFallback: true },
    });
    expect(settings.accountRouting).toMatchObject({
      schedules: { claudeAgent: "balanced" },
      apiKeyFallback: true,
      switchBack: "when_available",
      roles: {},
    });
    expect(fallbackModelChain(settings)).toEqual([fallback]);
  });

  it("drops the per-provider switches and Auto model saved before Auto effort moved to Labs", () => {
    const { accountRouting, autoEffortEnabled } = decodeServerSettings({
      accountRouting: {
        autoEffort: { enabled: { codex: true }, maxEffort: "high" },
        autoModel: { forNewThreads: true },
      },
    });
    expect(autoEffortEnabled).toBe(false);
    expect(accountRouting.autoEffort).toEqual({ forNewThreads: false, maxEffort: "high" });
    expect(accountRouting).not.toHaveProperty("autoModel");
  });

  it("decodes the Lowest cost schedule", () => {
    expect(
      decodeServerSettings({ accountRouting: { schedules: { codex: "lowest_cost" } } })
        .accountRouting.schedules,
    ).toEqual({ codex: "lowest_cost" });
  });

  it("keeps role models and the rest of the fallback chain", () => {
    const judge = { instanceId: ProviderInstanceId.make("claudeAgent"), model: "claude-haiku-4-5" };
    const next = { instanceId: ProviderInstanceId.make("antigravity"), model: "gemini-3-flash" };
    const settings = decodeServerSettings({
      accountRouting: {
        fallbackModels: [next],
        switchWhen: { overloaded: true },
        switchBack: "never",
        roles: { judge },
      },
    });
    expect(settings.accountRouting.switchWhen).toEqual({
      limitReached: true,
      unavailable: true,
      overloaded: true,
    });
    expect(settings.accountRouting.roles).toEqual({ judge });
    expect(fallbackModelChain(settings)).toEqual([next]);
    expect(() => decodeServerSettings({ accountRouting: { switchBack: "next_turn" } })).toThrow();
  });
});
