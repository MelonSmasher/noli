import { assert, describe, it } from "@effect/vitest";
import { type ModelSelection, ProviderDriverKind, ProviderInstanceId } from "@noli/contracts";

import { compileClaudeModelSelection } from "../claudeModelOptions.ts";
import { resolveProviderCatalog, type ModelManifestData } from "./ModelManifest.ts";
import {
  BUNDLED_CLAUDE_MODEL_CATALOG,
  type ClaudeModelCatalog,
  type ClaudeReportedModel,
  claudeEffortChangeKeepsCache,
  claudeReportedModels,
  formatClaudeVersionUpgradeMessage,
  getClaudeCatalogModelCapabilities,
  normalizeClaudeCatalogEffort,
  resolveClaudeCatalogApiModelId,
  resolveClaudeCatalogContextWindowTokens,
  resolveClaudeCatalogEffort,
  resolveClaudeModelCatalog,
  resolveClaudeModelsForVersion,
  resolveClaudeModelSlug,
  resolveClaudeUpdateRequiredModels,
  scopeClaudeModelCatalog,
  scopeClaudeUpgradeMessageToChannel,
  withClaudeCodeModelRoutes,
  withUnlistedClaudeModels,
} from "./ClaudeModelCatalog.ts";

const manifest = (): ModelManifestData => ({
  version: 1,
  currentModels: {},
  providers: {
    claudeAgent: {
      profiles: {
        synthetic: {
          capabilities: {
            optionDescriptors: [
              {
                id: "effort",
                label: "Reasoning",
                type: "select",
                options: [{ id: "extreme", label: "Extreme", isDefault: true }],
              },
              {
                id: "contextWindow",
                label: "Context Window",
                type: "select",
                options: [
                  { id: "large", label: "Large", isDefault: true },
                  { id: "small", label: "Small" },
                ],
              },
            ],
          },
          adapter: {
            claudeCode: {
              effortMap: { extreme: "high" },
              modelSuffixes: { contextWindow: { large: "[large]" } },
            },
          },
        },
      },
      models: [
        {
          slug: "claude-synthetic-next",
          name: "Claude Synthetic Next",
          aliases: ["synthetic"],
          status: "current",
          profile: "synthetic",
          adapter: { claudeCode: { minVersion: "3.2.0" } },
        },
      ],
    },
  },
});

const CLAUDE = ProviderDriverKind.make("claudeAgent");

const catalogFromManifest = (data: ModelManifestData) =>
  resolveClaudeModelCatalog(resolveProviderCatalog(data, CLAUDE) ?? undefined);

describe("Claude model catalog", () => {
  it("resolves capacity from selected options and fixed catalog windows without guessing custom models", () => {
    const source = manifest();
    const profile = source.providers!.claudeAgent!.profiles.synthetic!;
    const catalog = catalogFromManifest({
      ...source,
      providers: {
        claudeAgent: {
          ...source.providers!.claudeAgent!,
          profiles: {
            fixed: {
              capabilities: { optionDescriptors: [] },
              adapter: { claudeCode: { fixedContextWindowTokens: 64_000 } },
            },
            synthetic: {
              ...profile,
              adapter: { claudeCode: { contextWindowTokens: { large: 1_000_000, small: 32_000 } } },
            },
          },
          models: [
            ...source.providers!.claudeAgent!.models,
            {
              slug: "fixed",
              name: "Fixed",
              status: "current",
              profile: "fixed",
            },
          ],
        },
      },
    });
    const selection = { instanceId: ProviderInstanceId.make("claudeAgent"), model: "synthetic" };
    assert.equal(resolveClaudeCatalogContextWindowTokens(catalog, selection), 1_000_000);
    assert.equal(
      resolveClaudeCatalogContextWindowTokens(catalog, {
        ...selection,
        options: [{ id: "contextWindow", value: "small" }],
      }),
      32_000,
    );
    assert.equal(
      resolveClaudeCatalogContextWindowTokens(catalog, { ...selection, model: "fixed" }),
      64_000,
    );
    assert.isUndefined(
      resolveClaudeCatalogContextWindowTokens(catalog, { ...selection, model: "custom" }),
    );
  });

  it("filters models at runtime-version boundaries and derives the upgrade message", () => {
    const catalog = catalogFromManifest(manifest());
    assert.deepStrictEqual(resolveClaudeModelsForVersion(catalog, "3.1.9"), []);
    assert.deepStrictEqual(
      resolveClaudeModelsForVersion(catalog, "3.2.0").map((model) => model.slug),
      ["claude-synthetic-next"],
    );
    assert.deepStrictEqual(resolveClaudeUpdateRequiredModels(catalog, "3.1.9"), [
      { slug: "claude-synthetic-next", name: "Claude Synthetic Next", minVersion: "3.2.0" },
    ]);
    assert.deepStrictEqual(resolveClaudeUpdateRequiredModels(catalog, "3.2.0"), []);
    assert.strictEqual(
      formatClaudeVersionUpgradeMessage(catalog, "3.1.9"),
      "Claude Code v3.1.9 is too old for Claude Synthetic Next. Upgrade to v3.2.0 or newer to access it.",
    );
    // A Homebrew cask that still ships 3.1.9 cannot deliver the upgrade the check asked for.
    const probed = {
      version: "3.1.9",
      message: formatClaudeVersionUpgradeMessage(catalog, "3.1.9"),
      versionAdvisory: { latestVersion: "3.1.9", updateCommand: "brew upgrade --cask claude-code" },
    };
    assert.strictEqual(
      scopeClaudeUpgradeMessageToChannel(catalog, probed).message,
      "Claude Code v3.1.9 is too old for Claude Synthetic Next, which needs v3.2.0 or newer, but the claude-code Homebrew cask only has v3.1.9. Switch to the claude-code@latest cask: brew uninstall --cask claude-code && brew install --cask claude-code@latest",
    );
    assert.strictEqual(
      scopeClaudeUpgradeMessageToChannel(catalog, {
        ...probed,
        versionAdvisory: { latestVersion: "3.1.9", updateCommand: null },
      }).message,
      "Claude Code v3.1.9 is too old for Claude Synthetic Next, which needs v3.2.0 or newer, but the newest version this install can update to is v3.1.9. Install Claude Code another way or wait for a newer release.",
    );
    assert.strictEqual(
      scopeClaudeUpgradeMessageToChannel(catalog, {
        ...probed,
        versionAdvisory: { ...probed.versionAdvisory, latestVersion: "3.2.0" },
      }).message,
      probed.message,
    );
    // Claude Code before 2.1.321 does not know claude-fable-5-2 and runs it with a 200K window.
    assert.notInclude(
      resolveClaudeModelsForVersion(BUNDLED_CLAUDE_MODEL_CATALOG, "2.1.320").map(
        (model) => model.slug,
      ),
      "claude-fable-5-2",
    );
  });

  it("resolves aliases and declarative adapter mappings", () => {
    const base = manifest();
    const input: ModelManifestData = {
      ...base,
      providers: {
        ...base.providers,
        claudeAgent: {
          ...base.providers!.claudeAgent!,
          models: [
            {
              slug: "claude-synthetic-collision",
              name: "Claude Synthetic Collision",
              aliases: ["claude-synthetic-next"],
              status: "current",
            },
            ...base.providers!.claudeAgent!.models,
          ],
        },
      },
    };
    const catalog = catalogFromManifest(input);
    assert.strictEqual(resolveClaudeModelSlug(catalog, "synthetic"), "claude-synthetic-next");
    assert.strictEqual(
      resolveClaudeModelSlug(catalog, "claude-synthetic-next"),
      "claude-synthetic-next",
    );
    assert.strictEqual(normalizeClaudeCatalogEffort(catalog, "extreme", "synthetic"), "high");
    assert.strictEqual(
      resolveClaudeCatalogApiModelId(catalog, {
        instanceId: ProviderInstanceId.make("claudeAgent"),
        model: "synthetic",
      }),
      "claude-synthetic-next[large]",
    );
  });

  it("counts a configured gateway alias as reported even when it resolves to a catalog model", () => {
    const catalog = catalogFromManifest(manifest());
    const reported = [
      {
        value: "gateway/current[1m]",
        resolvedModel: "claude-synthetic-next",
        displayName: "Current",
        description: "",
      },
    ];

    assert.deepStrictEqual(claudeReportedModels(catalog, ["GATEWAY/current"], reported), {
      models: [],
      hasNonCatalogModels: true,
    });
    assert.deepStrictEqual(claudeReportedModels(catalog, [], reported), {
      models: [],
      hasNonCatalogModels: false,
    });
  });

  it("lists a modelPicker model that the family aliases resolve to", () => {
    // Claude Code 2.1.337 folds the picker row into opus/sonnet/haiku when ANTHROPIC_DEFAULT_*_MODEL names it.
    const reported = [
      { value: "default", resolvedModel: "codex-2/gpt-6.1-sol[1m]", displayName: "Default" },
      { value: "opus", resolvedModel: "codex-2/gpt-6.1-sol", displayName: "codex-2/gpt-6.1-sol" },
      { value: "sonnet", resolvedModel: "codex-2/gpt-6.1-sol", displayName: "codex-2/gpt-6.1-sol" },
      { value: "haiku", resolvedModel: "codex-2/gpt-6.1-sol", displayName: "codex-2/gpt-6.1-sol" },
      {
        value: "codex-2/gpt-6-astra",
        resolvedModel: "codex-2/gpt-6-astra",
        displayName: "codex-2/gpt-6-astra",
      },
    ].map((model) => ({ ...model, description: "" }));

    const slugs = claudeReportedModels(BUNDLED_CLAUDE_MODEL_CATALOG, [], reported).models.map(
      (model) => model.slug,
    );

    assert.include(slugs, "codex-2/gpt-6-astra");
    assert.include(slugs, "codex-2/gpt-6.1-sol");
  });

  it("offers Auto on every listed model with effort levels, and never sends it as one", () => {
    const catalog = catalogFromManifest(manifest());
    const effort = getClaudeCatalogModelCapabilities(catalog, "synthetic").optionDescriptors?.find(
      ({ id }) => id === "effort",
    );
    assert.deepStrictEqual(effort?.type === "select" ? effort.options.map(({ id }) => id) : [], [
      "auto",
      "extreme",
    ]);
    assert.isUndefined(normalizeClaudeCatalogEffort(catalog, "auto", "synthetic"));
  });

  // A model wrongly marked here loses its whole prompt cache each time Auto effort changes level.
  it("marks only the models whose effort changes keep the prompt cache", () => {
    const kept = [
      "claude-opus-5-5",
      "claude-opus-5-6[1m]",
      "claude-sonnet-5-6",
      "claude-haiku-5-5-20261001",
      "claude-fable-5-1",
      "claude-opus-6",
      "us.anthropic.claude-opus-5-6-v1",
    ];
    const lost = [
      "claude-opus-5",
      "claude-opus-5-20260101",
      "claude-fable-5",
      "claude-sonnet-5",
      "claude-sonnet-4-20250514",
      "claude-opus-4-8",
      "gateway/kimi-3",
    ];
    assert.deepStrictEqual([...kept, ...lost].filter(claudeEffortChangeKeepsCache), kept);
    const marked = BUNDLED_CLAUDE_MODEL_CATALOG.models.flatMap(({ model }) =>
      model.capabilities?.optionDescriptors?.some(
        (descriptor) => descriptor.type === "select" && descriptor.effortChangeKeepsCache === true,
      )
        ? [model.slug]
        : [],
    );
    assert.include(marked, "claude-opus-5-6");
    assert.notInclude(marked, "claude-opus-5");
  });

  it("offers and applies the options Claude Code reports for a model the manifest lacks", () => {
    const row = (value: string, efforts: ClaudeReportedModel["supportedEffortLevels"]) => ({
      value: "opus",
      resolvedModel: value,
      displayName: "Opus",
      description: "",
      supportsEffort: true,
      supportedEffortLevels: efforts ?? [],
      supportsFastMode: true,
    });
    const optionsOf = (reported: ReturnType<typeof row>) =>
      claudeReportedModels(BUNDLED_CLAUDE_MODEL_CATALOG, [], [reported]).models.flatMap(
        (model) =>
          model.capabilities?.optionDescriptors?.map((descriptor) =>
            descriptor.type === "select"
              ? descriptor.options.map((option) => option.id).join(" ")
              : descriptor.id,
          ) ?? [],
      );
    const newer = row("claude-synthetic-98-7", ["low", "xhigh"]);

    assert.deepStrictEqual(optionsOf(newer), [
      "auto default low xhigh ultrathink",
      "ultracode",
      "fastMode",
    ]);
    assert.notInclude(optionsOf(row("claude-synthetic-98-7", ["low", "max"])), "ultracode");
    assert.deepStrictEqual(optionsOf(row("gateway/synthetic", ["low", "xhigh"])), [
      "auto default low xhigh",
    ]);

    const routed = withUnlistedClaudeModels(BUNDLED_CLAUDE_MODEL_CATALOG, [], [newer]);
    const compile = (effort: string) =>
      compileClaudeModelSelection(
        {
          instanceId: ProviderInstanceId.make("claudeAgent"),
          model: "claude-synthetic-98-7",
          options: [
            { id: "effort", value: effort },
            { id: "ultracode", value: true },
          ],
        },
        routed,
      );
    assert.deepInclude(compile("xhigh"), {
      apiModelId: "claude-synthetic-98-7",
      effort: "xhigh",
      settings: { fastMode: false, ultracode: true },
    });
    for (const unsent of ["auto", "default", "ultrathink"]) {
      assert.isUndefined(compile(unsent).effort);
    }
    assert.strictEqual(compile("ultrathink").promptEffort, "ultrathink");
    // The user's own entry for the model keeps its options, so the reported ones stay out.
    assert.strictEqual(
      withUnlistedClaudeModels(BUNDLED_CLAUDE_MODEL_CATALOG, ["claude-synthetic-98-7"], [newer]),
      BUNDLED_CLAUDE_MODEL_CATALOG,
    );
  });

  it("keeps the modelPicker label of a model the family aliases resolve to", () => {
    // Claude Code 2.1.352 lists the alias rows first, then the labeled modelPicker row for the same id.
    const reported = [
      { value: "default", resolvedModel: "acme/route[1m]", displayName: "Default (recommended)" },
      { value: "opus", resolvedModel: "acme/route[1m]", displayName: "acme/route[1m]" },
      { value: "sonnet", resolvedModel: "acme/route[1m]", displayName: "acme/route[1m]" },
      { value: "haiku", resolvedModel: "acme/route[1m]", displayName: "acme/route[1m]" },
      { value: "acme/route[1m]", resolvedModel: "acme/route[1m]", displayName: "route · gateway" },
    ].map((model) => ({ ...model, description: "" }));

    const route = claudeReportedModels(BUNDLED_CLAUDE_MODEL_CATALOG, [], reported).models.find(
      (model) => model.slug.startsWith("acme/route"),
    );

    assert.strictEqual(route?.name, "route · gateway");
  });

  it.each([
    ["synthetic", "gateway/current", ["synthetic"], true],
    ["synthetic", "gateway/current", [], false],
    ["sonnet", "gateway/current", ["sonnet"], false],
  ])(
    "checks gateway inventory for %s resolving to %s with custom models %j",
    (value, resolvedModel, customModels, hasNonCatalogModels) => {
      const catalog =
        value === "sonnet" ? BUNDLED_CLAUDE_MODEL_CATALOG : catalogFromManifest(manifest());
      const reported = [{ value, resolvedModel, displayName: "", description: "" }];

      assert.strictEqual(
        claudeReportedModels(catalog, customModels, reported).hasNonCatalogModels,
        hasNonCatalogModels,
      );
    },
  );

  it("appends custom models with their own descriptors and keeps bare slugs opaque", () => {
    const catalog = scopeClaudeModelCatalog(catalogFromManifest(manifest()), [
      "synthetic",
      {
        slug: "claude-custom-tuned",
        name: "Tuned",
        capabilities: {
          optionDescriptors: [
            {
              id: "effort",
              label: "Reasoning",
              type: "select",
              options: [
                { id: "gentle", label: "Gentle", isDefault: true },
                { id: "brutal", label: "Brutal" },
                { id: "ultracode", label: "Ultracode" },
              ],
            },
          ],
        },
      },
    ]);

    assert.strictEqual(resolveClaudeModelSlug(catalog, "synthetic"), "synthetic");
    assert.isUndefined(resolveClaudeCatalogEffort(catalog, "synthetic", "extreme"));
    assert.strictEqual(resolveClaudeCatalogEffort(catalog, "synthetic", "max"), "max");
    assert.strictEqual(normalizeClaudeCatalogEffort(catalog, "max", "synthetic"), "max");

    assert.strictEqual(
      resolveClaudeCatalogEffort(catalog, "claude-custom-tuned", "brutal"),
      "brutal",
    );
    assert.strictEqual(
      resolveClaudeCatalogEffort(catalog, "claude-custom-tuned", "bogus"),
      "gentle",
    );
    assert.deepStrictEqual(
      getClaudeCatalogModelCapabilities(catalog, "claude-custom-tuned").optionDescriptors?.map(
        ({ id, type }) => `${id}:${type}`,
      ),
      ["effort:select", "ultracode:boolean"],
    );
    assert.strictEqual(
      normalizeClaudeCatalogEffort(catalog, "brutal", "claude-custom-tuned"),
      "brutal",
    );
    assert.strictEqual(
      resolveClaudeCatalogApiModelId(catalog, {
        instanceId: ProviderInstanceId.make("claudeAgent"),
        model: "claude-custom-tuned",
        options: [{ id: "effort", value: "brutal" }],
      }),
      "claude-custom-tuned",
    );
    assert.deepStrictEqual(
      resolveClaudeModelsForVersion(catalog, "3.2.0").map((model) => model.slug),
      ["claude-synthetic-next", "claude-custom-tuned"],
    );
  });

  // Rows Claude Code 2.1.310 reports from initialization for each configuration.
  it("sends the model id Claude Code reports when it serves a catalog model under another id", () => {
    const apiModel = (
      catalog: ClaudeModelCatalog,
      model: string,
      options?: ModelSelection["options"],
    ) =>
      resolveClaudeCatalogApiModelId(catalog, {
        instanceId: ProviderInstanceId.make("claudeAgent"),
        model,
        ...(options ? { options } : {}),
      });

    // Bedrock with ANTHROPIC_DEFAULT_*_MODEL and an availableModels allowlist of their ids.
    const configuredBedrock = withClaudeCodeModelRoutes(BUNDLED_CLAUDE_MODEL_CATALOG, [
      { value: "default", resolvedModel: "global.anthropic.claude-opus-5-5" },
      { value: "sonnet", resolvedModel: "global.anthropic.claude-sonnet-5-5[1m]" },
      { value: "opus", resolvedModel: "global.anthropic.claude-opus-5-5" },
      { value: "haiku", resolvedModel: "global.anthropic.claude-haiku-5-5" },
    ]);
    assert.strictEqual(apiModel(configuredBedrock, "claude-haiku-5-5"), "haiku");
    assert.strictEqual(apiModel(configuredBedrock, "haiku-5.5"), "haiku");
    assert.strictEqual(apiModel(configuredBedrock, "claude-sonnet-5-5"), "sonnet");
    assert.strictEqual(apiModel(configuredBedrock, "claude-opus-5-5"), "opus");
    assert.strictEqual(apiModel(configuredBedrock, "claude-opus-5"), "claude-opus-5");

    // Bedrock with no model settings: Claude Code's `haiku` is Haiku 4.5 there.
    const defaultBedrock = withClaudeCodeModelRoutes(BUNDLED_CLAUDE_MODEL_CATALOG, [
      {
        value: "us.anthropic.claude-opus-4-6-v1",
        resolvedModel: "us.anthropic.claude-opus-4-6-v1",
      },
      {
        value: "us.anthropic.claude-opus-4-6-v1[1m]",
        resolvedModel: "us.anthropic.claude-opus-4-6-v1[1m]",
      },
      { value: "haiku", resolvedModel: "us.anthropic.claude-haiku-4-5-20251001-v1:0" },
    ]);
    assert.strictEqual(
      apiModel(defaultBedrock, "claude-opus-4-6", [{ id: "contextWindow", value: "1m" }]),
      "us.anthropic.claude-opus-4-6-v1[1m]",
    );
    assert.strictEqual(
      apiModel(defaultBedrock, "claude-opus-4-6", [{ id: "contextWindow", value: "200k" }]),
      "us.anthropic.claude-opus-4-6-v1",
    );
    assert.strictEqual(apiModel(defaultBedrock, "claude-haiku-4-5"), "haiku");
    assert.strictEqual(apiModel(defaultBedrock, "claude-haiku-5-5"), "claude-haiku-5-5");

    // First-party ids already are what Claude Code runs, even when an alias points elsewhere.
    const firstParty = withClaudeCodeModelRoutes(BUNDLED_CLAUDE_MODEL_CATALOG, [
      { value: "default", resolvedModel: "claude-opus-5-5" },
      { value: "opus", resolvedModel: "claude-opus-5-5" },
      { value: "claude-fable-5-1[1m]", resolvedModel: "claude-fable-5-1[1m]" },
      { value: "haiku", resolvedModel: "claude-haiku-4-5-20251001" },
    ]);
    assert.strictEqual(firstParty, BUNDLED_CLAUDE_MODEL_CATALOG);
  });
});
