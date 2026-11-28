// Runs the real app against the synthetic IPC backend, never a native installation.
// The detached-reader streaming test also runs in WebKit: Playwright's, from
// app/scripts/qualification, when installed (`bun install --cwd
// app/scripts/qualification && bunx --cwd app/scripts/qualification
// playwright install webkit`). NOLI_BROWSER_WEBKIT=1 makes that run required.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import { mkdir } from "node:fs/promises";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
const webkitRequired = process.env.NOLI_BROWSER_WEBKIT === "1";
const app = resolve(process.env.NOLI_SCROLL_APP ?? resolve(import.meta.dir, "../.."));
const fixture = await Bun.file(resolve(app, "scripts/background-profile/ipc.js")).text();
// SvelteKit resolves its application root from cwd, not Vite's root option.
if (process.env.NOLI_SCROLL_APP) process.chdir(app);
const server = await createServer({ configFile: resolve(app, "vite.config.ts"), server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
await server.listen();
const address = server.httpServer!.address();
if (!address || typeof address === "string") throw new Error("Missing fixture server address");
const origin = `http://127.0.0.1:${address.port}`;
let view: Bun.WebView | null = null;
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 900 });
} catch (error) {
  if (required) { await server.close(); throw error; }
  console.warn(`Skipping timeline scroll browser tests: ${error}`);
}
afterAll(async () => { view?.close(); await webkit?.close(); await server.close(); });
const browserTest = test.skipIf(!view);

// Record every application write with its stack and scheduling phase. The
// fixture's simulated browser defaults bypass this setter and are named below.
const probe = String.raw`(() => {
  const native = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop");
  const trace = [], frames = requestAnimationFrame.bind(window);
  let phase = "event", frame = 0, resizes = 0;
  const hit = (kind, extra = {}) => {
    const el = document.querySelector(".thread .scroll");
    trace.push({ kind, phase, frame, at: performance.now(), top: el?.scrollTop, bottom: el ? el.scrollHeight - el.clientHeight : null, ...extra });
  };
  Object.defineProperty(Element.prototype, "scrollTop", { ...native, set(value) {
    const from = native.get.call(this); native.set.call(this, value);
    if (this.matches?.(".thread .scroll")) hit("write", { from, requested: value, stack: new Error().stack });
  } });
  window.requestAnimationFrame = callback => {
    if (new Error().stack.includes("ConversationRows.svelte")) hit("row-frame-scheduled");
    return frames(at => { frame++; const previous = phase; phase = "animation-frame"; try { callback(at); } finally { phase = previous; } });
  };
  // Rows the app has observed, so measured at least once.
  const Observer = ResizeObserver, measured = new Set();
  window.ResizeObserver = class extends Observer {
    constructor(callback) { super((entries, observer) => { const previous = phase; phase = "resize-observer"; resizes++; hit("resize", { rows: entries.length }); try { callback(entries, observer); } finally { phase = previous; } }); }
    observe(target, options) { if (target.dataset?.rowId) measured.add(target.dataset.rowId); super.observe(target, options); }
  };
  document.addEventListener("scroll", event => { if (event.target.matches?.(".thread .scroll")) hit("scroll"); }, true);
  document.addEventListener("wheel", event => hit("wheel", { deltaY: event.deltaY, trusted: event.isTrusted }), true);
  // WebKit (the macOS app's engine) lays out while Svelte swaps windowed rows:
  // the content briefly shrinks, the engine clamps the offset upward, and its
  // scroll event arrives after the content is whole again. Chrome lays out
  // once per frame; layoutOnRemove makes it lay out the way WebKit does.
  const remove = Element.prototype.remove;
  Element.prototype.remove = function () {
    const scroller = window.__scroll284?.layoutOnRemove && this.closest?.(".thread .rows") && document.querySelector(".thread .scroll");
    remove.call(this);
    if (scroller) void scroller.scrollHeight;
  };
  window.__scroll284 = {
    trace,
    measured,
    async frames(count = 6) { for (let i = 0; i < count; i++) { const next = Promise.withResolvers(); frames(next.resolve); await next.promise; } },
    async ready(selector) { for (let i = 0; i < 600; i++) { const el = document.querySelector(selector); if (el) return; await this.frames(1); } throw new Error("Fixture did not render " + selector); },
    reset() { trace.length = 0; resizes = 0; },
    // What each frame paints, from the first frame after mutate() runs: a
    // resize observer created after the app's own runs after layout and the
    // app's resize-time corrections, just before paint. The sampler is armed
    // in the same task, before the mutation; one sample per frame.
    async painted(mutate, count = 4) {
      if (!this.paint) {
        const el = document.createElement("div");
        el.style.cssText = "position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;pointer-events:none";
        document.body.append(el);
        this.paint = { el, samples: null, observer: new Observer(() => { this.paint.samples?.push(this.snapshot()); }) };
        this.paint.observer.observe(el);
      }
      const paint = this.paint, out = paint.samples = [], done = Promise.withResolvers();
      let frame = 0;
      const tick = () => {
        paint.el.style.width = (paint.el.style.width === "2px" ? 1 : 2) + "px";
        frames(++frame < count ? tick : () => done.resolve());
      };
      frames(tick);
      mutate();
      await done.promise;
      paint.samples = null;
      return out;
    },
    snapshot() { const el = document.querySelector(".thread .scroll"); return { top: el.scrollTop, bottom: el.scrollHeight - el.clientHeight, resizes, writes: trace.filter(row => row.kind === "write").length, jump: !!document.querySelector('[aria-label="Scroll to bottom"]') }; },
    step(deltaY, resize = false) {
      const el = document.querySelector(".thread .scroll");
      el.dispatchEvent(new WheelEvent("wheel", { deltaY, bubbles: true }));
      native.set.call(el, el.scrollTop + deltaY);
      hit("browser-default", { deltaY });
      if (resize) {
        const row = [...el.querySelectorAll(".row-slot > .row-content")].at(-1);
        row.style.paddingBottom = (parseFloat(getComputedStyle(row).paddingBottom) + 7) + "px";
        hit("row-resize");
      }
    },
    bottom() { const el = document.querySelector(".thread .scroll"); native.set.call(el, el.scrollHeight); el.dispatchEvent(new Event("scroll")); hit("return-bottom"); },
    hit,
  };
})();`;
if (view) {
  await view.navigate("about:blank");
  await view.cdp("Page.addScriptToEvaluateOnNewDocument", { source: fixture + "\n" + probe });
}
// Playwright is the qualification package's dependency, not the app's, and may
// not be installed: it is resolved there at run time, so its types are local.
interface PlaywrightPage { goto(url: string): Promise<unknown>; evaluate<T>(expression: string): Promise<T>; mouse: { move(x: number, y: number): Promise<void>; wheel(deltaX: number, deltaY: number): Promise<void> } }
interface PlaywrightBrowser { newContext(options: { viewport: { width: number; height: number } }): Promise<{ addInitScript(script: { content: string }): Promise<void>; newPage(): Promise<PlaywrightPage> }>; close(): Promise<void> }
let webkit: PlaywrightBrowser | null = null;
try {
  const playwright = createRequire(resolve(app, "scripts/qualification/package.json"))("playwright") as { webkit: { launch(): Promise<PlaywrightBrowser> } };
  webkit = await playwright.webkit.launch();
} catch (error) {
  if (webkitRequired) { view?.close(); await server.close(); throw error; }
  console.warn(`Skipping the WebKit timeline scroll test (install app/scripts/qualification and its WebKit): ${String(error)}`);
}
const context = await webkit?.newContext({ viewport: { width: 1440, height: 900 } });
await context?.addInitScript({ content: fixture + "\n" + probe });
const page = await context?.newPage();
const evaluate = <T>(body: string) => view!.evaluate<T>(`(async () => { const p = window.__scroll284; ${body} })()`);
const opening = (replies: number) => `await p.ready('[data-thread-key="local/thread-long"] .row-hit'); document.querySelector('[data-thread-key="local/thread-long"] .row-hit').click(); await p.ready('${replies ? ".thread .row-slot" : ".thread .scroll"}'); await p.frames(24);`;
async function open(replies = 60, older = 10) {
  await view!.navigate(`${origin}/?replies=${replies}&older=${older}&backgroundThreads=1&seed=7`);
  await evaluate(opening(replies));
}
const evidence: unknown[] = [];
async function save(label: string) {
  evidence.push({ label, state: await evaluate("return p.snapshot();"), trace: await evaluate("return p.trace;") });
  const directory = process.env.NOLI_SCROLL_TRACE_DIR;
  if (directory) {
    const image = await view!.cdp("Page.captureScreenshot", { format: "png" }) as { data: string };
    await mkdir(directory, { recursive: true });
    await Bun.write(resolve(directory, `${label}.png`), Buffer.from(image.data, "base64"));
  }
  if (directory) { await mkdir(directory, { recursive: true }); await Bun.write(resolve(directory, "trace.json"), JSON.stringify(evidence, null, 2)); }
}

for (const mode of ["idle", "streaming", "remeasure"] as const) browserTest(`upward trackpad deltas detach during ${mode}`, async () => {
  await open();
  try {
    await evaluate(`p.bottom(); await p.frames(12); p.reset();`);
    if (mode === "streaming") await evaluate(`window.__scrollMessage284 = window.__noliPerf.startReply("scroll-284"); window.__noliPerf.delta(window.__scrollMessage284, "Streaming scroll fixture. "); await p.frames(12); p.reset();`);
    // Small trackpad deltas expose the old 48 px pin threshold. Changing a
    // mounted row also forces correction before the reader moves farther away.
    for (const delta of [-4, -8, -12, -6, -3]) {
      await evaluate(`p.step(${delta}, ${mode === "remeasure"}); ${mode === "streaming" ? `window.__noliPerf.delta(window.__scrollMessage284, "More streamed text. ");` : ""} await p.frames(6);`);
    }
    await save(mode);
    const state = await evaluate<{ top: number; bottom: number; writes: number; resizes: number; jump: boolean }>("return p.snapshot();");
    expect(state.bottom - state.top).toBeGreaterThanOrEqual(32);
    expect(state.jump).toBe(true);
    expect(state.writes).toBe(0);
    if (mode === "remeasure") expect(state.resizes).toBeGreaterThan(0);
  } finally { await save(mode + "-final"); }
}, 120000);

browserTest("returning to the bottom re-pins streamed output", async () => {
  await open();
  await evaluate(`p.step(-100); await p.frames(12); p.bottom(); await p.frames(12); p.reset(); const id = window.__noliPerf.startReply("repin-284"); window.__noliPerf.delta(id, "Returning to the bottom follows again.\\n".repeat(30)); await p.frames(18);`);
  await save("return-bottom");
  const returned = await evaluate<{ top: number; bottom: number; writes: number; jump: boolean }>("return p.snapshot();");
  expect(returned.bottom - returned.top).toBeLessThanOrEqual(1);
  expect(returned.jump).toBe(false);
  expect(returned.writes).toBeGreaterThan(0);
}, 120000);

browserTest("trusted wheel input leaves the timeline detached through later row resizes", async () => {
  await open();
  await evaluate(`p.bottom(); await p.frames(12); p.reset();`);
  const point = await evaluate<{ x: number; y: number }>(`const box = document.querySelector('.thread .scroll').getBoundingClientRect(); return { x: box.x + box.width / 2, y: box.y + box.height / 2 };`);
  for (const deltaY of [-4, -6, -10, -16, -8]) {
    await view!.cdp("Input.dispatchMouseEvent", { type: "mouseWheel", ...point, deltaX: 0, deltaY });
    await evaluate(`await p.frames(6);`);
  }
  await evaluate(`p.step(0, true); await p.frames(12);`);
  await save("trusted-wheel");
  const state = await evaluate<{ top: number; bottom: number; writes: number; jump: boolean }>("return p.snapshot();");
  expect(state.bottom - state.top).toBeGreaterThan(32);
  expect(state.jump).toBe(true);
  expect(state.writes).toBe(0);
}, 120000);

for (const input of ["keyboard", "scrollbar"] as const) browserTest(`${input} detaches before the browser default and row remeasurement`, async () => {
  await open();
  await evaluate(`p.bottom(); await p.frames(12); p.reset(); const el = document.querySelector('.thread .scroll'); el.dispatchEvent(${input === "keyboard" ? `new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true })` : `new PointerEvent('pointerdown', { pointerType: 'mouse', bubbles: true })`}); p.step(0, true); await p.frames(12);`);
  await save(input + "-intent");
  const state = await evaluate<{ writes: number; jump: boolean }>("return p.snapshot();");
  expect(state.jump).toBe(true);
  expect(state.writes).toBe(0);
}, 120000);

browserTest("jump to latest explicitly resumes following", async () => {
  await open();
  await evaluate(`p.step(-100); await p.frames(12); document.querySelector('[aria-label="Scroll to bottom"]').click(); await p.frames(12);`);
  const state = await evaluate<{ top: number; bottom: number; jump: boolean }>("return p.snapshot();");
  expect(state.bottom - state.top).toBeLessThanOrEqual(1);
  expect(state.jump).toBe(false);
}, 120000);

browserTest("timeline scroll pinning schedules no work at rest", async () => {
  await open();
  await evaluate(`await p.frames(12); p.reset(); await p.frames(24);`);
  expect(await evaluate<unknown[]>("return p.trace.filter(event => event.kind === 'write' || event.kind === 'row-frame-scheduled' || event.kind === 'resize');")).toEqual([]);
}, 120000);

browserTest("hidden conversations restore the detached reader position", async () => {
  await open();
  const before = await evaluate<{ top: number }>(`p.step(-100); await p.frames(12); return p.snapshot();`);
  await evaluate(`document.querySelector('.app-nav [data-view="usage"]').click(); await p.frames(12); document.querySelector('.back-button').click(); await p.frames(18);`);
  const after = await evaluate<{ top: number; jump: boolean }>("return p.snapshot();");
  expect(after.top).toBe(before.top);
  expect(after.jump).toBe(true);
}, 120000);

browserTest("upward input on a short conversation keeps following as its reply grows", async () => {
  await open(0, 0);
  await evaluate(`const id = window.__noliPerf.startReply("short-284"); window.__noliPerf.delta(id, "Short reply."); await p.ready('.thread .row-slot'); await p.frames(12); p.reset();`);
  const before = await evaluate<{ top: number; bottom: number }>("return p.snapshot();");
  expect(before.top).toBe(0);
  expect(before.bottom).toBe(0);
  await evaluate(`const el = document.querySelector('.thread .scroll');
    el.dispatchEvent(new WheelEvent('wheel', { deltaY: -4, bubbles: true }));
    el.dispatchEvent(new PointerEvent('pointerdown', { pointerType: 'mouse', bubbles: true }));
    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageUp', bubbles: true }));
    el.dispatchEvent(new TouchEvent('touchstart', { touches: [new Touch({ identifier: 1, target: el, clientY: 100 })], bubbles: true }));
    el.dispatchEvent(new TouchEvent('touchmove', { touches: [new Touch({ identifier: 1, target: el, clientY: 120 })], bubbles: true }));
    await p.frames(6);`);
  expect(await evaluate<boolean>("return p.snapshot().jump;")).toBe(false);
  await evaluate(`window.__noliPerf.delta("short-284", "\\n\\nA longer reply arrives after upward input on an unscrollable conversation.".repeat(80)); await p.frames(24);`);
  await save("short-conversation");
  const after = await evaluate<{ top: number; bottom: number; jump: boolean }>("return p.snapshot();");
  expect(after.bottom).toBeGreaterThan(0);
  expect(after.bottom - after.top).toBeLessThanOrEqual(1);
  expect(after.jump).toBe(false);
}, 120000);

for (const input of ["wheel", "touch"] as const) browserTest(`nested scrolled output consumes ${input} without detaching the timeline`, async () => {
  await open();
  await evaluate(`const el = document.querySelector('.thread .scroll');
    const host = [...el.querySelectorAll('.row-slot > .row-content')].at(-1);
    const pre = document.createElement('pre'); pre.id = 'nested-284'; pre.style.cssText = 'max-height:120px;overflow:auto;margin:0';
    const text = document.createElement('span'); text.textContent = 'Nested tool output\\n'.repeat(60); pre.append(text); host.append(pre);
    await p.frames(12); p.bottom(); await p.frames(12); pre.scrollTop = 300; await p.frames(6); p.reset();`);
  const before = await evaluate<{ top: number; nested: number; jump: boolean }>("return { ...p.snapshot(), nested: document.getElementById('nested-284').scrollTop };");
  expect(before.jump).toBe(false);
  expect(before.nested).toBeGreaterThan(0);
  if (input === "wheel") {
    const point = await evaluate<{ x: number; y: number }>(`const box = document.getElementById('nested-284').getBoundingClientRect(); return { x: box.x + box.width / 2, y: box.y + box.height / 2 };`);
    await view!.cdp("Input.dispatchMouseEvent", { type: "mouseWheel", ...point, deltaX: 0, deltaY: -20 });
  } else {
    await evaluate(`const pre = document.getElementById('nested-284'), target = pre.firstElementChild;
      target.dispatchEvent(new TouchEvent('touchstart', { touches: [new Touch({ identifier: 1, target, clientY: 100 })], bubbles: true }));
      target.dispatchEvent(new TouchEvent('touchmove', { touches: [new Touch({ identifier: 1, target, clientY: 120 })], bubbles: true }));
      pre.scrollTop -= 20;`);
  }
  await evaluate("await p.frames(12);");
  await save("nested-" + input);
  const after = await evaluate<{ top: number; nested: number; jump: boolean; writes: number }>("return { ...p.snapshot(), nested: document.getElementById('nested-284').scrollTop };");
  expect(after.nested).toBeLessThan(before.nested);
  expect(after.top).toBe(before.top);
  expect(after.jump).toBe(false);
  expect(after.writes).toBe(0);
  // At the inner top, the next upward input belongs to the timeline again.
  await evaluate(`const pre = document.getElementById('nested-284'); pre.scrollTop = 0; const target = pre.firstElementChild;
    ${input === "wheel" ? `target.dispatchEvent(new WheelEvent('wheel', { deltaY: -4, bubbles: true }));` : `target.dispatchEvent(new TouchEvent('touchmove', { touches: [new Touch({ identifier: 1, target, clientY: 140 })], bubbles: true }));`}
    await p.frames(6);`);
  expect(await evaluate<boolean>("return p.snapshot().jump;")).toBe(true);
}, 120000);

for (const key of ["ArrowUp", "PageUp"] as const) browserTest(`${key} from body focus detaches before browser scrolling or remeasurement`, async () => {
  await open();
  await evaluate(`document.activeElement?.blur(); p.bottom(); await p.frames(12); p.reset();
    if (document.activeElement !== document.body) throw new Error('Expected body focus');
    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: '${key}', bubbles: true }));
    p.step(0, true); await p.frames(12);`);
  await save("body-" + key);
  const after = await evaluate<{ jump: boolean; writes: number }>("return p.snapshot();");
  expect(after.jump).toBe(true);
  expect(after.writes).toBe(0);
}, 120000);

// #306: like a terminal, a reader at the bottom sees every kind of growth, and
// a reader who scrolled up sees none of it move.
const distance = () => evaluate<{ gap: number; top: number; jump: boolean }>("const s = p.snapshot(); return { gap: s.bottom - s.top, top: s.top, jump: s.jump };");
/** Opens at the bottom and returns a checker that runs a mutation and records every painted frame after it that leaves the reader above the bottom. */
async function atBottom(layout: "chrome" | "webkit" = "chrome") {
  await open();
  await evaluate(`p.bottom(); await p.frames(12); p.layoutOnRemove = ${layout === "webkit"}; p.reset();`);
  const misses: string[] = [];
  const count = 6;
  return { misses, async check(label: string, mutation: string) {
    const frames = await evaluate<{ top: number; bottom: number; jump: boolean }[]>(`return await p.painted(() => { ${mutation} }, ${count});`);
    if (frames.length !== count) misses.push(`${label}: ${frames.length} of ${count} frames sampled`);
    frames.forEach((state, frame) => {
      if (state.bottom - state.top > 1 || state.jump) misses.push(`${label}, frame ${frame}: ${state.bottom - state.top}px above the bottom${state.jump ? ", detached" : ""}`);
    });
  } };
}

for (const layout of ["chrome", "webkit"] as const) browserTest(`a reader at the bottom follows streamed text, new rows and growing cards with ${layout} layout timing`, async () => {
  const { misses, check } = await atBottom(layout);
  await check("reply started", `window.__follow306 = window.__noliPerf.startReply("follow-306");`);
  for (let i = 0; i < 12; i++) {
    await check(`delta ${i}`, String.raw`window.__noliPerf.delta(window.__follow306, "Streamed line ${i} with enough words to wrap across the conversation column.\n\n".repeat(${1 + (i % 3)}));`);
  }
  await check("durable row", `window.__noliPerf.endReply(window.__follow306); window.__noliPerf.appendDurable();`);
  await check("tool row", `window.__follow306tool = window.__noliPerf.toolStarted("tool-306");`);
  for (let i = 0; i < 6; i++) {
    await check(`tool output ${i}`, String.raw`window.__noliPerf.toolOutput(window.__follow306tool, "test result line ${i}\n".repeat(${(i + 1) * 6}));`);
  }
  await check("row after tool", `window.__noliPerf.toolEnded(window.__follow306tool); window.__noliPerf.appendDurable();`);
  // A card that grows after it is measured, with no new rows or deltas.
  await check("card growth", `const row = [...document.querySelectorAll('.thread .row-slot > .row-content')].at(-1); row.style.paddingBottom = '240px';`);
  await save(`follow-306-${layout}`);
  expect(misses).toEqual([]);
}, 120000);

// Movement no input handler sees and no layout of the timeline's explains is
// the reader: a selection drag autoscrolls, and native shortcuts scroll.
browserTest("a mouse selection drag from the bottom detaches and stays detached", async () => {
  await open();
  await evaluate(`p.bottom(); await p.frames(12); window.__drag306 = window.__noliPerf.startReply("drag-306"); window.__noliPerf.delta(window.__drag306, "Streaming while the reader selects. "); await p.frames(12); p.reset();`);
  const box = await evaluate<{ x: number; y: number; top: number }>(`const el = document.querySelector('.thread .scroll'), b = el.getBoundingClientRect();
    const text = [...el.querySelectorAll('.row-slot .md p, .row-slot .md li')].filter(node => { const r = node.getBoundingClientRect(); return r.bottom < b.bottom - 20 && r.top > b.top + 40; }).at(-1);
    if (!text) throw new Error('Missing visible message text'); const r = text.getBoundingClientRect(); return { x: r.left + 8, y: r.top + r.height / 2, top: b.top };`);
  await view!.cdp("Input.dispatchMouseEvent", { type: "mousePressed", button: "left", buttons: 1, clickCount: 1, x: box.x, y: box.y });
  // Drag up past the top of the timeline and hold there: the browser
  // autoscrolls the selection upward while output keeps streaming.
  for (let y = box.y; y > box.top + 4; y -= 40) await view!.cdp("Input.dispatchMouseEvent", { type: "mouseMoved", button: "left", buttons: 1, x: box.x, y });
  for (let i = 0; i < 12; i++) {
    await view!.cdp("Input.dispatchMouseEvent", { type: "mouseMoved", button: "left", buttons: 1, x: box.x, y: box.top - 12 - (i % 2) });
    await evaluate(String.raw`window.__noliPerf.delta(window.__drag306, "More output during the drag ${i}.\n\n"); await p.frames(4);`);
  }
  // Still holding: detached, well above the bottom, and not pulled back.
  const dragged = await distance();
  await view!.cdp("Input.dispatchMouseEvent", { type: "mouseReleased", button: "left", buttons: 0, clickCount: 1, x: box.x, y: box.top - 12 });
  const seen = `const el = document.querySelector('.thread .scroll'), top = el.getBoundingClientRect().top;
    const row = [...el.querySelectorAll('[data-row-id]')].find(node => node.getBoundingClientRect().bottom > top + 1);
    return { id: row.dataset.rowId, at: row.getBoundingClientRect().top - top, jump: p.snapshot().jump };`;
  const released = await evaluate<{ id: string; at: number; jump: boolean }>(`await p.frames(6); ${seen}`);
  await evaluate(String.raw`for (let i = 0; i < 4; i++) { window.__noliPerf.delta(window.__drag306, "After the drag.\n\n".repeat(3)); await p.frames(4); } window.__noliPerf.appendDurable(); await p.frames(12);`);
  const after = await evaluate<{ id: string; at: number; jump: boolean }>(seen);
  await save("selection-drag-306");
  expect(dragged.gap).toBeGreaterThan(200);
  expect(dragged.jump).toBe(true);
  expect(released.jump).toBe(true);
  // The reader's row stays where it is while output keeps arriving.
  expect(after.id).toBe(released.id);
  expect(Math.abs(after.at - released.at)).toBeLessThanOrEqual(1);
  expect(after.jump).toBe(true);
}, 120000);

for (const shortcut of [{ key: "ArrowUp", metaKey: true }, { key: "Home", ctrlKey: true }, { key: "ArrowUp", ctrlKey: true }] as const) browserTest(`${"metaKey" in shortcut ? "Meta" : "Ctrl"}+${shortcut.key} from body focus detaches before the document scrolls`, async () => {
  await open();
  await evaluate(`document.activeElement?.blur(); p.bottom(); await p.frames(12); p.reset();
    document.body.dispatchEvent(new KeyboardEvent('keydown', { ...${JSON.stringify(shortcut)}, bubbles: true, cancelable: true }));
    p.step(0, true); await p.frames(12);`);
  const after = await distance();
  expect(after.jump).toBe(true);
  expect(await evaluate<number>("return p.snapshot().writes;")).toBe(0);
}, 120000);

// Even without a keydown (a native command the page never sees), an upward
// scroll the timeline did not cause is the reader's.
browserTest("an unexplained upward scroll while following detaches and stays detached", async () => {
  await open();
  await evaluate(`p.bottom(); await p.frames(12); window.__native306 = window.__noliPerf.startReply("native-306"); window.__noliPerf.delta(window.__native306, "Streaming. "); await p.frames(12); p.reset();
    const el = document.querySelector('.thread .scroll'); el.scrollTop = el.scrollTop - 600; await p.frames(6);`);
  const before = await distance();
  expect(before.jump).toBe(true);
  for (let i = 0; i < 4; i++) await evaluate(String.raw`window.__noliPerf.delta(window.__native306, "More ${i}.\n\n".repeat(3)); await p.frames(4);`);
  expect((await distance()).top).toBe(before.top);
  expect((await distance()).jump).toBe(true);
}, 120000);

// The reader leaves with no input handler involved, and the next update swaps
// the mounted rows before that scroll is reported. WebKit clamps during the
// swap: the finished reply's tall draft row is removed before its durable row
// is inserted. The departure must stick through the clamp correction.
browserTest("an unexplained upward scroll followed by a clamping window swap before its scroll event stays detached with webkit layout timing", async () => {
  await open();
  await evaluate(String.raw`p.bottom(); await p.frames(12); window.__swap306 = window.__noliPerf.startReply("swap-306");
    window.__noliPerf.delta(window.__swap306, "A long streamed reply that ends while the reader is reading above it.\n\n".repeat(60)); await p.frames(24); p.layoutOnRemove = true; p.reset();`);
  const order = await evaluate<{ before: string; atScroll: string | null; correctedFirst: boolean; jump: boolean }>(String.raw`const el = document.querySelector('.thread .scroll');
    const mounted = () => [...el.querySelectorAll('[data-row-id]')].map(row => row.dataset.rowId).join(' ');
    const result = { before: mounted(), atScroll: null, correctedFirst: false };
    el.addEventListener('scroll', () => {
      if (result.atScroll !== null) return;
      result.atScroll = mounted();
      result.correctedFirst = p.trace.some(r => r.kind === 'write' && r.stack.includes('ConversationRows'));
    }, { capture: true });
    el.scrollTop = el.scrollTop - 600;
    window.__noliPerf.endReply(window.__swap306);
    window.__noliPerf.appendDurable("The durable reply.\n\n".repeat(60));
    await p.frames(12);
    return { ...result, jump: p.snapshot().jump };`);
  // The rows were swapped, and the swap's clamp corrected, before the browser
  // reported the reader's scroll.
  expect(order.atScroll).not.toBeNull();
  expect(order.atScroll).not.toBe(order.before);
  expect(order.correctedFirst).toBe(true);
  expect(order.jump).toBe(true);
  const seen = `const el = document.querySelector('.thread .scroll'), top = el.getBoundingClientRect().top;
    const row = [...el.querySelectorAll('[data-row-id]')].find(node => node.getBoundingClientRect().bottom > top + 1);
    return { id: row.dataset.rowId, at: row.getBoundingClientRect().top - top, jump: p.snapshot().jump };`;
  const left = await evaluate<{ id: string; at: number; jump: boolean }>(seen);
  await evaluate(`window.__swap306b = window.__noliPerf.startReply("swap-306b");`);
  for (let i = 0; i < 4; i++) await evaluate(String.raw`window.__noliPerf.delta(window.__swap306b, "Later output ${i}.\n\n".repeat(3)); await p.frames(4);`);
  await evaluate(`p.step(0, true); window.__noliPerf.appendDurable(); await p.frames(12);`);
  const after = await evaluate<{ id: string; at: number; jump: boolean }>(seen);
  expect(after.jump).toBe(true);
  expect(after.id).toBe(left.id);
  expect(Math.abs(after.at - left.at)).toBeLessThanOrEqual(1);
}, 120000);

browserTest("a reader at the bottom stays at the bottom when the composer grows", async () => {
  const { misses, check } = await atBottom();
  await check("composer growth", `const input = document.querySelector('.composer [contenteditable="true"]'); input.focus(); for (let i = 0; i < 8; i++) { document.execCommand('insertLineBreak'); document.execCommand('insertText', false, 'Draft line ' + i); }`);
  await save("follow-306-composer");
  expect(misses).toEqual([]);
}, 120000);

browserTest("a reader who scrolled up mid-stream stays put while content keeps arriving", async () => {
  await open();
  await evaluate(`p.bottom(); await p.frames(12); window.__still306 = window.__noliPerf.startReply("still-306"); window.__noliPerf.delta(window.__still306, "Streaming before the reader scrolls. "); await p.frames(12);`);
  const point = await evaluate<{ x: number; y: number }>(`const box = document.querySelector('.thread .scroll').getBoundingClientRect(); return { x: box.x + box.width / 2, y: box.y + box.height / 2 };`);
  await view!.cdp("Input.dispatchMouseEvent", { type: "mouseWheel", ...point, deltaX: 0, deltaY: -240 });
  await evaluate(`await p.frames(12); p.reset();`);
  const before = await distance();
  expect(before.jump).toBe(true);
  for (let i = 0; i < 8; i++) {
    await evaluate(String.raw`window.__noliPerf.delta(window.__still306, "More streamed output ${i}.\n\n".repeat(4)); await p.frames(3);`);
    if (i === 4) await evaluate(`window.__noliPerf.appendDurable(); await p.frames(3);`);
    expect((await distance()).top).toBe(before.top);
  }
  await save("still-306");
  expect(await evaluate<number>("return p.trace.filter(event => event.kind === 'write').length;")).toBe(0);
  expect((await distance()).jump).toBe(true);
}, 120000);

// The same reader, placed so that it fails in any engine without depending on
// its fonts: the rows mounted above them were mounted while scrolling up and
// hold more than half the window's 800 px overscan, but not all of it, and no
// row above those was ever measured. A delta or a reply arriving below must not
// mount such a row above the reader: its measurement would replace its
// estimate under the reader's anchor and move the offset while they read.
type Engine = { open(): Promise<void>; run<T>(body: string): Promise<T> };
const inWebKit = <T>(body: string) => page!.evaluate<T>(`(async () => { const p = window.__scroll284; ${body} })()`);
for (const [name, engine] of [
  ["Chromium", view && { open: () => open(), run: evaluate }],
  ["WebKit", page && { async open() { await page.goto(`${origin}/?replies=60&older=10&backgroundThreads=1&seed=7`); await inWebKit(opening(60)); }, run: inWebKit }],
] as [string, Engine | null | undefined][]) test.skipIf(!engine)(`a reader below rows never measured stays put while content keeps arriving in ${name}`, async () => {
  const { run } = engine!;
  await engine!.open();
  await run(`p.bottom(); await p.frames(12); window.__still306 = window.__noliPerf.startReply("still-306"); window.__noliPerf.delta(window.__still306, "Streaming before the reader scrolls. "); await p.frames(12);`);
  // Up until scrolling has mounted rows the bottom never did, then on until
  // the first of them is 600 px above the viewport.
  const top = await run<number>(`const opened = new Set(p.measured), el = document.querySelector('.thread .scroll');
    const first = () => { const row = el.querySelector('[data-row-id]'); return { fresh: !opened.has(row.dataset.rowId), top: row.getBoundingClientRect().top - el.getBoundingClientRect().top }; };
    for (let steps = 0, at = first(); !at.fresh || at.top < -600; steps++, at = first()) {
      if (steps > 60) throw new Error("The reader never reached rows mounted by scrolling up");
      p.step(at.fresh ? Math.max(-240, at.top + 600) : -240);
      await p.frames(2);
    }
    return first().top;`);
  expect(top).toBeLessThanOrEqual(-400);
  expect(top).toBeGreaterThan(-800);
  await run(`await p.frames(12); p.reset();`);
  const before = await run<number>("return p.snapshot().top;");
  expect(await run<boolean>("return p.snapshot().jump;")).toBe(true);
  for (let i = 0; i < 8; i++) {
    await run(String.raw`window.__noliPerf.delta(window.__still306, "More streamed output ${i}.\n\n".repeat(4)); await p.frames(3);`);
    if (i === 4) await run(`window.__noliPerf.appendDurable(); await p.frames(3);`);
    expect(await run<number>("return p.snapshot().top;")).toBe(before);
  }
  expect(await run<number>("return p.trace.filter(event => event.kind === 'write').length;")).toBe(0);
}, 120000);

// Following no longer guesses the reader from scroll offsets, so keyboard
// focus moving up the history is reader input in its own right.
for (const from of ["first", "last"] as const) browserTest(`Shift+Tab from the ${from} control of the last row detaches before focus scrolls`, async () => {
  await open();
  await evaluate(`p.bottom(); await p.frames(12); p.reset();
    const row = [...document.querySelectorAll('.thread .row-slot')].at(-1);
    const controls = [...row.querySelectorAll('button, a[href], summary')].filter(el => el.tabIndex >= 0 && el.checkVisibility());
    if (!controls.length) throw new Error('Missing a control in the last row');
    const control = controls.${from === "first" ? "at(0)" : "at(-1)"}; control.focus({ preventScroll: true });
    control.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true }));
    await p.frames(6);`);
  expect((await distance()).jump).toBe(true);
  const before = await distance();
  await evaluate(String.raw`window.__noliPerf.appendDurable(); await p.frames(12);`);
  expect((await distance()).top).toBe(before.top);
}, 120000);
