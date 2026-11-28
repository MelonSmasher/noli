import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import type { ModelComparison as Comparison, ModelComparisonPair } from "@melonsmasher/noli-contracts";

// The request lifecycle and derivations are tested in @melonsmasher/noli-presentation/metrics.
// This suite covers only the Svelte wiring: which inputs re-run the loader, and that the
// rune-backed view still hands out the previous answer while a refresh is pending.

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

/** Compile the component's own script, as gateway-favorites does. */
async function comparisonHarness() {
  const source = await readFile(new URL("./ModelComparison.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  const viewId = $props.id();");
  const end = source.indexOf("</script>", start);
  expect(start).toBeGreaterThan(0); expect(end).toBeGreaterThan(start);
  const code = `
    import { tick, untrack } from "svelte";
    import { UiError } from ${JSON.stringify(new URL("../../api.ts", import.meta.url).href)};
    import { EFFORT_LABEL } from ${JSON.stringify(new URL("../gateway/policy-form.ts", import.meta.url).href)};
    import * as metrics from ${JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/metrics"))};
    const { ComparisonLoader, comparisonChart, comparisonCost, comparisonEffort, comparisonModelColors, comparisonOverview, comparisonPairKey, comparisonProvider, comparisonScore, comparisonSelection, describeComparisonPair, visibleComparison } = metrics;
    export function mount(call) {
      let api;
      const dispose = $effect.root(() => {
        const catalog = () => ({ info: { model_catalogs: { native: { fetched_ms: 1, auto_model_enabled: true, models: [] } } } });
        const createGateway = id => ({
          policy: { revision: 1 },
          accounts: [{ id: "account", provider: "provider", enabled: true, models: [], status: { status: "ready" } }],
          watch() { return () => {}; }, call(request) { return call(id, request); },
        });
        const state = $state({ machineId: "one", online: true, refreshKey: 0, gateways: { one: createGateway("one") }, servers: { one: catalog() } });
        const machineId = $derived(state.machineId);
        const refreshKey = $derived(state.refreshKey);
        const store = { servers: state.servers, isConnected() { return state.online; }, machineLabel(id) { return id; } };
        const gatewayFor = id => state.gateways[id];
        ${source.slice(start, end).replace("const viewId = $props.id();", "const viewId = 'comparison-test';")}
        api = {
          snapshot() { return { result, pairs, selected: selection.selected, inspected: selection.inspected, refreshing, loading: view.loading }; },
          choose(index) { loader.select(pairs[index]); },
          invalidate(kind) {
            if (kind === "policy") state.gateways[state.machineId].policy.revision++;
            else if (kind === "account") state.gateways[state.machineId].accounts[0].enabled = !state.gateways[state.machineId].accounts[0].enabled;
            else if (kind === "catalog") state.servers[state.machineId].info.model_catalogs.native.fetched_ms++;
            else state.refreshKey++;
          },
        };
      });
      return { api: () => api, dispose };
    }
  `;
  // Bare reads inside effects establish Svelte dependencies; preserve them until rune compilation.
  const javascript = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "model-comparison.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const { flush } = await import(internal);
  // The rune module is generated at runtime; it must share this client runtime rather than Bun's server entry.
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const requests: { machine: string; response: PromiseWithResolvers<Comparison> }[] = [];
  const mounted = module.mount((machine: string, request: { op: string }) => {
    expect(request.op).toBe("models.comparison");
    const response = Promise.withResolvers<Comparison>();
    requests.push({ machine, response });
    return response.promise;
  });
  const settle = async () => { for (let step = 0; step < 4; step++) { await Promise.resolve(); flush(); } };
  flush();
  return { api: mounted.api(), dispose: mounted.dispose, requests, settle, flush };
}

for (const invalidation of ["policy", "account", "catalog", "refreshKey"]) {
  test(`${invalidation} refresh keeps the previous visible comparison and selection until replacement arrives`, async () => {
    const mounted = await comparisonHarness();
    try {
      mounted.requests[0]!.response.resolve(comparison()); await mounted.settle();
      mounted.api.choose(1); mounted.flush();
      const previous = mounted.api.snapshot();
      mounted.api.invalidate(invalidation); await mounted.settle();
      expect(mounted.requests).toHaveLength(2);
      const pending = mounted.api.snapshot();
      expect(pending.result).toBe(previous.result);
      expect(pending.pairs).toBe(previous.pairs);
      expect(pending.selected).toBe(previous.selected);
      expect(pending.inspected).toBe(previous.inspected);
      expect(pending.loading).toBe(true); expect(pending.refreshing).toBe(true);
      const next = comparison(2, [pair("First"), pair("Selected", 90000)]);
      mounted.requests[1]!.response.resolve(next); await mounted.settle();
      expect(mounted.api.snapshot().result).toEqual(next);
      expect(mounted.api.snapshot().selected.model).toBe("Selected");
      expect(mounted.api.snapshot().selected.intelligence_milli).toBe(90000);
      expect(mounted.api.snapshot().refreshing).toBe(false);
      expect(mounted.api.snapshot().loading).toBe(false);
    } finally { mounted.dispose(); }
  });
}
