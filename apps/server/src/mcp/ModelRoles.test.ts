import { ProviderInstanceId, RoutingPolicy } from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Schema from "effect/Schema";

import { roleView } from "./ModelRoles.ts";

const claude = ProviderInstanceId.make("claudeAgent");
const codex = ProviderInstanceId.make("codex");
const providers = [
  {
    instanceId: claude,
    displayName: "Any Claude account",
    models: [{ slug: "claude-opus", name: "Claude Opus" }],
  },
  { instanceId: codex, displayName: "Any Codex account", models: [{ slug: "gpt", name: "GPT" }] },
] as unknown as Parameters<typeof roleView>[1];

const decodePolicy = Schema.decodeSync(RoutingPolicy);
const policy = decodePolicy({
  fallbackModels: [{ instanceId: "codex", model: "gpt-mini" }],
  roles: { review: { instanceId: "claudeAgent", model: "claude-opus" } },
});

const gptMini = {
  providerInstanceId: codex,
  model: "gpt-mini",
  providerName: "Any Codex account",
  modelName: null,
};

describe("roleView", () => {
  const view = roleView(
    {
      defaultModelSelection: { instanceId: claude, model: "claude-opus" },
      fallbackModelSelection: { instanceId: codex, model: "gpt" },
      accountRouting: policy,
    },
    providers,
  );
  const role = (name: string) => view.roles.find((entry) => entry.name === name)!;

  it("names a configured role's selection and the thread fallback chain after it", () => {
    expect(role("review")).toEqual({
      name: "review",
      label: "Review",
      configured: true,
      selection: {
        providerInstanceId: claude,
        model: "claude-opus",
        providerName: "Any Claude account",
        modelName: "Claude Opus",
      },
      fallbacks: [
        {
          providerInstanceId: codex,
          model: "gpt",
          providerName: "Any Codex account",
          modelName: "GPT",
        },
        gptMini,
      ],
    });
  });

  it("keeps unconfigured council seats and the judge empty instead of the default model", () => {
    for (const name of ["judge", "council-1", "council-2", "council-3"]) {
      expect(role(name)).toMatchObject({ configured: false, selection: null, fallbacks: [] });
    }
    expect(view.roles.map((entry) => entry.label)).toEqual([
      "Judge",
      "Review",
      "Council 1",
      "Council 2",
      "Council 3",
    ]);
  });

  it("leaves the role's own model out of its fallbacks", () => {
    const own = roleView(
      {
        defaultModelSelection: null,
        fallbackModelSelection: { instanceId: claude, model: "claude-opus" },
        accountRouting: policy,
      },
      providers,
    );
    expect(own.roles.find((entry) => entry.name === "review")?.fallbacks).toEqual([gptMini]);
  });

  it("runs an unset review on the main model, unless the main model is Auto", () => {
    const unset = decodePolicy({
      fallbackModels: [{ instanceId: "codex", model: "gpt-mini" }],
    });
    const inherited = roleView(
      {
        defaultModelSelection: { instanceId: codex, model: "gpt" },
        fallbackModelSelection: null,
        accountRouting: unset,
      },
      providers,
    );
    expect(inherited.roles.find((entry) => entry.name === "review")).toEqual({
      name: "review",
      label: "Review",
      configured: true,
      inheritedFrom: "default",
      selection: {
        providerInstanceId: codex,
        model: "gpt",
        providerName: "Any Codex account",
        modelName: "GPT",
      },
      fallbacks: [gptMini],
    });
  });

  it("lists the judge's own fallback, not the threads' chain", () => {
    const judged = (autoEffort: object) =>
      roleView(
        {
          defaultModelSelection: null,
          fallbackModelSelection: { instanceId: codex, model: "gpt" },
          accountRouting: decodePolicy({
            roles: { judge: { instanceId: "claudeAgent", model: "claude-opus" } },
            autoEffort,
          }),
        },
        providers,
      ).roles.find((entry) => entry.name === "judge")?.fallbacks;
    expect(judged({})).toEqual([]);
    expect(judged({ judgeFallback: { instanceId: "codex", model: "gpt-mini" } })).toEqual([
      gptMini,
    ]);
  });

  it("gives a set council seat no fallbacks, so two seats never share a model", () => {
    const seated = roleView(
      {
        defaultModelSelection: null,
        fallbackModelSelection: { instanceId: codex, model: "gpt" },
        accountRouting: decodePolicy({
          fallbackModels: [{ instanceId: "codex", model: "gpt-mini" }],
          roles: { "council-1": { instanceId: "claudeAgent", model: "claude-opus" } },
        }),
      },
      providers,
    );
    const seat = seated.roles.find((entry) => entry.name === "council-1");
    expect(seat).toMatchObject({ configured: true, fallbacks: [] });
    expect(seat).not.toHaveProperty("inheritedFrom");
  });
});
