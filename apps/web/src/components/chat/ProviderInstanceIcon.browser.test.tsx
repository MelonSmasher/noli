import { ProviderDriverKind } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import "~/index.css";
import { render } from "../../../test/render";
import { modelMakerIcon } from "./modelMakerIcon";
import { ProviderInstanceIcon } from "./ProviderInstanceIcon";

const mount = async (driver: string, model?: string) => {
  const screen = await render(
    <ProviderInstanceIcon
      driverKind={ProviderDriverKind.make(driver)}
      displayName="Work"
      model={model}
      showBadge
      badgeText="WK"
    />,
  );
  const paths = [...screen.container.querySelectorAll("path")].map((path) =>
    path.getAttribute("d"),
  );
  return { screen, paths, text: screen.container.textContent };
};
const mark = (model: string) => modelMakerIcon(model)!.paths[0]!.d;

describe("ProviderInstanceIcon", () => {
  it("shows the maker of the model it stands for, and the provider's logo otherwise", async () => {
    const maker = await mount("opencode", "mistral/mistral-5-nano");
    await using _maker = maker.screen;
    expect(maker.paths).toEqual([mark("mistral-5-nano")]);

    const provider = await mount("opencode");
    await using _provider = provider.screen;
    expect(provider.paths).not.toContain(mark("mistral-5-nano"));

    // A maker without a mark here keeps the provider's logo.
    const other = await mount("opencode", "claude-opus-5-6");
    await using _other = other.screen;
    expect(other.paths).toEqual(provider.paths);
  });

  it("replaces a custom endpoint's name tile, whose account tab then tells it apart", async () => {
    const maker = await mount("openaiCompatible", "qwen3-32b");
    await using _maker = maker.screen;
    expect(maker.paths).toEqual([mark("qwen3-32b")]);
    expect(maker.text).toBe("WK");
  });
});
