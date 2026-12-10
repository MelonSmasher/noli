import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import type { AccountQuotaView, AccountView, ModelOption, Money, Project, RequestPage, UsageOverview, UsagePoint, UsageProject, UsageRow, UsageTotals } from "@melonsmasher/noli-contracts";

interface Seed {
  activeTab: "usage" | "costs" | "comparison";
  dimension: "model" | "project" | "account";
  overview: UsageOverview | null;
  series: UsagePoint[];
  rows: UsageRow[];
  fleetRows: UsageRow[];
  projectMetadata: UsageProject[];
  failed: { overview?: string; series?: string; rows?: string; fleetRows?: string };
  filling: { series: boolean; rows: boolean; fleetRows: boolean };
  recent: RequestPage | null;
  showRecent: boolean;
}

/** Render the production markup with the section state a load would have published. */
async function usageView() {
  let source = await readFile(new URL("UsageView.svelte", import.meta.url), "utf8");
  for (const [name, declaration] of [
    ["activeTab", 'let activeTab = $state<(typeof TABS)[number]["id"]>("usage");'],
    ["dimension", "let dimension = $state<Dimension>(\"model\");"],
    ["overview", "let overview = $state<UsageOverview | null>(null);"],
    ["series", "let series = $state<UsagePoint[]>([]);"],
    ["rows", "let rows = $state<UsageRow[]>([]);"],
    ["fleetRows", "let fleetRows = $state<UsageRow[]>([]);"],
    ["projectMetadata", "let projectMetadata = $state.raw<UsageProject[]>([]);"],
    ["failed", "let failed = $state<{ overview?: string; series?: string; rows?: string; fleetRows?: string }>({});"],
    ["filling", "let filling = $state({ series: false, rows: false, fleetRows: false });"],
    ["recent", "let recent = $state<RequestPage | null>(null);"],
    ["showRecent", "let showRecent = $state(false);"],
  ] as const) {
    if (!source.includes(declaration)) throw new Error(`Missing UsageView state: ${name}`);
    source = source.replace(declaration, `let ${name} = $state(seed.${name});`);
  }
  source = source.replace("const viewId = $props.id();", "let { seed } = $props();\n  const viewId = \"usage-test\";");
  const module = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
  const component = module("export default function Component() {}");
  const ribbonSource = await readFile(new URL("usage/FleetRibbon.svelte", import.meta.url), "utf8");
  const ribbon = module(compile(ribbonSource, { filename: "FleetRibbon.svelte", generate: "server", dev: false }).js.code
    .replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote: string, specifier: string) => `from ${JSON.stringify(import.meta.resolve(specifier))}`));
  const provider = module(compile(await readFile(new URL("gateway/ProviderMark.svelte", import.meta.url), "utf8"), { filename: "ProviderMark.svelte", generate: "server", dev: false }).js.code
    .replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote: string, specifier: string) => `from ${JSON.stringify(import.meta.resolve(specifier))}`));
  const projectIcon = module(compile(await readFile(new URL("usage/UsageProjectIcon.svelte", import.meta.url), "utf8"), { filename: "UsageProjectIcon.svelte", generate: "server", dev: false }).js.code
    .replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote: string, specifier: string) => `from ${JSON.stringify(specifier === "$lib/badge" ? import.meta.resolve("../badge") : specifier === "../Icon.svelte" ? component : import.meta.resolve(specifier))}`));
  const imports: Record<string, string> = {
    "svelte": import.meta.resolve("svelte"),
    "svelte/internal/server": import.meta.resolve("svelte/internal/server"),
    "$lib/api": module("export class UiError extends Error {}"),
    // Checkouts come from `globalThis.usageCheckouts`: [machine, server ID, project][].
    "$lib/store.svelte": module('export const THIS_DEVICE = "this-device"; const checkouts = () => globalThis.usageCheckouts ?? []; export const store = { machines: [], get servers() { return { "this-device": { info: { model_catalogs: { default: { models: globalThis.usageModels ?? [] } } } }, ...Object.fromEntries(checkouts().map(([machine, server]) => [machine, { info: { server_id: server } }])) }; }, get projects() { return checkouts().map(([machineId, , project]) => ({ machineId, key: `${machineId}/${project.id}`, project })); }, isConnected: () => true, machineLabel: id => id };'),
    "$lib/gateway.svelte": module(`export const gatewayFor = () => ({ accounts: globalThis.usageAccounts ?? null });`),
    "./gateway/policy-form": import.meta.resolve("./gateway/policy-form"),
    "$lib/usage-page": import.meta.resolve("../usage-page"),
    "$lib/usage-projects": new URL("../usage-projects.ts", import.meta.url).href,
    "@melonsmasher/noli-presentation/brand": import.meta.resolve("@melonsmasher/noli-presentation/brand"),
    "@melonsmasher/noli-presentation/metrics": import.meta.resolve("@melonsmasher/noli-presentation/metrics"),
    "$lib/format": module("export const relativeTime = () => 'now';"),
    "$lib/roving": module("export const roving = () => {};"),
    "./usage/UsageChart.svelte": component,
    "./usage/UsageProjectIcon.svelte": projectIcon,
    "./usage/FleetRibbon.svelte": ribbon,
    "./usage/TokenComposition.svelte": component,
    "./usage/ModelComparison.svelte": component,
    "./gateway/CreditBalances.svelte": component,
    "./gateway/QuotaWindows.svelte": component,
    "./gateway/RateLimitStatus.svelte": component,
    "./gateway/CheckNow.svelte": component,
    "./gateway/UsageChecksOff.svelte": component,
    "$lib/rate-limit": import.meta.resolve("../rate-limit"),
    "./gateway/ProviderMark.svelte": provider,
  };
  for (const name of ["Skeleton", "ProgressLine", "StateMessage"]) {
    const loadingSource = await readFile(new URL(`loading/${name}.svelte`, import.meta.url), "utf8");
    imports[`./loading/${name}.svelte`] = module(compile(loadingSource, { filename: `${name}.svelte`, generate: "server", dev: false }).js.code
      .replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote: string, specifier: string) => `from ${JSON.stringify(import.meta.resolve(specifier))}`));
  }
  const compiled = compile(source, { filename: "UsageView.svelte", generate: "server", dev: false }).js.code
    .replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote: string, specifier: string) => {
      if (!imports[specifier]) throw new Error(`Unresolved UsageView import: ${specifier}`);
      return `from ${JSON.stringify(imports[specifier])}`;
    });
  // The compiled production component has a runtime data: URL, so no static import can name it.
  const view = (await import(module(compiled))).default;
  return (seed: Partial<Seed>) => render(view, {
    props: { seed: { activeTab: "usage", dimension: "model", overview: null, series: [], rows: [], fleetRows: [], projectMetadata: [], failed: {}, filling: { series: false, rows: false, fleetRows: false }, recent: null, showRecent: false, ...seed } },
  }).body;
}

const renderView = usageView();
const totals = (requests: number): UsageTotals => {
  const token = { value: requests * 1000, quality: "reported" as const, completeness: "complete" as const };
  const money = { usd: requests / 100, quality: "reported" as const, completeness: "complete" as const };
  return {
    interval: { resolution: "hour", start_ms: 0, end_ms: 7 * 86_400_000 }, requests, attempts: requests, failures: 0,
    input: token, output: token, cache_read: token, cache_write: token, reasoning: token,
    api_charges_usd: money, subscription_value_usd: money, ttft_p50_ms: 512, latency_p50_ms: 1024,
  };
};
const overview: UsageOverview = {
  totals: totals(40),
  plan_savings: { accounts: 0, api_equivalent_usd: { usd: 0, quality: "reported", completeness: "complete" }, configured_plan_cost_usd: null, value_ratio: null, missing_price_accounts: [], uses_fleet_prices: true, account_selection_complete: true },
  quota: [], freshness: [],
};
const series: UsagePoint[] = [{ start_ms: 0, totals: totals(40) }];
const rows: UsageRow[] = [{ key: "model-a", label: "Model A", totals: totals(40) }];
const section = (html: string, testid: string) => {
  const match = html.match(new RegExp(`<section[^>]*data-testid="${testid}"[^>]*>([\\s\\S]*?)</section>`));
  if (!match) throw new Error(`Missing UsageView section: ${testid}`);
  return match[1]!;
};

test("a slow overview does not hide the chart and breakdown that already answered", async () => {
  const html = (await renderView)({ series, rows });
  expect(section(html, "usage-trend")).not.toContain('role="alert"');
  expect(html).toContain("Model A");
});

test("a failed breakdown keeps the overview and chart", async () => {
  const html = (await renderView)({ overview, series, failed: { rows: "Breakdown failed" } });
  expect(section(html, "period-consumption")).toContain("tokens");
  expect(section(html, "period-consumption")).toContain("Requests");
  expect(section(html, "usage-trend")).not.toContain('role="alert"');
  expect(html).toContain('data-testid="breakdown-error"');
  expect(html).toContain("Breakdown failed");
  expect(html).not.toContain("Nothing recorded for this period.");
});

test("a failed overview keeps the chart, breakdown and machine ribbons sections", async () => {
  const html = (await renderView)({ series, rows, failed: { overview: "Overview failed", fleetRows: "Machines failed" } });
  expect(section(html, "period-consumption")).toContain("Overview failed");
  expect(html).toContain('data-testid="fleet-error"');
  expect(section(html, "usage-trend")).not.toContain('role="alert"');
  expect(html).toContain("Model A");
  expect(html).toContain("Plan limits can't be read right now.");
});

test("a failed chart shows its own error while every other section renders", async () => {
  const html = (await renderView)({ overview, rows, failed: { series: "Series failed" } });
  expect(section(html, "usage-trend")).toContain("Series failed");
  expect(section(html, "period-consumption")).toContain("tokens");
  expect(html).toContain("Model A");
});

// The reported case: no API charges, about $6,449 of plan usage at API prices, part of it unpriced.
const dollars = (usd: number, quality: Money["quality"] = "reported"): Money => ({ usd, quality, completeness: "complete" });
const costed = (requests: number, api: Money, plan: Money): UsageTotals => ({ ...totals(requests), api_charges_usd: api, subscription_value_usd: plan });
const planOnly = costed(900, dollars(0), dollars(6449.35, "partial"));
const costOverview: UsageOverview = { ...overview, totals: planOnly };
const machines: UsageRow[] = [
  { key: "studio", label: "Studio", totals: costed(600, dollars(0), dollars(4000.1, "partial")) },
  { key: "laptop", label: "Laptop", totals: costed(300, dollars(0), dollars(2449.25)) },
];
const text = (html: string) => html.replace(/<!--[^>]*-->/g, "").replace(/<[^>]*>/g, "");

test("the Costs headline and each machine chip show API charges plus plan usage at API prices", async () => {
  const html = (await renderView)({ activeTab: "costs", overview: costOverview, fleetRows: machines });
  const headline = html.match(/<h2[^>]*data-testid="cost-totals"[^>]*>([\s\S]*?)<\/h2>/);
  expect(headline).not.toBeNull();
  expect(text(headline![1]!)).toBe("$6,449.35");
  expect(section(html, "period-consumption")).toContain("API charges plus plan usage at API prices in the last 7 days");
  const chips = [...html.matchAll(/<button[^>]*class="chip[ "][^>]*>([\s\S]*?)<\/button>/g)].map(match => text(match[1]!));
  expect(chips).toEqual(["All machines", "Studio$4,000.10", "Laptop$2,449.25"]);
  expect(html).not.toContain("$0.00 API charges");
});

test("Costs drops the partial plus and says some costs aren't known yet where an amount is partial", async () => {
  const html = (await renderView)({ activeTab: "costs", overview: costOverview, fleetRows: machines, rows: machines });
  expect(text(html)).not.toMatch(/\$[\d,.]+\+/);
  expect(html).toMatch(/data-testid="cost-totals"[^>]*data-tooltip="Some costs aren't known yet"[^>]*aria-label="\$6,449\.35\. Some costs aren't known yet"/);
  expect(html).toContain('aria-label="Studio, $4,000.10. Some costs aren\'t known yet"');
  expect(html).not.toContain('aria-label="Laptop, ');
  expect(html).toMatch(/<dd[^>]*data-tooltip="Some costs aren't known yet" aria-label="\$6,449\.35\. Some costs aren't known yet"[^>]*>\$6,449\.35<\/dd>/);
  expect(html).toContain('aria-label="Studio: $0.00 API charges, $4,000.10 plan usage at API prices. Some costs aren\'t known yet"');
  expect(html).toContain('aria-label="Laptop: $0.00 API charges, $2,449.25 plan usage at API prices"');
});

test("Costs ranks the breakdown by the combined total, then requests, then name", async () => {
  const rows: UsageRow[] = [
    { key: "api", label: "API heavy", totals: costed(5, dollars(2), dollars(0)) },
    { key: "plan", label: "Plan heavy", totals: costed(5, dollars(0), dollars(10)) },
    { key: "zeta", label: "Zeta tie", totals: costed(5, dollars(0.5), dollars(0.5)) },
    { key: "busy", label: "Busy tie", totals: costed(50, dollars(0.75), dollars(0.25)) },
    { key: "alpha", label: "Alpha tie", totals: costed(5, dollars(0.5), dollars(0.5)) },
  ];
  const html = (await renderView)({ activeTab: "costs", overview: costOverview, rows });
  const order = [...html.matchAll(/<span class="name[ "][^>]*>([^<]*)<\/span>/g)].map(match => match[1]);
  expect(order).toEqual(["Plan heavy", "API heavy", "Busy tie", "Alpha tie", "Zeta tie"]);
});

test("an unpriced API total beside a zero plan amount shows a dash, not $0.00, on the headline and chips", async () => {
  // Unpriced API attempts: unknown API charges and a complete, not-applicable plan zero.
  const unpriced = costed(12, { usd: null, quality: "unknown", completeness: "complete" }, { usd: 0, quality: "estimated", completeness: "complete" });
  const html = (await renderView)({ activeTab: "costs", overview: { ...overview, totals: unpriced }, fleetRows: [{ key: "studio", label: "Studio", totals: unpriced }, machines[1]!] });
  const headline = html.match(/<h2[^>]*data-testid="cost-totals"[^>]*>([\s\S]*?)<\/h2>/);
  expect(text(headline![1]!)).toBe("—");
  const chips = [...html.matchAll(/<button[^>]*class="chip[ "][^>]*>([\s\S]*?)<\/button>/g)].map(match => text(match[1]!));
  expect(chips).toContain("Studio—");
});

test("recent charges carry the partial note as persistent text, not only a hover tooltip", async () => {
  const request = (api: Money, plan: Money): RequestPage["rows"][number] => ({
    at_ms: 0, thread_label: "Thread", model_label: "claude-opus-5-5", account_label: "Claude", machine_label: "Studio",
    status_label: "Done", attempts: [], totals: costed(1, api, plan),
  });
  const recent: RequestPage = { rows: [request(dollars(1.25, "partial"), dollars(0)), request(dollars(0), dollars(2.5))] };
  const html = (await renderView)({ activeTab: "costs", overview: costOverview, rows: machines, recent, showRecent: true });
  const stats = [...html.replace(/<!--[^>]*-->/g, "").matchAll(/<span class="request-stat[^"]*"[^>]*>([\s\S]*?<\/small>(?:<span class="visually-hidden[^"]*"[^>]*>[^<]*<\/span>)?)<\/span>/g)].map(match => text(match[1]!));
  // What a screen reader reads for each amount, with no hover.
  expect(stats).toEqual(["$1.25API charges. Some costs aren't known yet", "$0.00at API prices", "$0.00API charges", "$2.50at API prices"]);
});

test("Projects shows one row per repository across machines, named as in the project picker", async () => {
  const project = (id: string, name: string, key: string): Project => ({ id, name, repository: { key } } as Project);
  // The SSR store stub reads its checkouts from this global (see `usageView`).
  const seam = globalThis as { usageCheckouts?: [string, string, Project][] };
  seam.usageCheckouts = [
    ["laptop", "server-laptop", project("a", "noli", "git.example/team/noli")],
    ["studio", "server-studio", project("b", "noli", "git.example/team/noli")],
    ["studio", "server-studio", project("c", "panoptes", "git.example/team/panoptes")],
  ];
  try {
    const rows: UsageRow[] = [
      { key: JSON.stringify(["server-studio", "b"]), label: "Project · studio", totals: totals(30) },
      { key: JSON.stringify(["server-laptop", "a"]), label: "noli", totals: totals(5) },
      { key: JSON.stringify(["server-studio", "c"]), label: "Project · studio", totals: totals(20) },
    ];
    const html = (await renderView)({ overview, dimension: "project", rows });
    const shown = [...html.matchAll(/role="group" aria-label="([^"]*)"/g)].map(match => match[1]);
    expect(shown).toEqual(["noli: 140k tokens, 35 requests, 35 attempts", "panoptes: 80k tokens, 20 requests, 20 attempts"]);
  } finally {
    delete seam.usageCheckouts;
  }
});

// #177: names and marks come from the answering server's catalog-backed row
// identity, never this client's picker catalog, so every machine shows the same.
test("Usage and Costs name model rows honestly: catalog names, alias rows, unresolved requests and the ledger key", async () => {
  const seam = globalThis as { usageModels?: ModelOption[] };
  // A picker catalog that would mislabel the historical alias row; it must be ignored.
  seam.usageModels = [{ id: "default", name: "Claude Opus 5.5", provider: "Anthropic", reasoning: true, thinking_levels: [] }];
  const rows: UsageRow[] = [
    { key: "default", label: "default", providers: ["anthropic"], totals: totals(9) },
    { key: "claude-fable-5", label: "claude-fable-5", name: "Claude Fable 5", providers: ["anthropic"], totals: totals(8) },
    { key: "claude-haiku-4-5", label: "claude-haiku-4-5", name: "Claude Haiku 4.5", providers: ["anthropic", "opencode"], totals: totals(7) },
    { key: "claude-haiku-4-5-20251001", label: "claude-haiku-4-5-20251001", name: "Claude Haiku 4.5", providers: ["anthropic"], totals: totals(6) },
    { key: "opus[1m]", label: "opus[1m]", providers: ["anthropic"], totals: totals(5) },
    { key: "zen-mystery", label: "zen-mystery", providers: ["opencode"], totals: totals(4) },
    { key: "", label: "", totals: totals(3) },
  ];
  try {
    for (const activeTab of ["usage", "costs"] as const) {
      const html = (await renderView)({ activeTab, overview, rows });
      const breakdown = html.match(new RegExp(`<ol[^>]*data-testid="${activeTab}-breakdown"[^>]*>([\\s\\S]*?)</ol>`))![1]!.replace(/<!--[^>]*-->/g, "");
      const shown = breakdown.split("<li").slice(1).map(item => ({
        tooltip: item.match(/class="row-identity[^"]*" data-tooltip="([^"]*)"/)![1]!.replaceAll("&#39;", "'").replaceAll("&quot;", '"').replaceAll("&amp;", "&"),
        name: item.match(/class="name[^"]*"[^>]*>([^<]*)</)![1]!,
        detail: item.match(/class="row-provider[^"]*"[^>]*>([^<]*)</)?.[1] ?? null,
        unresolved: /class="name[^"]*\bunresolved\b/.test(item),
        mark: /class="mark[ "]/.test(item),
        claude: /class="vector[ "]/.test(item),
      }));
      expect(shown.map(row => row.name)).toEqual([
        "Claude Code default (alias)", "Claude Fable 5", "Claude Haiku 4.5", "Claude Haiku 4.5", "Claude Code opus[1m] (alias)", "zen-mystery", "Model not resolved",
      ]);
      expect(html).not.toContain("Claude Opus 5.5");
      // Rows are never merged by name; alike names show their ledger key.
      expect(shown.map(row => row.detail)).toEqual([null, null, "claude-haiku-4-5", "claude-haiku-4-5-20251001", null, null, null]);
      expect(new Set(shown.map(row => `${row.name}\0${row.detail}`)).size).toBe(rows.length);
      expect(shown.map(row => row.tooltip)).toEqual([
        "Recorded under Claude Code's default shortcut; the exact model was not recorded · default",
        "Claude Fable 5 · claude-fable-5",
        "Claude Haiku 4.5 · claude-haiku-4-5",
        "Claude Haiku 4.5 · claude-haiku-4-5-20251001",
        "Recorded under Claude Code's opus[1m] shortcut; the exact model was not recorded · opus[1m]",
        "zen-mystery",
        "Request failed before a model was chosen",
      ]);
      // Claude models and aliases carry the Claude mark; an unknown model its provider's; nothing for no model.
      expect(shown.map(row => [row.mark, row.claude])).toEqual([[true, true], [true, true], [true, true], [true, true], [true, true], [true, false], [false, false]]);
      expect(shown.map(row => row.unresolved)).toEqual([false, false, false, false, false, false, true]);
    }
  } finally { delete seam.usageModels; }
});

test("Accounts distinguishes identical names by provider ID in Usage and Costs without guessing missing metadata", async () => {
  const seam = globalThis as { usageAccounts?: Pick<AccountView, "id" | "provider" | "provider_label">[] };
  seam.usageAccounts = [
    { id: "claude", provider: "anthropic", provider_label: "Anthropic" },
    { id: "codex", provider: "open_ai", provider_label: "OpenAI" },
  ];
  const rows = ["claude", "codex", "retired", ""].map((key, index) => ({ key, label: key ? "me@example.com" : "Not dispatched", totals: totals(10 - index) }));
  try {
    for (const activeTab of ["usage", "costs"] as const) {
      const html = (await renderView)({ activeTab, dimension: "account", overview, rows });
      const breakdown = html.match(new RegExp(`<ol[^>]*data-testid="${activeTab}-breakdown"[^>]*>([\\s\\S]*?)</ol>`))![1]!;
      const identities = [...breakdown.matchAll(/role="group" aria-label="([^"]*)"/g)].map(match => match[1]!.split(":")[0]);
      expect(identities).toEqual(["me@example.com, Anthropic", "me@example.com, OpenAI", "me@example.com, Provider unavailable", "Not dispatched"]);
      expect([...breakdown.matchAll(/role="img" aria-label="([^"]*)"/g)].map(match => match[1])).toEqual(["Anthropic", "OpenAI"]);
      const names = [...breakdown.matchAll(/class="row-name(?: [^"]*)?"[^>]*>([\s\S]*?)<\/span><\/span>/g)].map(match => text(match[1]!));
      expect(names).toEqual(["me@example.comAnthropic", "me@example.comOpenAI", "me@example.comProvider unavailable", "Not dispatched"]);
    }
  } finally { delete seam.usageAccounts; }
});

test("Usage and Costs render the shared project thumbnail for an unpaired origin", async () => {
  const key = JSON.stringify(["unpaired-server", "project"]);
  const image = "data:image/png;base64,aA==";
  for (const activeTab of ["usage", "costs"] as const) {
    const html = (await renderView)({ activeTab, dimension: "project", overview, rows: [{ key, label: "Project · remote", totals: totals(7) }], projectMetadata: [{ key, name: "Panoptes", repository_key: "git/team/panoptes", icon: { source_hash: "a".repeat(64), data_url: image } }] });
    expect(html).toContain(`src="${image}"`);
    expect(html).toMatch(/class="name(?: [^"]*)?"[^>]*>Panoptes<\/span>/);
    expect(html).not.toContain("Project · remote");
  }
});

test("fleet ribbons keep unavailable totals as dashes rather than fabricated complete zeroes", async () => {
  const unavailable: Money = { usd: null, quality: "unknown", completeness: "unknown" };
  const unpriced = costed(1, unavailable, unavailable);
  const fleetRows = ["one", "two"].map(key => ({ key, label: key, totals: unpriced }));
  const html = (await renderView)({ activeTab: "costs", overview: { ...overview, totals: unpriced }, fleetRows });
  const measures = [...html.matchAll(/<div class="measure(?: [^"]*)?"[^>]*>([\s\S]*?)<\/div>/g)].map(match => text(match[1]!));
  expect(measures).toEqual(["API charges—", "Plan usage at API prices—"]);
  expect(html).toContain("Amounts unknown");
});

test("fleet ribbon aggregates announce nonfinal costs even when every counter was reported", async () => {
  const partial: Money = { usd: 2, quality: "reported", completeness: "partial" };
  const whole: Money = { usd: 3, quality: "reported", completeness: "complete" };
  const fleetRows = [{ key: "one", label: "One", totals: costed(1, partial, whole) }, { key: "two", label: "Two", totals: costed(1, whole, whole) }];
  const html = (await renderView)({ activeTab: "costs", overview, fleetRows });
  const measures = [...html.matchAll(/<div class="measure(?: [^"]*)?"[^>]*>([\s\S]*?)<\/div>/g)].map(match => text(match[1]!));
  expect(measures).toEqual(["API charges$5.00. Some costs aren't known yet", "Plan usage at API prices$6.00"]);
});

test("Usage renders partial and nonfinal tokens through headline, ribbon, segment and chip consumers", async () => {
  const withTokens = (value: number | null, quality: UsageTotals["input"]["quality"], completeness: UsageTotals["input"]["completeness"]): UsageTotals => {
    const token = { value, quality, completeness };
    return { ...totals(1), input: token, output: token, cache_read: token, cache_write: token };
  };
  const note = "Some token counts aren't known yet";
  for (const scenario of ["missing", "partial", "nonfinal", "complete", "unknown"] as const) {
    const one = scenario === "unknown" ? withTokens(null, "unknown", "complete")
      : withTokens(10, scenario === "partial" ? "partial" : "reported", scenario === "nonfinal" ? "partial" : "complete");
    const two = scenario === "missing" || scenario === "unknown" ? withTokens(null, "unknown", "complete") : withTokens(10, "reported", "complete");
    const expected = scenario === "unknown" ? "—" : scenario === "missing" ? "40" : "80";
    const warned = scenario !== "complete" && scenario !== "unknown";
    const aggregate = scenario === "unknown" ? withTokens(null, "unknown", "complete")
      : withTokens(scenario === "missing" ? 10 : 20, scenario === "missing" || scenario === "partial" ? "partial" : "reported", scenario === "nonfinal" ? "partial" : "complete");
    const fleetRows = [{ key: "one", label: "One", totals: one }, { key: "two", label: "Two", totals: two }];
    const html = (await renderView)({ activeTab: "usage", overview: { ...overview, totals: aggregate }, fleetRows, rows: fleetRows });
    const measures = [...html.matchAll(/<div class="measure(?: [^"]*)?"[^>]*>([\s\S]*?)<\/div>/g)].map(match => text(match[1]!));
    expect(measures[0]).toBe(`Tokens${expected}${warned ? `. ${note}` : ""}`);
    const headline = html.match(/<h2[^>]*data-testid="usage-totals"[^>]*>([\s\S]*?)<\/h2>/)![0];
    expect(text(headline)).toBe(`${expected} tokens across 2 machines`);
    const segments = [...html.matchAll(/<button[^>]*class="segment(?: [^"]*)?"[^>]*>/g)].map(match => match[0]).filter(value => value.includes("of tokens"));
    if (warned) {
      expect(headline).toContain(`data-tooltip="${note}"`);
      expect(headline).toContain(`aria-label="${expected} tokens across 2 machines. ${note}"`);
      expect(segments.length).toBeGreaterThan(0);
      for (const segment of segments) {
        expect(segment).toContain(`of tokens. ${note}`);
        expect(segment).toContain(`data-tooltip="${note}"`);
      }
      if (scenario !== "missing") {
        expect(html).toContain(`aria-label="One, 40. ${note}"`);
        expect(html).toContain(`aria-label="One: 40 tokens, 1 requests, 1 attempts. ${note}"`);
      }
    } else {
      expect(headline).not.toContain(note);
      expect(html).not.toContain(note);
    }
  }
});

test("recent token subtotals expose nonfinal evidence as persistent accessible text", async () => {
  const partial = { value: 10, quality: "reported" as const, completeness: "partial" as const };
  const usage = { ...totals(1), input: partial, output: partial, cache_read: partial, cache_write: partial };
  const recent: RequestPage = { rows: [{
    at_ms: 0, thread_label: "Thread", model_label: "claude-opus-5-5", account_label: "Claude", machine_label: "Studio",
    status_label: "Done", attempts: [], totals: usage,
  }] };
  const html = (await renderView)({ activeTab: "usage", overview, recent, showRecent: true });
  const stats = [...html.replace(/<!--[^>]*-->/g, "").matchAll(/<span class="request-stat[^"]*"[^>]*>([\s\S]*?<\/small>(?:<span class="visually-hidden[^"]*"[^>]*>[^<]*<\/span>)?)<\/span>/g)].map(match => text(match[1]!));
  expect(stats).toContain("40tokens. Some token counts aren't known yet");
});

test("Claude subscriptions show header-derived limits and never an extra-usage credit card", async () => {
  const claude: AccountQuotaView = {
    account_label: "Claude Max", provider_label: "Claude", provider: "anthropic", plan: null, kind: "subscription", windows: [],
    credits: [{ label: "Extra usage", balance: null, used: 500, limit: 10_000, unit: "USD cents", unlimited: null, enabled: true, observed_ms: 1, stale: true }],
    rate_limit: { status: "allowed", fallback_available: false, overage_in_use: false, observed_ms: 1, stale: false },
  };
  const codex: AccountQuotaView = { ...claude, account_label: "Codex Pro", provider_label: "OpenAI", provider: "open_ai", rate_limit: null };
  const withQuota: UsageOverview = { ...overview, quota: [claude, codex] };
  expect((await renderView)({ overview: withQuota })).toContain('aria-label="Claude, Claude Max"');
  const costs = (await renderView)({ activeTab: "costs", overview: withQuota });
  expect(costs).toContain("Codex Pro");
  expect(costs).not.toContain("Claude Max");
});

// #152: usage under an ID this machine has no record of cannot be priced from Settings.
test("Costs prices history from an unlisted account by its ID instead of sending the user to Settings", async () => {
  const id = "01a22dd4-7ea6-74ec-a179-0f3a9c4fa9e1";
  const plan_savings: UsageOverview["plan_savings"] = {
    ...overview.plan_savings, accounts: 2, api_equivalent_usd: dollars(372.22),
    missing_price_accounts: [], unlisted_accounts: [{ account_id: id, label: "Max", monthly_plan_usd: null }, { account_id: "old-priced", label: "Pro", monthly_plan_usd: 0 }],
  };
  const html = (await renderView)({ activeTab: "costs", overview: { ...costOverview, plan_savings } });
  expect(html).not.toContain('data-testid="missing-plan-price"');
  const hint = html.match(/<div[^>]*data-testid="unlisted-plan-price"[^>]*>([\s\S]*?)<\/div>/);
  expect(hint).not.toBeNull();
  expect(text(hint![1]!)).toContain(`Max ${id}`);
  expect(text(hint![1]!)).toContain("Enter 0 if the usage was billed under a plan that's already priced");
  expect(hint![1]!).toMatch(new RegExp(`<input[^>]*type="number"[^>]*min="0"[^>]*value=""[^>]*aria-label="Monthly plan cost \\(USD\\) for Max \\(${id}\\)"`));
  // A saved price stays editable here; no other page lists this account.
  expect(hint![1]!).toMatch(/<input[^>]*value="0"[^>]*aria-label="Monthly plan cost \(USD\) for Pro \(old-priced\)"/);
});
