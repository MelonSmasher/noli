// Real renderer with synthetic IPC only. No installed Noli or native processes.
// The work log: T3's groups (noli#338), each entry still in source order (#314).
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import { mkdir } from "node:fs/promises";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
await server.listen();
const address = server.httpServer!.address();
if (!address || typeof address === "string") throw new Error("Missing browser fixture address");
const origin = `http://127.0.0.1:${address.port}`;
let view: Bun.WebView | null = null;
try {
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0 ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1000 });
} catch (error) {
  if (required) { await server.close(); throw error; }
  console.warn(`Skipping work log browser tests: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server.close(); });
const browserTest = test.skipIf(!view);

const item = (id: string, body: unknown, created_ms: number) => ({ id, body, created_ms, binding_id: "binding-log", on_path: true, entry_id: id, turn_id: "turn-log" });
const threads = {
  "thread-order": { title: "Chronological activity fixture", items: [
    item("order-user", { kind: "prompt", text: "Inspect interleaved work", state: "sent", delivery: "prompt" }, 1),
    item("order-work", { kind: "assistant", aborted: false, model: null, blocks: [
      { type: "tool_call", call_id: "first-read", name: "read", arguments: { path: "first.ts" }, result: { text: "First result", is_error: false } },
      { type: "thinking", text: "Reasoning between tool calls" },
      { type: "tool_call", call_id: "second-read", name: "read", arguments: { path: "second.ts" }, result: { text: "Second result", is_error: false } },
      { type: "thinking", text: "Reasoning after tool calls" },
    ] }, 2),
  ] },
};
const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
if (view) {
  await view.navigate("about:blank");
  await view.cdp("Page.addScriptToEvaluateOnNewDocument", { source: `window.__NOLI_FIXTURE__ = ${JSON.stringify({ threads })};\n${fixture}` });
}
const evaluate = <T>(code: string) => view!.evaluate<T>(`(async () => {
  const frame = () => { const next = Promise.withResolvers(); requestAnimationFrame(next.resolve); return next.promise; };
  const frames = async n => { for (let i = 0; i < n; i++) await frame(); };
  const ready = async (selector, ms = 60000) => { for (const until = performance.now() + ms; performance.now() < until;) { if (document.querySelector(selector)) return; await frame(); } throw new Error('Missing ' + selector); };
  ${code}
})()`);
async function openThread(thread: string, ready: string) {
  await view!.navigate(`${origin}/?replies=4&older=0&backgroundThreads=0&seed=7`);
  await evaluate(`await ready('[data-thread-key="local/${thread}"] .row-hit'); document.querySelector('[data-thread-key="local/${thread}"] .row-hit').click(); await ready(${JSON.stringify(ready)}); await frames(12);`);
}
async function screenshot(label: string) {
  const out = process.env.NOLI_TIMELINE_SCREENSHOT_DIR;
  if (!out) return;
  await mkdir(out, { recursive: true });
  const shot = await view!.cdp("Page.captureScreenshot", { format: "png" }) as { data: string };
  await Bun.write(`${out}/${label}.png`, Buffer.from(shot.data, "base64"));
}

browserTest("the work log has no view toggle and keeps interleaved kinds in source order inside one group", async () => {
  await openThread("thread-order", ".activity-stream [data-work-group]");
  expect(await evaluate<number>(`return document.querySelectorAll('.activity-order, [aria-label="Activity order"]').length;`)).toBe(0);
  expect(await evaluate<string[]>(`return [...document.querySelectorAll('.activity-stream button')].map(button => button.textContent.trim()).filter(text => /^(By kind|Chronological)$/.test(text));`)).toEqual([]);
  // Closed, the reads and the thoughts between them are one T3 summary row; thoughts aren't counted.
  expect(await evaluate<string[]>(`return [...document.querySelectorAll('.activity-stream > [data-work-item]')].map(el => el.querySelector('.work-row > .activity-head .text').textContent.trim());`)).toEqual(["Read 2 files"]);
  expect(await evaluate<number>(`return document.querySelectorAll('.activity-stream [data-activity-id]').length;`)).toBe(0);
  await evaluate(`document.querySelector('[data-work-group] .activity-head').click(); await ready('[data-work-group] [data-activity-id]'); await frames(6);`);
  expect(await evaluate<string[]>(`return [...document.querySelectorAll('[data-work-group] [data-activity-id]')].map(el => el.dataset.activityId);`)).toEqual(["tool:first-read", "order-work:1", "tool:second-read", "order-work:3"]);
  expect(await evaluate<string[]>(`return [...document.querySelectorAll('[data-work-group] [data-category]')].map(el => el.dataset.category);`)).toEqual(["tools", "thinking", "tools", "thinking"]);
  await screenshot("interleaved-work-log");
}, 120000);

browserTest("a running edit in its chronological row stays open for 3 s after its result arrives", async () => {
  await view!.navigate(`${origin}/?replies=4&older=0&backgroundThreads=0&seed=7`);
  await evaluate(`await ready('[data-thread-key="local/thread-long"] .row-hit'); document.querySelector('[data-thread-key="local/thread-long"] .row-hit').click(); await ready('.thread .scroll [data-row-id]'); await frames(30);`);
  const args = { input: "[src/held.ts#AB12]\nPUT 1.=1:\n+const held = 1;" };
  await evaluate(`window.__noliPerf.live({ event: "tool_started", tool: { call_id: "hold-edit", name: "edit", arguments: ${JSON.stringify(args)}, intent: "Updating the held file", output: "" } }); await ready('[data-activity-id="tool:hold-edit"] .tool-body'); await frames(6);`);
  expect(await evaluate<string | undefined>(`return document.querySelector('[data-activity-id="tool:hold-edit"]').closest('.activity-stream') ? document.querySelector('[data-activity-id="tool:hold-edit"]').dataset.category : undefined;`)).toBe("edits");
  // Time the hold from the result's arrival, not from after the frames that render it.
  const landed = await evaluate<number>(`window.__noliPerf.appendBlocks([{ type: "tool_call", call_id: "hold-edit", name: "edit", arguments: ${JSON.stringify(args)}, intent: "Updating the held file", result: { text: "Applied", is_error: false } }]); window.__noliPerf.live({ event: "tool_ended", call_id: "hold-edit", is_error: false }); const landed = performance.now(); await frames(6); return landed;`);
  // Held open after its result, then collapsed.
  expect(await evaluate<boolean>(`await new Promise(resolve => setTimeout(resolve, 1500)); return !!document.querySelector('[data-activity-id="tool:hold-edit"] .tool-body');`)).toBe(true);
  expect(await evaluate<boolean>(`for (const until = performance.now() + 5000; performance.now() < until && document.querySelector('[data-activity-id="tool:hold-edit"] .tool-body');) await frame(); return !document.querySelector('[data-activity-id="tool:hold-edit"] .tool-body');`)).toBe(true);
  const elapsed = await evaluate<number>(`return performance.now() - ${landed};`);
  expect(elapsed).toBeGreaterThan(2900);
  expect(await evaluate<number>(`return document.querySelectorAll('[data-activity-id="tool:hold-edit"]').length;`)).toBe(1);
}, 120000);
