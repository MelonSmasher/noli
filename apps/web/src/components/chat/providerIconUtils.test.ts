import { resolveSubagentMetadata } from "@noli/client-runtime/state/subagent-display";
import { ProviderDriverKind, type ServerProvider } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  getDisplayModelName,
  getTriggerDisplayModelName,
  modelOnInstance,
  subagentModelId,
} from "./providerIconUtils";

const opencode = ProviderDriverKind.make("opencode");

describe("model names under a sub-provider", () => {
  const mistral = {
    slug: "mistral/mistral-5-nano",
    name: "Mistral 5 Nano",
    subProvider: "Mistral",
  };

  it("never shortens a model whose maker is also the sub-provider", () => {
    expect(getDisplayModelName(mistral)).toBe("Mistral 5 Nano");
    expect(getTriggerDisplayModelName(mistral, opencode)).toBe("Mistral 5 Nano");
    expect(getTriggerDisplayModelName({ ...mistral, shortName: "Nano" }, opencode)).toBe(
      "Mistral 5 Nano",
    );
    const provider = { driver: opencode, models: [mistral] } as unknown as ServerProvider;
    expect(resolveSubagentMetadata({ model: mistral.slug, provider })).toMatchObject({
      modelLabel: "Mistral 5 Nano",
    });
  });

  it("still drops a provider's name set apart from the model's", () => {
    expect(getDisplayModelName({ ...mistral, name: "Mistral: Large 3" })).toBe("Large 3");
    expect(
      getDisplayModelName({ slug: "acme/model-9", name: "Acme Model 9", subProvider: "Acme" }),
    ).toBe("Model 9");
  });
});

describe("the model an icon stands for", () => {
  it("is never another provider instance's", () => {
    const selection = { instanceId: "opencode", model: "mistral-5-nano" };
    expect(modelOnInstance(selection, "opencode")).toBe("mistral-5-nano");
    expect(modelOnInstance(selection, "codex")).toBeUndefined();
  });

  it("is the one a subagent ran, before the one it was given", () => {
    const given = { model: null, modelSelection: { model: "qwen3-max" } };
    expect(subagentModelId(given)).toBe("qwen3-max");
    expect(subagentModelId({ ...given, executedModel: "deepseek-v4" })).toBe("deepseek-v4");
    expect(subagentModelId({ model: null })).toBeUndefined();
  });
});
