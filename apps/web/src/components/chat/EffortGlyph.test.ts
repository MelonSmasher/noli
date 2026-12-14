import { describe, expect, it } from "vite-plus/test";

import { effortRankForLevels } from "~/brand/effort";
import { resolveEffortGlyph } from "./EffortGlyph";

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

  const codex = descriptor(["low", "medium", "high", "xhigh", "max", "ultra"]);

  it("fills the scale up to the current level and leaves max and workflow levels off it", () => {
    for (const model of [claude, codex]) {
      expect(resolveEffortGlyph(model, "xhigh")).toEqual({
        count: 4,
        filled: 4,
        special: null,
        label: "Xhigh",
      });
    }
  });

  it("keeps OpenAI's Persistent named above the scale like Max", () => {
    const astra = descriptor(["low", "medium", "high", "xhigh", "persistent"]);
    expect(resolveEffortGlyph(astra, "xhigh")).toMatchObject({ count: 4, filled: 4 });
    expect(resolveEffortGlyph(astra, "persistent")).toEqual({
      count: 4,
      filled: 4,
      special: "Persistent",
      label: "Persistent",
    });
  });

  it("ranks the brain from empty at off to the rainbow at the top ordinary level", () => {
    const ranks = (ids: ReadonlyArray<string>) =>
      ids.map((id) => {
        const glyph = resolveEffortGlyph(descriptor(ids), id)!;
        return effortRankForLevels(glyph.count, glyph.filled);
      });
    expect(ranks(["off", "low", "medium", "high", "xhigh"])).toEqual([0, 2, 3, 5, 6]);
    expect(ranks(["high", "medium", "low", "none"])).toEqual([6, 4, 2, 0]);
  });
});
