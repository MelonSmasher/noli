import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";

/** The production module script, compiled for the server and loaded from a data: URL. */
async function providerMark(): Promise<{ accountPlanLabel: (plan: string | null | undefined, kind?: string) => string }> {
  const source = await readFile(new URL("ProviderMark.svelte", import.meta.url), "utf8");
  const compiled = compile(source, { filename: "ProviderMark.svelte", generate: "server", dev: false }).js.code
    .replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote: string, specifier: string) => `from ${JSON.stringify(import.meta.resolve(specifier))}`);
  // The compiled production component is a runtime data: URL; no static import can name it.
  return import(`data:text/javascript;base64,${Buffer.from(compiled).toString("base64")}`);
}
const { accountPlanLabel } = await providerMark();

test("Claude's consumer lineup uses Anthropic's current names: Free, Pro, Max, Ultra", () => {
  for (const [plan, label] of [
    ["default_claude_free", "Free"],
    ["default_claude_pro", "Pro"],
    ["default_claude_max_5x", "Max"],
    ["default_claude_max_20x", "Ultra"],
    ["default_claude_max", "Max"],
    ["default_claude_ultra", "Ultra"],
    ["DEFAULT_CLAUDE_ULTRA", "Ultra"],
    ["claude_max_5x", "Max"],
    ["claude_max_20x", "Ultra"],
    // Plain subscription strings and `reported_plan`'s has_claude_max/has_claude_pro fallbacks.
    ["free", "Free"],
    ["pro", "Pro"],
    ["max", "Max"],
    ["ultra", "Ultra"],
    ["Max", "Max"],
    ["Pro", "Pro"],
  ] as const) expect(accountPlanLabel(plan, "subscription")).toBe(label);
});

test("Team and Enterprise keep their names and show the renamed usage tier", () => {
  for (const [plan, label] of [
    ["Team · team_tier_1 · default_claude_max_5x", "Team · Seat tier 1 · Max usage tier"],
    ["Team · team_tier_1 · default_claude_max_20x", "Team · Seat tier 1 · Ultra usage tier"],
    ["Team · default_claude_ultra", "Team · Ultra usage tier"],
    ["Team · default_claude_max", "Team · Max usage tier"],
    ["Enterprise · default_claude_max_5x", "Enterprise · Max usage tier"],
    ["Enterprise · default_claude_max_20x", "Enterprise · Ultra usage tier"],
    ["Enterprise · default_claude_ultra", "Enterprise · Ultra usage tier"],
    ["Team", "Team"],
    ["Enterprise", "Enterprise"],
    ["default_claude_team", "Team"],
    ["default_claude_enterprise", "Enterprise"],
  ] as const) expect(accountPlanLabel(plan, "subscription")).toBe(label);
});

test("unreported and other tiers are unchanged", () => {
  expect(accountPlanLabel(null, "subscription")).toBe("Subscription · tier not reported");
  expect(accountPlanLabel("default_claude_ai")).toBe("Tier not reported");
  expect(accountPlanLabel("default_claude_max_10x")).toBe("Max 10x");
  expect(accountPlanLabel("Team · default_claude_max_10x")).toBe("Team · 10x usage tier");
  expect(accountPlanLabel("plus")).toBe("Plus");
  expect(accountPlanLabel("api_key")).toBe("API Key");
});
