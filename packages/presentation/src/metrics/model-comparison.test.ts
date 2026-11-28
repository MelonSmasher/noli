import { expect, test } from "bun:test";
import type { ModelComparison as Comparison, ModelComparisonPair } from "@melonsmasher/noli-contracts";
import captured from "../__fixtures__/model-comparison/pre-extraction.json";
import {
  ComparisonLoader, comparisonChart, comparisonCost, comparisonEffort, comparisonModelColors, comparisonOverview, comparisonPairKey,
  comparisonProvider, comparisonScore, comparisonSelection, describeComparisonPair, visibleComparison, type ComparisonTarget, type CostScale,
} from "./model-comparison";

function pair(model: string, intelligence = 70000): ModelComparisonPair {
  return {
    model, name: model, effort: "high", record_id: `record-${model}`,
    cost_per_task_micros: 100000, intelligence_milli: intelligence,
    frontier: true, judge_candidate: true, estimated: false,
  };
}
function comparison(revision = 1, pairs = [pair("First"), pair("Selected")]): Comparison {
  return {
    policy_revision: revision, enabled: true, pairs, exclusions: [],
    data: { source: "test", origin: "bundled", status: "ready", stale: false },
    judge_model: "Judge", judge_name: "Judge", judge_inherits_main: false,
    frontier: { total: pairs.length, shown_to_judge: pairs.length, limit: 16, strategy: "complete" },
    context_reserve_tokens: 0, task_context_note: "Preview without a prompt",
  };
}

// The values ModelComparison.svelte derived before extraction, captured by compiling its own script.
test("derivations reproduce what the component showed before extraction", () => {
  const providers = new Map(Object.entries(captured.catalogProviders));
  expect(captured.cases).toHaveLength(12);
  for (const { input, width, costScale, derived } of captured.cases) {
    const pairs = captured.inputs[input as keyof typeof captured.inputs] as ModelComparisonPair[];
    const overview = comparisonOverview(pairs);
    const chart = comparisonChart(pairs, width, costScale as CostScale);
    const selection = comparisonSelection(pairs, null, null);
    const key = (value: ModelComparisonPair | null) => value && comparisonPairKey(value);
    // JSON drops undefined fields (an unknown provider), which toEqual treats as absent.
    expect<unknown>({
      frontier: overview.frontier.map(comparisonPairKey), smartest: key(overview.smartest), cheapest: key(overview.cheapest),
      colors: [...comparisonModelColors(pairs)],
      points: pairs.map(pair => ({
        key: comparisonPairKey(pair), x: chart.x(pair), y: chart.y(pair), labelEnd: chart.labelEnd(pair),
        provider: comparisonProvider(pair.model, providers), effort: comparisonEffort(pair.effort, captured.effortLabels),
        score: comparisonScore(pair.intelligence_milli), cost: comparisonCost(pair.cost_per_task_micros), describe: describeComparisonPair(pair, captured.effortLabels),
      })),
      ticks: chart.ticks, frontierPoints: chart.frontierPoints,
      selected: key(selection.selected), selectedIndex: selection.index,
    }).toEqual({
      frontier: derived.frontier, smartest: derived.smartest, cheapest: derived.cheapest, colors: derived.colors,
      points: derived.points, ticks: derived.ticks, frontierPoints: derived.frontierPoints,
      selected: derived.selected, selectedIndex: derived.selectedIndex,
    });
    expect(chart.pointLabels).toBe(width >= 440);
  }
});

test("selection follows its key, hover wins for inspection, and a vanished selection falls back to the first pair", () => {
  const pairs = [pair("A"), pair("B"), pair("C")];
  expect(comparisonSelection(pairs, comparisonPairKey(pairs[1]!), null)).toEqual({ index: 1, selected: pairs[1]!, inspected: pairs[1]! });
  expect(comparisonSelection(pairs, comparisonPairKey(pairs[1]!), comparisonPairKey(pairs[2]!)).inspected).toBe(pairs[2]!);
  expect(comparisonSelection(pairs, "gone", "gone")).toEqual({ index: 0, selected: pairs[0]!, inspected: pairs[0]! });
  expect(comparisonSelection([], "gone", null)).toEqual({ index: 0, selected: null, inspected: null });
});

/** A held server reply (the ES2023 lib used here has no `PromiseWithResolvers`). */
interface HeldReply { promise: Promise<Comparison>; resolve(value: Comparison): void; reject(reason: unknown): void }

/** The loader as the view drives it: `rerun` is an input change (effect teardown, then re-run). */
function comparisonHarness() {
  const target: ComparisonTarget = { machineId: "one", connected: true };
  const requests: { machine: string; response: HeldReply }[] = [];
  const published: object[] = [];
  const loader = new ComparisonLoader({
    target: () => ({ ...target }),
    request(machine) {
      const response = Promise.withResolvers<Comparison>();
      requests.push({ machine, response });
      return response.promise;
    },
    unavailable: failure => typeof failure === "object" && failure !== null && "code" in failure && failure.code === "gateway.unavailable",
    publish: state => { published.push(state); },
  });
  const rerun = () => { loader.release(); loader.invalidate(); };
  const snapshot = () => {
    const state = loader.state;
    const result = visibleComparison(state, target);
    const pairs = result?.pairs ?? [];
    const { selected, inspected } = comparisonSelection(pairs, state.selectedKey, state.hoverKey);
    return { ...state, result, pairs, selected, inspected, refreshing: state.loading && result !== null };
  };
  const settle = async () => { for (let step = 0; step < 4; step++) await Promise.resolve(); };
  loader.invalidate();
  return {
    loader, requests, published, snapshot, settle, rerun,
    choose(index: number) { loader.select(snapshot().pairs[index]!); },
    machine(id: string) { target.machineId = id; rerun(); },
    offline(value: boolean) { target.connected = !value; rerun(); },
  };
}

test("an input change keeps the previous visible comparison and selection until the replacement arrives", async () => {
  const mounted = comparisonHarness();
  mounted.requests[0]!.response.resolve(comparison()); await mounted.settle();
  mounted.choose(1);
  const previous = mounted.snapshot();
  mounted.rerun(); await mounted.settle();
  expect(mounted.requests).toHaveLength(2);
  const pending = mounted.snapshot();
  expect(pending.result).toBe(previous.result);
  expect(pending.pairs).toBe(previous.pairs);
  expect(pending.selected).toBe(previous.selected);
  expect(pending.inspected).toBe(previous.inspected);
  expect(pending.loading).toBe(true); expect(pending.refreshing).toBe(true);
  const next = comparison(2, [pair("First"), pair("Selected", 90000)]);
  mounted.requests[1]!.response.resolve(next); await mounted.settle();
  expect(mounted.snapshot().result).toEqual(next);
  expect(mounted.snapshot().selected!.model).toBe("Selected");
  expect(mounted.snapshot().selected!.intelligence_milli).toBe(90000);
  expect(mounted.snapshot().refreshing).toBe(false);
  expect(mounted.snapshot().loading).toBe(false);
});

test("a superseded refresh cannot replace the latest comparison or end its refreshing state", async () => {
  const mounted = comparisonHarness();
  mounted.requests[0]!.response.resolve(comparison()); await mounted.settle();
  mounted.choose(1);
  mounted.rerun(); await mounted.settle();
  const previous = mounted.snapshot().result;
  mounted.rerun(); await mounted.settle();
  mounted.requests[1]!.response.resolve(comparison(2, [pair("Obsolete")])); await mounted.settle();
  expect(mounted.snapshot().result).toBe(previous);
  expect(mounted.snapshot().refreshing).toBe(true);
  mounted.requests[2]!.response.resolve(comparison(3, [pair("Replacement")])); await mounted.settle();
  expect(mounted.snapshot().result!.policy_revision).toBe(3);
  expect(mounted.snapshot().selected!.model).toBe("Replacement");
  expect(mounted.snapshot().refreshing).toBe(false);
});

test("machine changes, including ABA returns, clear old comparisons and reject late responses", async () => {
  const mounted = comparisonHarness();
  mounted.requests[0]!.response.resolve(comparison()); await mounted.settle();
  mounted.choose(1);
  mounted.rerun(); await mounted.settle();
  mounted.machine("two"); await mounted.settle();
  expect(mounted.snapshot().result).toBeNull();
  expect(mounted.snapshot().selectedKey).toBeNull();
  expect(mounted.snapshot().refreshing).toBe(false);
  mounted.machine("one"); await mounted.settle();
  expect(mounted.snapshot().result).toBeNull();
  expect(mounted.requests.map(request => request.machine)).toEqual(["one", "one", "two", "one"]);
  mounted.requests[1]!.response.resolve(comparison(2));
  mounted.requests[2]!.response.resolve(comparison(3)); await mounted.settle();
  expect(mounted.snapshot().result).toBeNull();
  expect(mounted.snapshot().loading).toBe(true);
  mounted.requests[3]!.response.resolve(comparison(4, [pair("Returned")])); await mounted.settle();
  expect(mounted.snapshot().result!.policy_revision).toBe(4);
  expect(mounted.snapshot().selected!.model).toBe("Returned");
});

test("offline clears content and reconnect starts fresh without accepting pre-disconnect responses", async () => {
  const mounted = comparisonHarness();
  mounted.requests[0]!.response.resolve(comparison()); await mounted.settle();
  mounted.choose(1);
  mounted.rerun(); await mounted.settle();
  mounted.offline(true); await mounted.settle();
  expect(mounted.snapshot().result).toBeNull();
  expect(mounted.snapshot().selectedKey).toBeNull();
  expect(mounted.snapshot().loading).toBe(false);
  expect(mounted.snapshot().answeredMachine).toBe("");
  expect(mounted.requests).toHaveLength(2);
  mounted.offline(false); await mounted.settle();
  expect(mounted.snapshot().result).toBeNull();
  mounted.requests[1]!.response.resolve(comparison(2)); await mounted.settle();
  expect(mounted.snapshot().result).toBeNull();
  expect(mounted.snapshot().loading).toBe(true);
  mounted.requests[2]!.response.resolve(comparison(3)); await mounted.settle();
  expect(mounted.snapshot().result!.policy_revision).toBe(3);
});

for (const unavailable of [false, true]) {
  test(`${unavailable ? "unavailable" : "failed"} refresh removes the prior comparison, and explicit retry starts without cached content`, async () => {
    const mounted = comparisonHarness();
    mounted.requests[0]!.response.resolve(comparison()); await mounted.settle();
    mounted.rerun(); await mounted.settle();
    expect(mounted.snapshot().refreshing).toBe(true);
    const failure = unavailable ? Object.assign(new Error("Gateway unavailable"), { code: "gateway.unavailable" }) : new Error("Comparison could not be read");
    mounted.requests[1]!.response.reject(failure); await mounted.settle();
    expect(mounted.snapshot().result).toBeNull();
    expect(mounted.snapshot().pairs).toEqual([]);
    expect(mounted.snapshot().answeredMachine).toBe("");
    expect(mounted.snapshot().unavailable).toBe(unavailable);
    expect(mounted.snapshot().error).toBe(unavailable ? "" : "Comparison could not be read");
    expect(mounted.snapshot().loading).toBe(false);
    const retry = mounted.loader.load();
    expect(mounted.snapshot().result).toBeNull();
    expect(mounted.snapshot().error).toBe("");
    expect(mounted.snapshot().unavailable).toBe(false);
    expect(mounted.snapshot().loading).toBe(true);
    mounted.requests[2]!.response.resolve(comparison(2)); await retry; await mounted.settle();
    expect(mounted.snapshot().result!.policy_revision).toBe(2);
  });
}

test("a released view drops in-flight answers and failures alike", async () => {
  const mounted = comparisonHarness();
  mounted.loader.release();
  mounted.requests[0]!.response.resolve(comparison()); await mounted.settle();
  expect(mounted.snapshot().result).toBeNull();
  expect(mounted.snapshot().loading).toBe(true);
  const retry = mounted.loader.load();
  mounted.loader.release();
  mounted.requests[1]!.response.reject(new Error("late")); await retry;
  expect(mounted.snapshot().error).toBe("");
});

test("hover inspects without selecting; selecting clears hover; every change publishes a fresh state", async () => {
  const mounted = comparisonHarness();
  mounted.requests[0]!.response.resolve(comparison(1, [pair("A"), pair("B"), pair("C")])); await mounted.settle();
  expect(mounted.snapshot().selected!.model).toBe("A");
  const pairs = mounted.snapshot().pairs;
  const before = mounted.loader.state;
  mounted.loader.hover(pairs[2]!);
  expect(before.hoverKey).toBeNull();
  expect(mounted.snapshot().inspected!.model).toBe("C");
  expect(mounted.snapshot().selected!.model).toBe("A");
  mounted.loader.hover(null);
  expect(mounted.snapshot().inspected!.model).toBe("A");
  mounted.loader.hover(pairs[2]!);
  mounted.loader.select(pairs[1]!);
  expect(mounted.snapshot().hoverKey).toBeNull();
  expect(mounted.snapshot().inspected!.model).toBe("B");
  expect(new Set(mounted.published).size).toBe(mounted.published.length);
  expect(mounted.published.at(-1)).toBe(mounted.loader.state);
  // A refreshed answer without the selected pair falls back to its first pair.
  mounted.rerun();
  mounted.requests[1]!.response.resolve(comparison(2, [pair("D"), pair("A")])); await mounted.settle();
  expect(mounted.snapshot().selected!.model).toBe("D");
});
