import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";
import type { Component } from "svelte";
import { render } from "svelte/server";
import { CLAUDE_STAR_PATH, PROVIDER_MARKS, svgMarkup, type ProviderMarkName } from "@melonsmasher/noli-presentation/brand";

/** The production component and module script, compiled for the server and loaded from a data: URL. */
async function providerMark(): Promise<{ default: Component<{ provider?: string; label?: string; size?: number; bare?: boolean }>; accountPlanLabel: (plan: string | null | undefined, kind?: string) => string }> {
  const source = await readFile(new URL("ProviderMark.svelte", import.meta.url), "utf8");
  const compiled = compile(source, { filename: "ProviderMark.svelte", generate: "server", dev: false }).js.code
    .replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote: string, specifier: string) => `from ${JSON.stringify(import.meta.resolve(specifier))}`);
  // The compiled production component is a runtime data: URL; no static import can name it.
  return import(`data:text/javascript;base64,${Buffer.from(compiled).toString("base64")}`);
}
const { default: ProviderMark, accountPlanLabel } = await providerMark();

/** Which mark the component draws for a `provider` key, read back from its markup. */
function drawn(provider: string): ProviderMarkName | null {
  const body = render(ProviderMark, { props: { provider } }).body;
  if (body.includes(`d="${CLAUDE_STAR_PATH}"`)) return "claude";
  const marks = Object.entries(PROVIDER_MARKS).filter(([name]) => name !== "claude");
  return (marks.find(([, mark]) => body.includes(encodeURIComponent(svgMarkup(mark))))?.[0] ?? null) as ProviderMarkName | null;
}

test("every mark name draws its own mark", () => {
  for (const name of Object.keys(PROVIDER_MARKS)) expect(drawn(name), name).toBe(name as ProviderMarkName);
});

test("alias keys: Codex sign-ins draw Codex, never OpenAI; compatible endpoints draw the neutral endpoint mark", () => {
  for (const [provider, mark] of [
    ["codex", "codex"], ["codex_device", "codex"], ["noli-codex", "codex"], ["openai-codex", "codex"],
    ["open_ai", "openai"], ["OpenAI", "openai"],
    ["anthropic", "anthropic"], ["claude", "claude"],
    ["open_ai_compatible", "endpoint"], ["OpenAI compatible", "endpoint"], ["custom", "endpoint"],
    ["google_gemini", "gemini"], ["gemini_cli", "gemini"], ["Gemini CLI", "gemini"],
    ["xai", "grok"], ["kimi_ai", "kimi"],
    ["opencode_go", "opencode"], ["OpenCode Zen · pay-as-you-go", "opencode"], ["OpenCode Go · subscription", "opencode"],
    ["mistral_ai", "mistral"], ["mistralai", "mistral"], ["alibaba", "qwen"],
  ] as const) expect(drawn(provider), provider).toBe(mark);
});

test("unknown keys draw no mark", () => {
  for (const provider of ["acme", "constructor", "", "Anthropic, OpenAI"]) {
    expect(drawn(provider), provider).toBeNull();
    expect(render(ProviderMark, { props: { provider } }).body).toContain("·");
  }
});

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
