import { afterEach, expect, test } from "bun:test";
import type { Money, Tok, UsageOverview, UsagePoint, UsageRow, UsageTotals } from "@melonsmasher/noli-contracts";
import { cachedUsage, fillUsage, fleetUsage, forgetUsage, rememberUsage, type UsagePage } from "./usage-page";

afterEach(forgetUsage);

const overview = { totals: {}, plan_savings: {}, quota: [], freshness: [] } as unknown as UsageOverview;
const page = (n: number): UsagePage => ({ overview, series: [], rows: [], fleetRows: [], query: { from_ms: n, to_ms: n + 1, machines: { scope: "fleet" } } });

test("each answer is published as it lands, never held for the slowest", async () => {
  const series = Promise.withResolvers<UsagePoint[]>();
  const rows = Promise.withResolvers<UsageRow[]>();
  const fleetRows = Promise.withResolvers<UsageRow[]>();
  const published: string[] = [];
  const filled = fillUsage(
    { overview: Promise.resolve(overview), series: series.promise, rows: rows.promise, fleetRows: fleetRows.promise },
    part => { published.push(part); },
  );
  await Promise.resolve();
  expect(published).toEqual(["overview"]);
  rows.resolve([]);
  await rows.promise; await Promise.resolve();
  expect(published).toEqual(["overview", "rows"]);
  fleetRows.resolve([]);
  series.resolve([]);
  expect(await filled).toEqual({ overview, series: [], rows: [], fleetRows: [] });
  expect(published).toEqual(["overview", "rows", "fleetRows", "series"]);
});

test("a failed part is published as a failure; the others still land and nothing is remembered", async () => {
  const outcomes: Record<string, boolean> = {};
  const filled = await fillUsage(
    { overview: Promise.resolve(overview), series: Promise.reject(new Error("series failed")), rows: Promise.resolve([]), fleetRows: Promise.resolve([]) },
    (part, outcome) => { outcomes[part] = outcome.ok; },
  );
  expect(outcomes).toEqual({ overview: true, series: false, rows: true, fleetRows: true });
  expect(filled).toBeNull();
});

test("reopening a selection finds its last answer; old selections are evicted", () => {
  expect(cachedUsage("week")).toBeUndefined();
  rememberUsage("week", page(1));
  expect(cachedUsage("week")?.query.from_ms).toBe(1);
  rememberUsage("week", page(2));
  expect(cachedUsage("week")?.query.from_ms).toBe(2);
  for (let i = 0; i < 40; i++) rememberUsage(`other-${i}`, page(i));
  expect(cachedUsage("week")).toBeUndefined();
  expect(cachedUsage("other-39")?.query.from_ms).toBe(39);
  expect(cachedUsage("other-8")?.query.from_ms).toBe(8);
  expect(cachedUsage("other-7")).toBeUndefined();
});

test("fleet aggregation keeps unknown, partial and estimated evidence on independent axes", () => {
  const row = (money: Money, token: Tok): UsageRow => ({ key: "machine", label: "Machine", totals: {
    requests: 1, api_charges_usd: money, subscription_value_usd: money,
    input: token, output: token, cache_read: token, cache_write: token,
  } as UsageTotals });
  const known = row({ usd: 2, quality: "estimated", completeness: "complete" }, { value: 3, quality: "estimated", completeness: "complete" });
  const unknown = row({ usd: null, quality: "unknown", completeness: "unknown" }, { value: null, quality: "unknown", completeness: "unknown" });
  expect(fleetUsage([]).api).toEqual({ usd: null, quality: "unknown", completeness: "unknown" });
  expect(fleetUsage([unknown, unknown]).tokens.value).toBeNull();
  for (const rows of [[known, unknown], [unknown, known]]) {
    const total = fleetUsage(rows);
    expect(total.api).toEqual({ usd: 2, quality: "partial", completeness: "unknown" });
    expect(total.plan).toEqual(total.api);
    expect(total.tokens).toEqual({ value: 12, quality: "partial", completeness: "unknown" });
    expect(total.requests).toBe(2);
  }
  const partial = row({ usd: 1, quality: "reported", completeness: "partial" }, { value: 2, quality: "reported", completeness: "partial" });
  expect(fleetUsage([known, partial]).api).toEqual({ usd: 3, quality: "estimated", completeness: "partial" });
  expect(fleetUsage([known, partial]).tokens).toEqual({ value: 20, quality: "estimated", completeness: "partial" });
});

test("fleet money and token finality is invariant across all three-row permutations", () => {
  const row = (key: string, known: boolean, completeness: Tok["completeness"]): UsageRow => {
    const token: Tok = { value: known ? 3 : null, quality: known ? "estimated" : "unknown", completeness };
    const money: Money = { usd: known ? 1 : null, quality: known ? "estimated" : "unknown", completeness };
    return { key, label: key, totals: { requests: 1, api_charges_usd: money, subscription_value_usd: money,
      input: token, output: token, cache_read: token, cache_write: token } as UsageTotals };
  };
  for (const completeness of ["complete", "partial", "unknown"] as const) {
    const a = row("A", false, completeness), b = row("B", false, "complete"), c = row("C", true, "complete");
    for (const rows of [[a, b, c], [a, c, b], [b, a, c], [b, c, a], [c, a, b], [c, b, a]]) {
      expect(fleetUsage(rows)).toEqual({
        api: { usd: 1, quality: "partial", completeness },
        plan: { usd: 1, quality: "partial", completeness },
        tokens: { value: 12, quality: "partial", completeness }, requests: 3,
      });
    }
    for (const rows of [[a, b], [b, a]]) {
      expect(fleetUsage(rows)).toEqual({
        api: { usd: null, quality: "unknown", completeness },
        plan: { usd: null, quality: "unknown", completeness },
        tokens: { value: null, quality: "unknown", completeness }, requests: 2,
      });
    }
  }
  expect(fleetUsage([])).toEqual({
    api: { usd: null, quality: "unknown", completeness: "unknown" },
    plan: { usd: null, quality: "unknown", completeness: "unknown" },
    tokens: { value: null, quality: "unknown", completeness: "unknown" }, requests: 0,
  });
});
