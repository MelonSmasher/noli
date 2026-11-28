// Real renderer with synthetic IPC only. No installed Noli or native processes.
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
  console.warn(`Skipping turn navigation browser tests: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server.close(); });
const browserTest = test.skipIf(!view);
const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
const probe = String.raw`(() => {
  const frame = requestAnimationFrame.bind(window);
  window.__turn296 = {
    scheduled: 0,
    mutations: 0,
    async frames(n = 12) { for (let i = 0; i < n; i++) { const next = Promise.withResolvers(); frame(next.resolve); await next.promise; } },
    async ready(selector) { for (let i = 0; i < 600; i++) { if (document.querySelector(selector)) return; await this.frames(1); } throw new Error('Missing ' + selector); },
    state() {
      const rail = document.querySelector('[aria-label="Conversation minimap"]');
      const scroll = document.querySelector('.thread .scroll');
      return { current: Number(rail?.getAttribute('aria-valuenow')), total: Number(rail?.getAttribute('aria-valuemax')), top: scroll.scrollTop, bottom: scroll.scrollHeight - scroll.clientHeight, mounted: scroll.querySelectorAll('[data-row-id]').length, marks: rail?.querySelectorAll('.mark').length, detached: !!document.querySelector('[aria-label="Scroll to bottom"]') };
    },
    key(key, target = document.body, mods = {}) { target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...mods })); },
  };
  // WebKit lays out while Svelte swaps windowed rows (see timeline-scroll.browser.ts).
  const remove = Element.prototype.remove;
  Element.prototype.remove = function () {
    const scroller = window.__turn296.layoutOnRemove && this.closest?.('.thread .rows') && document.querySelector('.thread .scroll');
    remove.call(this);
    if (scroller) void scroller.scrollHeight;
  };
  window.requestAnimationFrame = callback => {
    if (/ConversationRows|TimelineNavigation/.test(new Error().stack)) window.__turn296.scheduled++;
    return frame(callback);
  };
})();`;
if (view) {
  await view.navigate("about:blank");
  await view.cdp("Page.addScriptToEvaluateOnNewDocument", { source: fixture + "\n" + probe });
}
const evaluate = <T>(code: string) => view!.evaluate<T>(`(async () => { const p = window.__turn296; ${code} })()`);
type State = { current: number; total: number; top: number; bottom: number; mounted: number; marks: number; detached: boolean };
const state = () => evaluate<State>("return p.state();");
async function open(replies = 120, older = 0) {
  await view!.navigate(`${origin}/?replies=${replies}&older=${older}&backgroundThreads=0&seed=7`);
  await evaluate(`await p.ready('[data-thread-key="local/thread-long"] .row-hit'); document.querySelector('[data-thread-key="local/thread-long"] .row-hit').click(); await p.ready('[aria-label="Conversation minimap"]'); await p.frames(30);`);
}
async function screenshot(label: string) {
  const out = process.env.NOLI_TURN_SCREENSHOT_DIR;
  if (!out) return;
  await mkdir(out, { recursive: true });
  const shot = await view!.cdp("Page.captureScreenshot", { format: "png" }) as { data: string };
  await Bun.write(`${out}/${label}.png`, Buffer.from(shot.data, "base64"));
}
async function seek(fraction: number) {
  const point = await evaluate<{ x: number; y: number }>(`const b = document.querySelector('[aria-label="Conversation minimap"]').getBoundingClientRect(); return { x: b.x + b.width / 2, y: b.y + b.height * ${fraction} };`);
  await view!.cdp("Input.dispatchMouseEvent", { type: "mousePressed", button: "left", clickCount: 1, ...point });
  await view!.cdp("Input.dispatchMouseEvent", { type: "mouseReleased", button: "left", clickCount: 1, ...point });
  await evaluate("await p.frames(18);");
}

browserTest("turn controls and keyboard jump to virtualized user turns without following new output", async () => {
  await open();
  const before = await state();
  await evaluate(`document.querySelector('[aria-label="Previous turn"]').click(); await p.frames(18);`);
  const previous = await state();
  expect(previous.current).toBe(before.current - 1);
  expect(previous.detached).toBe(true);
  await evaluate(`document.activeElement?.blur(); p.key('ArrowUp', document.body, { ctrlKey: true, altKey: true }); await p.frames(18);`);
  expect((await state()).current).toBe(previous.current - 1);
  await evaluate(`p.key('ArrowDown', document.body, { metaKey: true, altKey: true }); await p.frames(18);`);
  expect((await state()).current).toBe(previous.current);
  await evaluate(`document.querySelector('[aria-label="Next turn"]').click(); await p.frames(18);`);
  expect((await state()).current).toBe(before.current);
  expect((await state()).detached).toBe(true);
  // A live delta can already have queued a follow write when the jump arrives.
  await evaluate(`document.querySelector('[aria-label="Scroll to bottom"]').click(); await p.frames(12); const id = window.__noliPerf.startReply('navigation-296'); window.__noliPerf.delta(id, 'Live output.'); document.querySelector('[aria-label="Previous turn"]').click(); await p.frames(18);`);
  const held = await state();
  await evaluate(String.raw`window.__noliPerf.delta('navigation-296', '\nMore live output.\n'.repeat(80)); await p.frames(18);`);
  expect((await state()).top).toBeCloseTo(held.top, 0);
  expect((await state()).detached).toBe(true);
  await screenshot("turn-jump");
}, 120000);

browserTest("minimap click and captured drag seek all loaded turns with bounded mounted rows and marks", async () => {
  await open(180);
  await seek(.2);
  const clicked = await state();
  expect(clicked.current).toBe(37);
  expect(clicked.marks).toBe(80);
  expect(clicked.mounted).toBeLessThan(50);
  const box = await evaluate<{ x: number; y: number; height: number }>(`const b = document.querySelector('[aria-label="Conversation minimap"]').getBoundingClientRect(); return { x: b.x + b.width / 2, y: b.y, height: b.height };`);
  await view!.cdp("Input.dispatchMouseEvent", { type: "mousePressed", button: "left", clickCount: 1, x: box.x, y: box.y + box.height * .2 });
  for (const fraction of [.3, .5, .8]) await view!.cdp("Input.dispatchMouseEvent", { type: "mouseMoved", button: "left", buttons: 1, x: box.x - 120, y: box.y + box.height * fraction });
  await view!.cdp("Input.dispatchMouseEvent", { type: "mouseReleased", button: "left", clickCount: 1, x: box.x - 120, y: box.y + box.height * .8 });
  await evaluate("await p.frames(24);");
  const dragged = await state();
  expect(dragged.current).toBe(144);
  expect(dragged.mounted).toBeLessThan(50);
  expect(dragged.detached).toBe(true);
  await screenshot("minimap-drag");
}, 120000);

browserTest("rail keyboard endpoints, editable shortcut isolation and unloaded turns paged in from the snapshot's marks", async () => {
  await open(40, 10);
  // The ten earlier turns are marked before any earlier page loads.
  expect((await state()).total).toBe(50);
  await screenshot("unloaded-turn-marks");
  expect((await state()).current).toBe(50);
  await evaluate(`const rail = document.querySelector('[aria-label="Conversation minimap"]'); rail.focus(); p.key('Home', rail); for (let i = 0; i < 600 && document.querySelector('button.older'); i++) await p.frames(1); await p.frames(24);`);
  expect(await evaluate<boolean>("return !document.querySelector('button.older');")).toBe(true);
  expect((await state()).total).toBe(50);
  expect((await state()).current).toBe(1);
  expect((await state()).detached).toBe(true);
  expect(await evaluate<boolean>("return document.querySelector('[aria-label=\"Previous turn\"]').disabled;")).toBe(true);
  const start = (await state()).top;
  await evaluate(`const input = document.querySelector('.composer [contenteditable="true"], .composer textarea'); input.focus(); p.key('ArrowDown', input, { ctrlKey: true, altKey: true }); await p.frames(6);`);
  expect((await state()).top).toBe(start);
  await evaluate(`const rail = document.querySelector('[aria-label="Conversation minimap"]'); rail.focus(); p.key('End', rail); await p.frames(18);`);
  expect((await state()).current).toBe(50);
  expect(await evaluate<boolean>("return document.querySelector('[aria-label=\"Next turn\"]').disabled;")).toBe(true);
}, 120000);

browserTest("Previous turn from the first loaded turn pages in the one before it", async () => {
  await open(40, 10);
  await evaluate(`for (let i = 0; i < 39; i++) { document.querySelector('[aria-label="Previous turn"]').click(); await p.frames(6); } await p.frames(18);`);
  expect((await state()).current).toBe(11);
  // Paging shows the requested turn at once; once loading settles, the position itself must be there.
  await evaluate(`document.querySelector('[aria-label="Previous turn"]').click(); for (let i = 0, idle = 0; i < 600 && idle < 30; i++) { await p.frames(1); idle = document.querySelector('button.older:disabled') ? 0 : idle + 1; }`);
  expect((await state()).current).toBe(10);
  expect((await state()).total).toBe(50);
}, 120000);

browserTest("a short conversation shows a mark for every turn", async () => {
  await open(3, 0);
  expect((await state()).marks).toBe(3);
  expect((await state()).total).toBe(3);
  await screenshot("short-conversation");
}, 120000);

browserTest("chronological activity keeps interleaved entries and disclosure state across windowing", async () => {
  await open(120);
  // Find a work group with entries of several kinds from deterministic seed 7.
  // A finished turn's work is behind its Worked for… fold (#330), and each group behind its summary row (noli#338): open both to read it.
  await seek(.5);
  await evaluate(`for (let i = 0; i < 20; i++) {
    for (const fold of document.querySelectorAll('.turn-fold[aria-expanded="false"]')) fold.click();
    await p.frames(6);
    for (const head of document.querySelectorAll('[data-work-group] > .work-row:not(.open) > .activity-head')) head.click();
    await p.frames(6);
    const group = [...document.querySelectorAll('[data-work-group]')].find(el => new Set([...el.querySelectorAll('[data-category]')].map(row => row.dataset.category)).size > 1);
    if (group) { window.__drawer296 = group.closest('[data-row-id]').dataset.rowId; window.__group296 = group.dataset.workGroup; break; }
    document.querySelector('[aria-label="Previous turn"]').click(); await p.frames(12);
  }
  if (!window.__drawer296) throw new Error('No multi-kind activity fixture'); await p.frames(12);`);
  const list = `document.querySelector('[data-row-id="' + window.__drawer296 + '"] [data-work-group="' + window.__group296 + '"]')`;
  const entries = await evaluate<string[]>(`return [...${list}.querySelectorAll('[data-activity-id]')].map(el => el.dataset.activityId);`);
  expect(entries.length).toBeGreaterThan(1);
  expect(new Set(entries).size).toBe(entries.length);
  await evaluate(`const entry = ${list}.querySelector('[data-activity-id] .work-row:not(.open) > button.activity-head'); if (entry) { entry.click(); window.__openEntry296 = entry.closest('[data-activity-id]').dataset.activityId; } await p.frames(6);`);
  await screenshot("chronological-activity");
  const turn = (await state()).current;
  await seek(.95);
  expect(await evaluate<boolean>(`return !document.querySelector('[data-row-id="' + window.__drawer296 + '"]');`)).toBe(true);
  await seek((turn - 1) / 119);
  // The opened fold and group, the entry order and the opened entry all survive the unmount.
  expect(await evaluate<string[]>(`return [...${list}.querySelectorAll('[data-activity-id]')].map(el => el.dataset.activityId);`)).toEqual(entries);
  expect(await evaluate<boolean>(`return !window.__openEntry296 || !!document.querySelector('[data-activity-id="' + window.__openEntry296 + '"] .work-row.open');`)).toBe(true);
}, 120000);

browserTest("navigator schedules no frames or DOM changes at rest, and hidden shortcuts do nothing", async () => {
  await open();
  await seek(.3);
  await evaluate(`await p.frames(24); const nav = document.querySelector('.turn-navigation'); window.__observer296 = new MutationObserver(records => p.mutations += records.length); window.__observer296.observe(nav, { subtree: true, attributes: true, childList: true }); p.scheduled = p.mutations = 0; await p.frames(36);`);
  expect(await evaluate<{ scheduled: number; mutations: number }>("return { scheduled: p.scheduled, mutations: p.mutations };")).toEqual({ scheduled: 0, mutations: 0 });
  const before = await state();
  await evaluate(`window.__observer296.disconnect(); document.querySelector('.app-nav [data-view="usage"]').click(); await p.frames(12); p.scheduled = 0; p.key('ArrowUp', document.body, { ctrlKey: true, altKey: true }); await p.frames(24);`);
  expect(await evaluate<number>("return p.scheduled;")).toBe(0);
  await evaluate(`document.querySelector('.back-button').click(); await p.frames(18);`);
  expect((await state()).current).toBe(before.current);
  await screenshot("navigation-restored");
  await view!.cdp("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: false });
  await evaluate(`const toggle = document.querySelector('.sidebar-toggle'); if (toggle.getAttribute('aria-expanded') === 'true') toggle.click(); await p.frames(12);`);
  await evaluate("await p.frames(18);");
  await screenshot("navigation-narrow");
  await view!.cdp("Emulation.clearDeviceMetricsOverride", {});
}, 120000);

// #307: one press lands on the bottom in the frame it is pressed, stays there
// while the newly mounted rows are measured, and follows the next delta.
for (const layout of ["chrome", "webkit"] as const) for (const start of ["an early turn", "a mid-history scroll"] as const) browserTest(`Scroll to bottom from ${start} jumps straight to the bottom and resumes following with ${layout} layout timing`, async () => {
  await open(120, 10);
  await evaluate(`p.layoutOnRemove = ${layout === "webkit"};`);
  if (start === "an early turn") {
    await evaluate(`const rail = document.querySelector('[aria-label="Conversation minimap"]'); rail.focus(); p.key('Home', rail); await p.frames(18); for (let i = 0; i < 3; i++) { document.querySelector('[aria-label="Next turn"]').click(); await p.frames(12); }`);
    expect((await state()).current).toBe(4);
  } else {
    const point = await evaluate<{ x: number; y: number }>(`const box = document.querySelector('.thread .scroll').getBoundingClientRect(); return { x: box.x + box.width / 2, y: box.y + box.height / 2 };`);
    for (let i = 0; i < 6; i++) await view!.cdp("Input.dispatchMouseEvent", { type: "mouseWheel", ...point, deltaX: 0, deltaY: -1600 });
    await evaluate("await p.frames(24);");
  }
  const before = await state();
  expect(before.detached).toBe(true);
  expect(before.bottom - before.top).toBeGreaterThan(2000);
  // Sample every frame after one press: no frame may show an intermediate turn.
  const frames = await evaluate<State[]>(`document.querySelector('[aria-label="Scroll to bottom"]').click(); const out = []; for (let i = 0; i < 12; i++) { await p.frames(1); out.push(p.state()); } return out;`);
  const stepped = frames.filter((frame) => frame.bottom - frame.top > 1 || frame.current !== frame.total);
  expect(stepped).toEqual([]);
  expect(frames.at(-1)!.detached).toBe(false);
  await evaluate(String.raw`const id = window.__noliPerf.startReply('jump-307'); window.__noliPerf.delta(id, 'Followed after the jump.\n'.repeat(40)); await p.frames(12);`);
  const followed = await state();
  expect(followed.bottom - followed.top).toBeLessThanOrEqual(1);
  expect(followed.current).toBe(followed.total);
  expect(followed.detached).toBe(false);
  await screenshot(`jump-to-bottom-${start.split(" ").slice(1).join("-")}-${layout}`);
}, 120000);
