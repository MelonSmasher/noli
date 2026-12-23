import { describe, expect, it } from "vite-plus/test";

import { resolveEffortGlyph } from "./runEffort";

const descriptor = (ids: ReadonlyArray<string>, promptInjectedValues?: ReadonlyArray<string>) => ({
  id: "effort",
  label: "Reasoning",
  type: "select" as const,
  options: ids.map((id) => ({ id, label: id[0]!.toUpperCase() + id.slice(1) })),
  ...(promptInjectedValues ? { promptInjectedValues } : {}),
});

describe("resolveEffortGlyph", () => {
  const claude = descriptor(
    ["low", "medium", "high", "xhigh", "max", "ultracode", "ultrathink"],
    ["ultrathink"],
  );

  const codex = descriptor(["low", "medium", "high", "xhigh", "max", "ultra", "persistent"]);

  it("fills the scale up to the current level and leaves max and workflow levels off it", () => {
    for (const model of [claude, codex]) {
      // Max owns the rainbow, so Xhigh stays below it, as in old Noli.
      expect(resolveEffortGlyph(model, "xhigh")).toEqual({
        count: 4,
        filled: 4,
        rank: 5,
        special: null,
        label: "Xhigh",
      });
      expect(resolveEffortGlyph(model, "max")).toMatchObject({ rank: 6, special: "Max" });
    }
    expect(resolveEffortGlyph(claude, "ultrathink")).toMatchObject({ rank: 6 });
    expect(resolveEffortGlyph(descriptor(["low", "high", "default"]), "default")).toMatchObject({
      rank: 0,
      special: "Default",
    });
  });

  it("keeps OpenAI's Persistent named above the scale like Max", () => {
    const astra = descriptor(["low", "medium", "high", "xhigh", "persistent"]);
    expect(resolveEffortGlyph(astra, "xhigh")).toMatchObject({ count: 4, filled: 4 });
    expect(resolveEffortGlyph(astra, "persistent")).toEqual({
      count: 4,
      filled: 4,
      rank: 6,
      special: "Persistent",
      label: "Persistent",
    });
  });

  it("keeps Auto off the scale and names it, so every level ranks as the status bar ranks it", () => {
    const auto = descriptor(["auto", "low", "medium", "high", "xhigh", "max"]);
    expect(resolveEffortGlyph(auto, "high")).toMatchObject({ count: 4, filled: 3, rank: 4 });
    expect(resolveEffortGlyph(auto, "auto")).toMatchObject({ rank: 0, special: "Auto" });
  });

  it("keeps OpenCode's default variant off the scale, so its levels still rank by name", () => {
    const opencode = descriptor(["noli:default", "low", "high", "max"]);
    expect(resolveEffortGlyph(opencode, "high")).toMatchObject({ rank: 4, special: null });
    expect(resolveEffortGlyph(opencode, "noli:default")).toMatchObject({ rank: 0 });
  });

  it("ranks known levels by name on any scale, and spreads unknown names by position", () => {
    const ranks = (ids: ReadonlyArray<string>) =>
      ids.map((id) => resolveEffortGlyph(descriptor(ids), id)!.rank);
    expect(ranks(["off", "low", "medium", "high", "xhigh"])).toEqual([0, 2, 3, 4, 5]);
    expect(ranks(["minimal", "low", "medium", "high", "xhigh"])).toEqual([1, 2, 3, 4, 5]);
    expect(ranks(["high", "medium", "low", "none"])).toEqual([4, 3, 2, 0]);
    expect(ranks(["quick", "deep", "deeper"])).toEqual([2, 4, 6]);
  });
});
