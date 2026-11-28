import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";

// Exercise Composer's actual reactive lifetime with deterministic timers.
async function noticeHarness() {
  const source = await readFile(new URL("./components/Composer.svelte", import.meta.url), "utf8");
  const moduleScript = source.match(/<script module lang="ts">([\s\S]*?)<\/script>/)?.[1] ?? "";
  const start = source.indexOf("  const resetKey =");
  const end = source.indexOf("  function decisionLabel(", start);
  const code = `${moduleScript}
    export function mount(seed) {
      const timers = new Map();
      let nextTimer = 0;
      const window = {
        setTimeout(callback, delay) { const id = ++nextTimer; timers.set(id, { callback, delay }); return id; },
        clearTimeout(id) { timers.delete(id); },
      };
      let api;
      const dispose = $effect.root(() => {
        const store = $state(seed);
        const child = null;
        ${source.slice(start, end)}
        api = {
          visible: () => showAutoDecision,
          navigate(key, selected_ms) {
            store.composerKey = key;
            store.openSummary = selected_ms === null ? null : { presentation: { auto_model: { selected_ms } } };
          },
          dismiss() { visibleAutoDecisionKey = null; },
          expire() { for (const [id, timer] of timers) { timers.delete(id); timer.callback(); } },
          delays: () => [...timers.values()].map(timer => timer.delay),
        };
      });
      return { api, dispose };
    }
  `;
  const js = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(js, { filename: "auto-decision-notice.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  // Match the compiled client's file-URL imports; Bun's default Svelte entry is server-side.
  const { flush } = await import(internal);
  // This module is compiled from the current Composer source at runtime.
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  return {
    flush,
    mount(key: string, selected_ms: number | null) {
      const mounted = module.mount({ composerKey: key, open: { view: null }, openSummary: selected_ms === null ? null : { presentation: { auto_model: { selected_ms } } } });
      flush();
      return mounted;
    },
  };
}

test("Auto selection notices do not replay after navigation or Composer remount", async () => {
  const harness = await noticeHarness();
  const mounted = harness.mount("machine/first", 1);
  try {
    expect(mounted.api.visible()).toBe(true);
    expect(mounted.api.delays()).toEqual([4000]);
    // Leave before either automatic or manual dismissal.
    mounted.api.navigate("machine/manual", null); harness.flush();
    expect(mounted.api.visible()).toBe(false);
    expect(mounted.api.delays()).toEqual([]);
    mounted.api.navigate("machine/first", 1); harness.flush();
    expect(mounted.api.visible()).toBe(false);
    // Another machine/thread has its own notice even at the same timestamp.
    mounted.api.navigate("other/first", 1); harness.flush();
    expect(mounted.api.visible()).toBe(true);
    mounted.api.expire(); harness.flush();
    expect(mounted.api.visible()).toBe(false);
    mounted.api.navigate("machine/first", 1); harness.flush();
    mounted.api.navigate("other/first", 1); harness.flush();
    expect(mounted.api.visible()).toBe(false);
    mounted.api.navigate("machine/third", 2); harness.flush();
    expect(mounted.api.visible()).toBe(true);
    mounted.api.dismiss(); harness.flush();
    expect(mounted.api.visible()).toBe(false);
  } finally { mounted.dispose(); }
  for (const [key, time] of [["machine/first", 1], ["other/first", 1], ["machine/third", 2]] as const) {
    const remounted = harness.mount(key, time);
    try { expect(remounted.api.visible()).toBe(false); }
    finally { remounted.dispose(); }
  }
});
