import { expect, test } from "bun:test";
import type { MessageUsage, Money, Tok, UsageTotals } from "@melonsmasher/noli-contracts";
import { addMoney, addTokens, addTotals, knownMoney, messageCostLabel, money, partialCostNote, partialTokenNote, totalCost, totalTokens } from "./usage-format";

const reported = (usd: number): Money => ({ usd, quality: "reported", completeness: "complete" });
const unknown: Money = { usd: null, quality: "unknown", completeness: "unknown" };

test("unknown cost parts preserve partial evidence instead of becoming free", () => {
  expect(money(addMoney(unknown, unknown))).toBe("—");
  expect(addMoney(reported(1), reported(0.25))).toEqual(reported(1.25));
});

test("finality is separate from counter provenance and incomplete costs never look free", () => {
  const partial: Money = { usd: 0.25, quality: "reported", completeness: "partial" };
  expect(money({ ...partial, usd: 0 })).toBe("—");
  expect(addMoney(reported(1), partial)).toEqual({ usd: 1.25, quality: "reported", completeness: "partial" });
  const observed: Tok = { value: 12, quality: "reported", completeness: "partial" };
  const totals = { input: observed, output: { ...observed, value: 2 }, cache_read: { ...observed, value: 0 }, cache_write: { ...observed, value: 0 } } as UsageTotals;
  expect(totalTokens(totals)).toEqual({ value: 14, quality: "reported", completeness: "partial" });
});

test("estimated tokens never hide unknown disjoint components or double count TTL splits", () => {
  const known: Tok = { value: 10, quality: "estimated", completeness: "complete" };
  const unknown: Tok = { value: null, quality: "unknown", completeness: "complete" };
  // TTL split counters are not UsageTotals fields; they must not be added again.
  const totals = { input: known, output: known, cache_read: unknown, cache_write: known,
    reasoning: known, cache_write_5m: known, cache_write_1h: known } as unknown as UsageTotals;
  expect(totalTokens(totals)).toEqual({ value: 30, quality: "partial", completeness: "complete" });
});

test("subscription billing is included, with priced equivalents labelled as estimates", () => {
  const message = (included: boolean, api: Money, plan: Money): MessageUsage => ({
    response_id: "msg-real", model_label: "claude-opus-5-5", included,
    totals: { api_charges_usd: api, subscription_value_usd: plan } as UsageTotals,
  });
  const absent: Money = { usd: 0, quality: "estimated", completeness: "complete" };
  // Copied-ledger case: complete tokens but the equivalent could not be priced.
  const unpriced: Money = { usd: null, quality: "unknown", completeness: "complete" };
  expect(messageCostLabel(message(true, absent, unpriced))).toBe("Included");
  expect(messageCostLabel(message(true, absent, reported(0.42)))).toBe("Included (≈$0.42 API)");
  expect(messageCostLabel(message(true, absent, reported(0)))).toBe("Included (≈$0.00 API)");
  expect(messageCostLabel(message(false, reported(0.42), absent))).toBe("$0.42");
  expect(messageCostLabel(message(false, reported(0.0042), absent))).toBe("$0.0042");
  expect(messageCostLabel(message(false, unpriced, absent))).toBeNull();
  expect(money(addMoney(absent, unpriced))).toBe("$0.00");
  expect(partialCostNote(addMoney(absent, unpriced))).toBe("Some costs aren't known yet");
});

test("unavailable costs never become free usage", () => {
  expect(money({ usd: 0, quality: "reported", completeness: "partial" })).toBe("—");
  expect(money(unknown)).toBe("—");
  expect(money({ usd: 5, quality: "unknown", completeness: "unknown" })).toBe("—");
});

test("only observed amounts count as known, and every unknown one formats as a dash", () => {
  for (const value of [unknown, { usd: 0, quality: "reported", completeness: "partial" }, { usd: 5, quality: "unknown", completeness: "unknown" }] satisfies Money[]) {
    expect(knownMoney(value)).toBe(false);
    expect(money(value)).toBe("—");
  }
  for (const value of [reported(0), reported(0.25), { usd: 0.25, quality: "estimated", completeness: "partial" }] satisfies Money[]) {
    expect(knownMoney(value)).toBe(true);
    expect(money(value)).not.toBe("—");
  }
});

test("partial prices keep their known amounts, without a plus, and say so in the shared note", () => {
  const partial: Money = { usd: 0.42, quality: "partial", completeness: "complete" };
  const absent: Money = { usd: 0, quality: "estimated", completeness: "complete" };
  const message = (included: boolean): MessageUsage => ({
    response_id: "partial", model_label: "claude-opus-5-5", included,
    totals: { api_charges_usd: partial, subscription_value_usd: partial } as UsageTotals,
  });
  expect(messageCostLabel(message(true))).toBe("Included (≈$0.42 API)");
  expect(messageCostLabel(message(false))).toBe("$0.42");
  expect(money({ ...partial, usd: 0 })).toBe("$0.00");
  expect(money({ ...partial, usd: 0.0042 })).toBe("$0.0042");
  expect(addMoney(partial, { ...absent, usd: 0.58 }).quality).toBe("partial");
  expect(money(addMoney(partial, { ...absent, usd: 0.58 }))).toBe("$1.00");
  expect(money(addMoney({ ...absent, usd: 0.58 }, partial))).toBe("$1.00");
  expect(partialCostNote(addMoney(partial, { ...absent, usd: 0.58 }))).toBe("Some costs aren't known yet");
});

test("money() never appends a plus, whatever the amount's quality or completeness", () => {
  for (const quality of ["reported", "estimated", "partial", "unknown"] as const) {
    for (const completeness of ["complete", "partial", "unknown"] as const) {
      for (const usd of [null, 0, 0.0042, 0.42, 6449.35, -1]) {
        expect(money({ usd, quality, completeness })).not.toContain("+");
      }
    }
  }
});

test("the partial note marks only shown amounts that leave costs out", () => {
  const partial: Money = { usd: 6449.35, quality: "partial", completeness: "partial" };
  expect(partialCostNote(partial)).toBe("Some costs aren't known yet");
  expect(partialCostNote(reported(0), partial)).toBe("Some costs aren't known yet");
  // Whole estimates need no note; a shown nonfinal amount does, whatever its provenance.
  expect(partialCostNote(reported(1), { usd: 1, quality: "estimated", completeness: "complete" })).toBeNull();
  for (const quality of ["reported", "estimated", "partial"] as const) {
    for (const completeness of ["partial", "unknown"] as const) {
      expect(partialCostNote({ usd: 1, quality, completeness })).toBe("Some costs aren't known yet");
    }
  }
  expect(partialCostNote(unknown, { usd: 5, quality: "unknown", completeness: "unknown" })).toBeNull();
  expect(partialCostNote()).toBeNull();
});

test("the combined cost is API charges plus plan usage at API prices", () => {
  const totals = (api: Money, plan: Money) => ({ api_charges_usd: api, subscription_value_usd: plan });
  expect(totalCost(totals(reported(0), reported(6449.35)))).toEqual(reported(6449.35));
  expect(money(totalCost(totals(reported(0.25), reported(3))))).toBe("$3.25");
  const combined = totalCost(totals(reported(0), { usd: 6449.35, quality: "partial", completeness: "complete" }));
  expect(money(combined)).toBe("$6,449.35");
  expect(partialCostNote(combined)).toBe("Some costs aren't known yet");
  expect(money(totalCost(totals(unknown, unknown)))).toBe("—");
});

test("a known zero beside an unknown part keeps the combined cost unknown, never $0.00", () => {
  const totals = (api: Money, plan: Money) => ({ api_charges_usd: api, subscription_value_usd: plan });
  // An unpriced API attempt: unknown API charges and a complete, not-applicable plan zero.
  const unpriced: Money = { usd: null, quality: "unknown", completeness: "complete" };
  const zero: Money = { usd: 0, quality: "estimated", completeness: "complete" };
  for (const [total, completeness] of [
    [totalCost(totals(unpriced, zero)), "complete"], [totalCost(totals(zero, unpriced)), "complete"],
    [totalCost(totals(unknown, reported(0))), "unknown"], [totalCost(totals(reported(0), unknown)), "unknown"],
  ] as const) {
    expect(total).toEqual({ usd: null, quality: "unknown", completeness });
    expect(money(total)).toBe("—");
    expect(partialCostNote(total)).toBeNull();
  }
  // A genuine complete zero stays $0.00, and a positive known part beside an unknown one stays a partial lower bound.
  expect(money(totalCost(totals(reported(0), reported(0))))).toBe("$0.00");
  const bound = totalCost(totals(unknown, reported(2.5)));
  expect(bound.quality).toBe("partial");
  expect(money(bound)).toBe("$2.50");
  expect(partialCostNote(bound)).toBe("Some costs aren't known yet");
});

test("combined rows add counts, weaken quality on unknown parts and drop medians", () => {
  const tok = (value: number | null): Tok => value == null ? { value: null, quality: "unknown", completeness: "unknown" } : { value, quality: "reported", completeness: "complete" };
  const row = (requests: number, input: number | null, api: Money, day: [number, number]): UsageTotals => ({
    interval: { resolution: "hour", start_ms: day[0], end_ms: day[1] }, requests, attempts: requests + 1, failures: 1,
    input: tok(input), output: tok(5), cache_read: tok(0), cache_write: tok(0), reasoning: tok(null),
    api_charges_usd: api, subscription_value_usd: reported(0), ttft_p50_ms: 100, latency_p50_ms: 900,
  });
  const one = row(3, 10, reported(1), [10, 20]);
  expect(addTotals([one])).toBe(one);
  const sum = addTotals([one, row(4, null, unknown, [5, 15])]);
  expect(sum).toMatchObject({ interval: { resolution: "hour", start_ms: 5, end_ms: 20 }, requests: 7, attempts: 9, failures: 2, ttft_p50_ms: null, latency_p50_ms: null });
  expect(sum.input).toEqual({ value: 10, quality: "partial", completeness: "unknown" });
  expect(sum.output).toEqual({ value: 10, quality: "reported", completeness: "complete" });
  expect(sum.reasoning).toEqual(tok(null));
  expect(sum.api_charges_usd).toEqual({ usd: 1, quality: "partial", completeness: "unknown" });
});

test("unknown quantities retain observed finality without becoming numeric zero", () => {
  for (const completeness of ["complete", "partial", "unknown"] as const) {
    const amount: Money = { usd: null, quality: "unknown", completeness };
    const count: Tok = { value: null, quality: "unknown", completeness };
    expect(addMoney(amount, amount)).toEqual(amount);
    expect(addTokens(count, count)).toEqual(count);
    expect(totalCost({ api_charges_usd: amount, subscription_value_usd: amount })).toEqual(amount);
    expect(money(amount)).toBe("—");
    expect(partialTokenNote(count)).toBeNull();
  }
  expect(addMoney()).toEqual(unknown);
  expect(addTokens()).toEqual({ value: null, quality: "unknown", completeness: "unknown" });
});

test("token notes qualify observed partial or nonfinal counts, not complete estimates or dashes", () => {
  for (const quality of ["reported", "estimated", "partial"] as const) {
    for (const completeness of ["complete", "partial", "unknown"] as const) {
      expect(partialTokenNote({ value: 12, quality, completeness })).toBe(
        quality === "partial" || completeness !== "complete" ? "Some token counts aren't known yet" : null);
    }
  }
  expect(partialTokenNote({ value: 12, quality: "unknown", completeness: "partial" })).toBeNull();
});
