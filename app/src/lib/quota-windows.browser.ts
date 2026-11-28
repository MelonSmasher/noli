// Real shared quota components: freshness must qualify readings, never invent
// headroom/forecasts; unchanged props must schedule no background work.
import { afterAll, expect, test } from "bun:test";
import { compile } from "svelte/compiler";
import { existsSync } from "node:fs";

const lib = new URL("./", import.meta.url).pathname;
const fixture = `<script>
  import QuotaWindows from "$lib/components/gateway/QuotaWindows.svelte";
  import RateLimitStatus from "$lib/components/gateway/RateLimitStatus.svelte";
  let props = $state.raw({ windows: [], now: 0, rateLimit: null });
  window.__renderQuota = value => props = value;
</script>
<RateLimitStatus rateLimit={props.rateLimit} now={props.now} hasWindows={props.windows.length > 0} />
<QuotaWindows windows={props.windows} now={props.now} />`;
const built = await Bun.build({
  entrypoints: ["quota-entry.js"], target: "browser",
  plugins: [{ name: "quota-browser", setup(build) {
    build.onResolve({ filter: /^quota-entry\.js$/ }, () => ({ path: "quota-entry.js", namespace: "entry" }));
    build.onLoad({ filter: /.*/, namespace: "entry" }, () => ({ contents: `import { mount, flushSync } from "svelte"; import Fixture from "quota-fixture.svelte";
      mount(Fixture, { target: document.body }); window.__flushQuota = flushSync; flushSync();`, loader: "js", resolveDir: lib }));
    build.onResolve({ filter: /^quota-fixture\.svelte$/ }, () => ({ path: "quota-fixture.svelte", namespace: "fixture" }));
    build.onLoad({ filter: /.*/, namespace: "fixture" }, () => ({ contents: compile(fixture, { filename: "quota-fixture.svelte", generate: "client", css: "injected", dev: false }).js.code, loader: "js", resolveDir: lib }));
    build.onResolve({ filter: /^\$lib\// }, args => {
      const path = lib + args.path.slice(5);
      return { path: existsSync(path) ? path : `${path}.ts` };
    });
    build.onLoad({ filter: /\.svelte$/ }, async args => ({ contents: compile(await Bun.file(args.path).text(), { filename: args.path, generate: "client", css: "injected", dev: false }).js.code, loader: "js" }));
  } }],
});
if (!built.success) throw new AggregateError(built.logs, "Quota browser bundle failed");
const script = await built.outputs[0]!.text();
const page = `<!doctype html><meta charset="utf-8"><body><script>${script.replaceAll("</script", "<\\/script")}</script></body>`;
let view: Bun.WebView | null = null;
try {
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0 ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 390, height: 800 });
  await view.navigate(`data:text/html;base64,${Buffer.from(page).toString("base64")}`);
} catch (error) {
  view?.close(); view = null;
  if (process.env.NOLI_BROWSER_TESTS_REQUIRED === "1") throw error;
  console.warn(`Skipping quota browser tests: ${String(error)}`);
}
afterAll(() => view?.close());
const browserTest = test.skipIf(!view);
const now = 1_791_692_740_129;
const quota = { label: "Weekly", used_percent: 25, observed_ms: now, resets_ms: now + 86_400_000, stale: false, burn_rate_percent_per_hour: 10, depletion_ms: now + 27_000_000 };
const rateLimit = { status: "allowed", observed_ms: now, resets_ms: now + 86_400_000, stale: false, fallback_available: false, overage_in_use: false };
const evaluate = <T>(source: string) => view!.evaluate<T>(`(async () => { ${source} })()`);
async function render(windows: object[], at = now, rate: object | null = null) {
  await evaluate(`window.__renderQuota(${JSON.stringify({ windows, now: at, rateLimit: rate })}); window.__flushQuota();`);
}
const forecastCount = () => evaluate<number>(`return document.querySelectorAll('[data-testid="quota-depletion"]').length;`);

browserTest("unknown, zero and above-cap quota remain distinct to visual and assistive readers", async () => {
  await render([{ ...quota, label: "Unknown", used_percent: null }, { ...quota, label: "Zero", used_percent: 0 }, { ...quota, label: "Over", used_percent: 125.5 }]);
  expect(await evaluate<(string | null)[][]>(`return [...document.querySelectorAll('.track')].map(el => [el.getAttribute('role'), el.getAttribute('aria-valuenow'), el.getAttribute('aria-valuetext'), el.firstElementChild.style.width]);`))
    .toEqual([["img", null, null, "0%"], ["meter", "0", "0% used", "0%"], ["meter", "100", "125.5% used", "100%"]]);
  expect(await evaluate<string>(`return document.querySelector('[role="img"]').getAttribute('aria-label');`)).toContain("unknown");
  expect(await evaluate<string>(`return document.querySelector('[data-window="Over"] .amount').textContent;`)).toBe("125.5%");
});

browserTest("stale, elapsed and future readings suppress current forecasts and recover on a new observation", async () => {
  await render([quota]);
  expect(await forecastCount()).toBe(1);
  for (const [window, at] of [[quota, now + 900_001], [{ ...quota, resets_ms: now }, now], [quota, now - 60_001], [{ ...quota, stale: true }, now], [{ ...quota, stale_reason: "observation_old" }, now]] as const) {
    await render([window], at);
    expect(await forecastCount()).toBe(0);
    expect(await evaluate<boolean>(`return document.querySelector('[data-testid="quota-freshness"]') !== null && document.querySelector('[role="meter"]').getAttribute('aria-label') !== 'Weekly usage';`)).toBe(true);
  }
  await render([{ ...quota, observed_ms: now + 900_001 }], now + 900_001);
  expect(await forecastCount()).toBe(1);
  expect(await evaluate(`return document.querySelector('[data-testid="quota-freshness"]');`)).toBeNull();
  await render([{ ...quota, stale_reason: "reset_elapsed" }]);
  expect(await forecastCount()).toBe(0);
  expect(await evaluate<string>(`return document.querySelector('[data-testid="quota-reset"]').getAttribute('aria-label');`)).toBe("Reset due");
});

browserTest("only a usable prediction before reset is an actionable depletion warning", async () => {
  for (const changes of [{ depletion_ms: quota.resets_ms }, { depletion_ms: quota.resets_ms + 1 }, { depletion_ms: now }, { depletion_ms: null }, { burn_rate_percent_per_hour: 0 }, { burn_rate_percent_per_hour: null }, { used_percent: null }, { used_percent: 100 }]) {
    await render([{ ...quota, ...changes }]);
    expect(await forecastCount()).toBe(0);
  }
  await render([quota]);
  expect(await forecastCount()).toBe(1);
});

browserTest("disabled extra credits do not mark available quota blocked, and header-only accounts retain status", async () => {
  await render([quota], now, { ...rateLimit, overage_status: "rejected", overage_disabled_reason: "org_level_disabled" });
  expect(await evaluate(`return document.querySelector('[data-testid="rate-limit-status"]');`)).toBeNull();
  expect(await evaluate<boolean>(`return document.querySelector('[data-testid="rate-limit-overage"]') !== null;`)).toBe(true);
  await render([], now, { ...rateLimit, status: "rejected" });
  expect(await evaluate<boolean>(`return document.querySelector('[data-testid="rate-limit-status"]').classList.contains('limited');`)).toBe(true);
  await render([], now + 900_001, { ...rateLimit, status: "rejected" });
  expect(await evaluate<boolean>(`return document.querySelector('[data-testid="rate-limit"]').classList.contains('stale') && !document.querySelector('[data-testid="rate-limit-status"]').classList.contains('limited');`)).toBe(true);
});

browserTest("quota components perform no autonomous work at rest", async () => {
  expect(await evaluate<{ timers: number; network: number; mutations: number }>(`
    const calls = { timers: 0, network: 0, mutations: 0 };
    const timeout = window.setTimeout, interval = window.setInterval, fetch = window.fetch;
    window.setTimeout = (...args) => { calls.timers++; return timeout(...args); };
    window.setInterval = (...args) => { calls.timers++; return interval(...args); };
    window.fetch = (...args) => { calls.network++; return fetch(...args); };
    const observer = new MutationObserver(records => calls.mutations += records.length);
    const frame = () => { const { promise, resolve } = Promise.withResolvers(); requestAnimationFrame(resolve); return promise; };
    try {
      window.__renderQuota(${JSON.stringify({ windows: [quota], now, rateLimit })}); window.__flushQuota();
      await frame();
      observer.observe(document.body, { subtree: true, childList: true, attributes: true, characterData: true });
      window.__renderQuota(${JSON.stringify({ windows: [quota], now: now + 900_001, rateLimit })}); window.__flushQuota();
      await frame();
      if (!calls.mutations) throw new Error('Mutation observer positive control failed');
      calls.mutations = 0;
      for (let i = 0; i < 10; i++) await frame();
      return calls;
    } finally { observer.disconnect(); window.setTimeout = timeout; window.setInterval = interval; window.fetch = fetch; }
  `)).toEqual({ timers: 0, network: 0, mutations: 0 });
});
