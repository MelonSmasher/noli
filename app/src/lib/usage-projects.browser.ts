// Exercise the production UsageView effects against the existing synthetic IPC.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";

const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
await server.listen();
const address = server.httpServer!.address();
if (!address || typeof address === "string") throw new Error("Missing browser fixture address");
let view: Bun.WebView | null = null;
try {
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0 ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1000 });
} catch (error) {
  if (process.env.NOLI_BROWSER_TESTS_REQUIRED === "1") { await server.close(); throw error; }
  console.warn(`Skipping usage project browser test: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server.close(); });
const ipc = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
const fixture = String.raw`(() => {
  const old = window.__TAURI_INTERNALS__.invoke;
  const m = window.__usageProjects = { calls: [], pending: [], counter: 1, version: 0, revision: 0, breakdowns: 0 };
  const canvas = document.createElement('canvas'); canvas.width = canvas.height = 32;
  const ctx = canvas.getContext('2d');
  m.icons = ['#df85aa', '#85c8df'].map(color => { ctx.fillStyle = color; ctx.fillRect(0, 0, 32, 32); return canvas.toDataURL(); });
  m.frames = async (n = 3) => { for (let i = 0; i < n; i++) await new Promise(requestAnimationFrame); };
  m.until = async predicate => { for (let i = 0; i < 600; i++) { if (predicate()) return; await m.frames(1); } throw new Error('Usage fixture condition timed out'); };
  m.refresh = () => {
    const backend = window.__noliPerf.backend;
    for (const [id, stream] of backend.streams) if (stream.request.stream === 'gateway')
      backend.emitItems(id, [{ stream: 'gateway', item: { kind: 'live', value: { threads: [], updated_ms: ++m.revision } } }]);
  };
  m.release = () => { const next = m.pending.shift(); if (!next) throw new Error('No pending metadata read'); next(); };
  window.__TAURI_INTERNALS__.invoke = async (cmd, args = {}) => {
    const request = args.call?.command?.command === 'gateway' ? args.call.command.request : null;
    if (!request) return old(cmd, args);
    const op = request.op;
    const token = { value: m.counter * 1000, quality: 'reported', completeness: 'complete' };
    const money = { usd: m.counter, quality: 'reported', completeness: 'complete' };
    const totals = { interval: null, requests: m.counter, attempts: m.counter, failures: 0, input: token, output: token, cache_read: token, cache_write: token, reasoning: token, api_charges_usd: money, subscription_value_usd: money, ttft_p50_ms: 20, latency_p50_ms: 100 };
    let result;
    if (op === 'usage.overview') result = { totals, quota: [], freshness: [], plan_savings: { accounts: 0, api_equivalent_usd: money, configured_plan_cost_usd: null, value_ratio: null, missing_price_accounts: [], uses_fleet_prices: true, account_selection_complete: true } };
    else if (op === 'usage.series') result = [];
    else if (op === 'usage.breakdown') {
      if (request.by === 'project') {
        m.breakdowns++;
        result = Array.from({ length: 65 }, (_, i) => ({ key: JSON.stringify(['origin', 'project-' + String(i).padStart(2, '0')]), label: 'Project ' + String(i).padStart(2, '0'), totals }));
        if (m.counter % 2) result.reverse();
      } else result = request.by === 'model' ? [{ key: 'openai/gpt-5.5', label: 'openai/gpt-5.5', totals }] : [];
    } else if (op === 'usage.projects') {
      m.calls.push(request.keys);
      const version = m.version;
      result = request.keys.map(key => ({ key, name: 'Project ' + JSON.parse(key)[1].slice(-2), repository_key: null, icon: { source_hash: String(version).repeat(64), data_url: m.icons[version] } }));
      await new Promise(resolve => m.pending.push(resolve));
    } else return old(cmd, args);
    return { command: 'gateway', result: { op, result } };
  };
})();`;
if (view) {
  await view.navigate("about:blank");
  await view.cdp("Page.addScriptToEvaluateOnNewDocument", { source: ipc + "\n" + fixture });
}
const evaluate = <T>(code: string) => view!.evaluate<T>(`(async () => { const m = window.__usageProjects; ${code} })()`);

test.skipIf(!view)("live totals cannot starve multi-batch thumbnails; icon-only refreshes and selection cancellation survive", async () => {
  await view!.navigate(`http://127.0.0.1:${address.port}/?replies=0&backgroundThreads=0`);
  await evaluate(`await m.until(() => document.querySelector('.app-nav [data-view="usage"]')); document.querySelector('.app-nav [data-view="usage"]').click();
    await m.until(() => document.querySelector('[data-testid="usage-breakdown"] .name')?.textContent === 'openai/gpt-5.5');`);
  expect(await evaluate<boolean>(`return !!document.querySelector('[data-testid="usage-breakdown"] [role="img"]');`)).toBe(false);
  await evaluate(`document.querySelector('[role="tab"][id$="-dimension-project"]').click(); await m.until(() => m.pending.length === 1);`);
  await evaluate(`for (let i = 0; i < 3; i++) { const before = m.breakdowns; m.counter++; m.refresh(); await m.until(() => m.breakdowns > before); await m.frames(); }`);
  expect(await evaluate<number>("return m.calls.length;")).toBe(1);
  await evaluate("m.release(); await m.until(() => m.calls.length === 2);");
  expect(await evaluate<string[]>("return m.calls[1];")).toEqual([JSON.stringify(["origin", "project-64"])]);
  await evaluate("m.release(); await m.until(() => m.calls.length === 3); await m.frames();");
  expect(await evaluate<string[]>("return [...document.querySelectorAll('[data-testid=usage-breakdown] .name')].map(n => n.textContent);")).toEqual(Array.from({ length: 8 }, (_, i) => `Project ${String(i).padStart(2, "0")}`));
  expect(await evaluate<boolean>("return [...document.querySelectorAll('[data-testid=usage-breakdown] img')].length === 8 && [...document.querySelectorAll('[data-testid=usage-breakdown] img')].every(img => img.src === m.icons[0]);")).toBe(true);
  await evaluate("m.release(); await m.until(() => m.calls.length === 4); m.release(); await m.frames();");
  expect(await evaluate<number>("return m.calls.length;")).toBe(4);
  // Totals are unchanged; only the shared catalog invalidation and icon differ.
  await evaluate("m.version = 1; m.refresh(); await m.until(() => m.calls.length === 5); m.release(); await m.until(() => m.calls.length === 6); m.release(); await m.frames();");
  expect(await evaluate<boolean>("return [...document.querySelectorAll('[data-testid=usage-breakdown] img')].length === 8 && [...document.querySelectorAll('[data-testid=usage-breakdown] img')].every(img => img.src === m.icons[1]);")).toBe(true);
  await evaluate(`m.refresh(); await m.until(() => m.calls.length === 7); document.querySelector('[role="tab"][id$="-dimension-model"]').click(); await m.frames(); m.release(); await m.frames();`);
  expect(await evaluate<{ calls: number; label: string }>("return { calls: m.calls.length, label: document.querySelector('[data-testid=usage-breakdown] .name').textContent };"))
    .toEqual({ calls: 7, label: "openai/gpt-5.5" });
}, 120000);
