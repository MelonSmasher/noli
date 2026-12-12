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

const policy = Schema.decodeSync(RoutingPolicy)({
  fallbackModels: [{ instanceId: "codex", model: "gpt-mini" }],
  roles: { review: { instanceId: "claudeAgent", model: "claude-opus" } },
});

describe("roleView", () => {
  const view = roleView(
    { fallbackModelSelection: { instanceId: codex, model: "gpt" }, accountRouting: policy },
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
        {
          providerInstanceId: codex,
          model: "gpt-mini",
          providerName: "Any Codex account",
          modelName: null,
        },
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
        fallbackModelSelection: { instanceId: claude, model: "claude-opus" },
        accountRouting: policy,
      },
      providers,
    );
    expect(own.roles.find((entry) => entry.name === "review")?.fallbacks).toEqual([
      {
        providerInstanceId: codex,
        model: "gpt-mini",
        providerName: "Any Codex account",
        modelName: null,
      },
    ]);
  });
});
