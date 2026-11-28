// noli#338 S5: messages and cards read like T3 Code's timeline. The real
// renderer against the synthetic IPC backend, in Chromium (Bun.WebView) and in
// WebKit (Playwright's, from app/scripts/qualification, when installed;
// NOLI_BROWSER_WEBKIT=1 makes it required). NOLI_TIMELINE_SCREENSHOT_DIR
// saves light and dark captures for comparison with T3's.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import { createRequire } from "node:module";
import { mkdir } from "node:fs/promises";
import { resolve } from "node:path";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
const webkitRequired = process.env.NOLI_BROWSER_WEBKIT === "1";
const app = resolve(import.meta.dir, "../..");
const server = await createServer({ configFile: resolve(app, "vite.config.ts"), server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
await server.listen();
const address = server.httpServer!.address();
if (!address || typeof address === "string") throw new Error("Missing browser fixture address");
const origin = `http://127.0.0.1:${address.port}`;

// The spec's turns: a finished turn with an edit of two files; a turn the user
// steered; a turn whose only folded work is a compaction (so the divider shows).
const T = Date.UTC(2026, 9, 22, 9, 0);
const item = (id: string, turn: string, body: unknown, seconds: number) => ({ id, body, created_ms: T + seconds * 1000, binding_id: "binding-t3", on_path: true, entry_id: id, turn_id: turn });
const prompt = (text: string, delivery = "prompt") => ({ kind: "prompt", text, state: "sent", delivery });
const assistant = (blocks: unknown[], model: string | null = null) => ({ kind: "assistant", aborted: false, error: null, model, blocks });
const ended = { kind: "turn_ended", end: "completed", error: null, retryable: false };
const edit = { type: "tool_call", call_id: "a-edit", name: "edit", intent: "Replacing the fixed timer", result: { text: "Applied", is_error: false }, arguments: { perFileDiffPreview: [
  { path: "e2e/login.spec.ts", diff: "@@ -40,3 +40,3 @@\n-  await page.waitForTimeout(200);\n+  await waitForCookie(page, \"session\");" },
  { path: "docs/testing.md", diff: "@@ -12 +12,2 @@\n-Use fixed waits.\n+Use waitForCookie for session state.\n+Never use fixed timers." },
] } };
const pixel = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
const items = [
  // The model the thread starts on: a divider, not a work-log note.
  item("m-model", "turn-0", { kind: "marker", text: "Model: anthropic/claude-opus-4" }, -10),
  item("a-prompt", "turn-a", prompt("Fix the flaky login test and update the testing docs."), 0),
  item("a-1", "turn-a", assistant([{ type: "text", text: "I'll read the test first." }, edit]), 30),
  item("a-2", "turn-a", assistant([{ type: "text", text: "Fixed the flaky login test." }], "anthropic/claude-sonnet-4"), 190),
  item("a-end", "turn-a", ended, 191),
  item("b-prompt", "turn-b", prompt("Now run the whole suite."), 300),
  item("b-1", "turn-b", assistant([{ type: "tool_call", call_id: "b-bash", name: "bash", arguments: { command: "bun test" }, result: { text: "412 pass", is_error: false } }]), 304),
  item("b-steer", "turn-b", prompt("Skip the e2e tests, they need a browser.", "steer"), 330),
  item("b-2", "turn-b", assistant([{ type: "text", text: "All 412 unit tests pass with e2e excluded." }], "anthropic/claude-sonnet-4"), 380),
  item("b-end", "turn-b", ended, 381),
  item("c-prompt", "turn-c", prompt("Summarise where we are."), 500),
  item("c-compact", "turn-c", { kind: "compaction", tokens_before: 182000, summary: "Fixed the login flake; the unit suite passes." }, 510),
  item("c-1", "turn-c", assistant([{ type: "text", text: "The flake is fixed and the unit suite passes." }], "anthropic/claude-sonnet-4"), 520),
  item("c-end", "turn-c", ended, 521),
  // A stop with a recorded cause, whose full diagnostic must stay reachable from the keyboard.
  item("d-prompt", "turn-d", prompt("Deploy the branch."), 600),
  item("d-end", "turn-d", { kind: "turn_ended", end: "interrupted", error: "Tool budget exhausted\nat step 4 of the deploy", retryable: false }, 610),
  // A final answer that is only an image: nothing to copy.
  item("e-prompt", "turn-e", prompt("Show me the chart."), 700),
  item("e-1", "turn-e", assistant([{ type: "image", mime_type: "image/png", data: pixel }], "anthropic/claude-sonnet-4"), 710),
  item("e-end", "turn-e", ended, 711),
];
// The workspace lists the turn's files in another order, so Open diff must choose its file, not the first change.
const changes = [{ path: "docs/testing.md", kind: "modified", additions: 2, deletions: 1 }, { path: "e2e/login.spec.ts", kind: "modified", additions: 1, deletions: 1 }];
let fixture = await Bun.file(resolve(app, "scripts/background-profile/ipc.js")).text();
const workspace = "item: { changes: [], checked_ms: Date.now(), thread_id: request.thread_id }";
if (!fixture.includes(workspace)) throw new Error("Missing workspace stream fixture");
fixture = fixture.replace(workspace, `item: { changes: ${JSON.stringify(changes)}, checked_ms: Date.now(), thread_id: request.thread_id }`);
const probe = String.raw`(() => {
  const frame = () => { const next = Promise.withResolvers(); requestAnimationFrame(next.resolve); return next.promise; };
  window.__t3 = {
    frames: async n => { for (let i = 0; i < n; i++) await frame(); },
    wait: async selector => { for (let i = 0; i < 600; i++) { if (document.querySelector(selector)) return; await frame(); } throw new Error('Missing ' + selector); },
    sleep: ms => { const next = Promise.withResolvers(); setTimeout(next.resolve, ms); return next.promise; },
    // A reader's scroll to the top or the end: upward input detaches the timeline from following.
    scroll: async end => { const el = document.querySelector('.thread .scroll'); const top = end ? el.scrollHeight : 0; el.dispatchEvent(new WheelEvent('wheel', { deltaY: top - el.scrollTop, bubbles: true })); el.scrollTop = top; el.dispatchEvent(new Event('scroll')); for (let i = 0; i < 20; i++) await frame(); },
    copied: null,
  };
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async text => { window.__t3.copied = text; } } });
})();`;
const init = `window.__NOLI_FIXTURE__ = ${JSON.stringify({ threads: { "thread-t3": { title: "Fix the flaky login test", items } } })};\n${fixture}\n${probe}`;

/** Page scripts and pointer input, whichever browser runs them. */
type Clip = { x: number; y: number; width: number; height: number };
interface Browser { load(scheme: "light" | "dark"): Promise<void>; run<T>(body: string): Promise<T>; pointer(x: number, y: number): Promise<void>; shot(path: string, clip: Clip): Promise<void>; close(): void }

let chrome: Bun.WebView | null = null;
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Headless Chromium reports no hover-capable pointer, so `(hover: hover)` rules, such as the
  // meta row's reveal, would not apply: report a mouse, as a desktop has.
  const mouse = "--blink-settings=primaryHoverType=2,availableHoverTypes=2,primaryPointerType=4,availablePointerTypes=4";
  // Tall enough that the windowed timeline keeps every turn of the fixture mounted.
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  chrome = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox", mouse] : [mouse]), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1800 });
  await chrome.navigate("about:blank");
  await chrome.cdp("Page.addScriptToEvaluateOnNewDocument", { source: init });
} catch (error) {
  if (required) { await server.close(); throw error; }
  console.warn(`Skipping Chromium T3 message tests: ${String(error)}`);
  chrome = null;
}
const query = "replies=0&older=0&backgroundThreads=0&seed=7";
const chromium: Browser | null = chrome && {
  async load(scheme) {
    await chrome!.cdp("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: scheme }] });
    await chrome!.navigate(`${origin}/?${query}`);
  },
  run: <T>(body: string) => chrome!.evaluate<T>(`(async () => { const p = window.__t3; ${body} })()`),
  async pointer(x, y) { await chrome!.cdp("Input.dispatchMouseEvent", { type: "mouseMoved", x, y }); },
  async shot(path, clip) { const image = await chrome!.cdp("Page.captureScreenshot", { format: "png", clip: { ...clip, scale: 1 } }) as { data: string }; await Bun.write(path, Buffer.from(image.data, "base64")); },
  close() { chrome!.close(); },
};

// Playwright is the qualification package's dependency, not the app's, and may
// not be installed: it is resolved there at run time, so its types are local.
interface PlaywrightPage { goto(url: string): Promise<unknown>; evaluate<T>(expression: string): Promise<T>; emulateMedia(options: { colorScheme: "light" | "dark" }): Promise<void>; mouse: { move(x: number, y: number): Promise<void> }; screenshot(options: { path: string; clip: Clip }): Promise<unknown> }
interface PlaywrightBrowser { newContext(options: { viewport: { width: number; height: number } }): Promise<{ addInitScript(script: { content: string }): Promise<void>; newPage(): Promise<PlaywrightPage> }>; close(): Promise<void> }
let webkitBrowser: PlaywrightBrowser | null = null;
try {
  const playwright = createRequire(resolve(app, "scripts/qualification/package.json"))("playwright") as { webkit: { launch(): Promise<PlaywrightBrowser> } };
  webkitBrowser = await playwright.webkit.launch();
} catch (error) {
  if (webkitRequired) { chromium?.close(); await server.close(); throw error; }
  console.warn(`Skipping WebKit T3 message tests (install app/scripts/qualification and its WebKit): ${String(error)}`);
}
const context = await webkitBrowser?.newContext({ viewport: { width: 1440, height: 1800 } });
await context?.addInitScript({ content: init });
const page = await context?.newPage();
const webkit: Browser | null = page ? {
  async load(scheme) { await page.emulateMedia({ colorScheme: scheme }); await page.goto(`${origin}/?${query}`); },
  run: <T>(body: string) => page.evaluate<T>(`(async () => { const p = window.__t3; ${body} })()`),
  async pointer(x, y) { await page.mouse.move(x, y); },
  async shot(path, clip) { await page.screenshot({ path, clip }); },
  close() { void webkitBrowser!.close(); },
} : null;
afterAll(async () => { chromium?.close(); webkit?.close(); await server.close(); });

async function open(browser: Browser, scheme: "light" | "dark" = "light") {
  await browser.load(scheme);
  await browser.run(`await p.wait('[data-thread-key="local/thread-t3"] .row-hit'); document.querySelector('[data-thread-key="local/thread-t3"] .row-hit').click(); await p.wait('.thread .row-slot'); await p.wait('.turn-files'); await p.frames(20);`);
}
/** The centre of the first element matching `selector`, scrolled into view. */
const centre = (browser: Browser, selector: string) => browser.run<{ x: number; y: number }>(`const el = document.querySelector(${JSON.stringify(selector)}); el.scrollIntoView({ block: 'center' }); await p.frames(4); const r = el.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 };`);
/** An element's opacity once its 200 ms reveal has run, waiting up to 3 s for a loaded machine. */
const opacity = (browser: Browser, selector: string, expected: string) => browser.run<string>(`const el = document.querySelector(${JSON.stringify(selector)});
  for (let i = 0; i < 30 && getComputedStyle(el).opacity !== ${JSON.stringify(expected)}; i++) await p.sleep(100);
  return getComputedStyle(el).opacity;`);

for (const [name, browser] of [["Chromium", chromium], ["WebKit", webkit]] as const) {
  test.skipIf(!browser)(`a steer is named above its bubble, and each message's meta sits outside it, revealed on hover or focus in ${name}`, async () => {
    await open(browser!);
    const steer = await browser!.run<{ marker: string; above: boolean; tooltip: string | null }>(`const message = [...document.querySelectorAll('.user-message')].find(m => m.textContent.includes('Skip the e2e tests'));
      const marker = message.querySelector('.delivery-marker'), bubble = message.querySelector('.bubble');
      return { marker: [...marker.childNodes].filter(node => node.nodeType === 3).map(node => node.textContent).join('').trim(), above: marker.getBoundingClientRect().bottom <= bubble.getBoundingClientRect().top, tooltip: marker.getAttribute('data-tooltip') };`);
    expect(steer).toEqual({ marker: "Steer", above: true, tooltip: "Steered the agent while it worked" });
    // Outside the bubble: below it, never inside.
    const layout = await browser!.run<{ inside: boolean; below: boolean; text: string }>(`const message = document.querySelector('.user-message'), meta = message.querySelector('.message-meta'), bubble = message.querySelector('.bubble');
      return { inside: !!meta.closest('.bubble'), below: meta.getBoundingClientRect().top >= bubble.getBoundingClientRect().bottom, text: meta.textContent.trim() };`);
    expect(layout.inside).toBe(false);
    expect(layout.below).toBe(true);
    expect(layout.text).toMatch(/\d{1,2}:\d{2}/);
    // Bun.WebView shares one Chromium across test files, so the mouse this file asks for applies only
    // when it launched that Chromium; without a hover-capable pointer the row is always shown, as on touch.
    const hover = await browser!.run<boolean>(`return matchMedia('(hover: hover)').matches;`);
    if (!hover) {
      console.warn(`${name} reports no hover-capable pointer: checking the touch rule, not the hover reveal`);
      expect(await opacity(browser!, ".user-message .message-meta", "1")).toBe("1");
      return;
    }
    await browser!.pointer(2, 2);
    expect(await opacity(browser!, ".user-message .message-meta", "0")).toBe("0");
    const { x, y } = await centre(browser!, ".user-message .bubble");
    await browser!.pointer(x, y);
    expect(await opacity(browser!, ".user-message .message-meta", "1")).toBe("1");
    // Keyboard: focusing its Copy reveals the row without a pointer.
    await browser!.pointer(2, 2);
    expect(await opacity(browser!, ".user-message .message-meta", "0")).toBe("0");
    await browser!.run(`document.querySelector('.user-message [aria-label="Copy full message"]').focus();`);
    expect(await opacity(browser!, ".user-message .message-meta", "1")).toBe("1");
    await browser!.run(`document.activeElement.blur();`);
  }, 120000);

  test.skipIf(!browser)(`Copy shows on each finished turn's final answer only, and copies the answer, in ${name}`, async () => {
    await open(browser!);
    // Every final answer's meta row, from the top of the windowed timeline to its end, in order.
    const answers = () => browser!.run<{ text: string; copy: boolean; image: boolean }[]>(`const seen = new Map();
      for (const end of [false, true]) {
        await p.scroll(end);
        for (const row of document.querySelectorAll('.row.assistant')) {
          const key = row.closest('[data-row-id]').dataset.rowId;
          if (row.querySelector('.answer-meta') && !seen.has(key)) seen.set(key, { text: row.querySelector('.blocks > div').textContent.trim(), copy: !!row.querySelector('[aria-label="Copy response"]'), image: !!row.querySelector('.assistant-image') });
        }
      }
      return [...seen.values()];`);
    // An image-only answer has its time but nothing to copy (T3's resolveAssistantMessageCopyState).
    const expected = [
      { text: "Fixed the flaky login test.", copy: true, image: false },
      { text: "All 412 unit tests pass with e2e excluded.", copy: true, image: false },
      { text: "The flake is fixed and the unit suite passes.", copy: true, image: false },
      { text: "", copy: false, image: true },
    ];
    expect(await answers()).toEqual(expected);
    // Opening the first turn's work shows its commentary, which gets no meta.
    await browser!.run(`await p.scroll(false); document.querySelector('.turn-fold').click(); await p.frames(20);`);
    expect(await browser!.run<boolean>(`return document.querySelector('.thread .timeline').textContent.includes("I'll read the test first.");`)).toBe(true);
    expect(await answers()).toEqual(expected);
    await browser!.run(`await p.scroll(false); const row = [...document.querySelectorAll('.row.assistant')].find(row => row.textContent.includes('Fixed the flaky login test.')); row.querySelector('[aria-label="Copy response"]').click(); await p.sleep(50);`);
    expect(await browser!.run<string>(`return p.copied;`)).toBe("Fixed the flaky login test.");
  }, 120000);

  test.skipIf(!browser)(`the changed-files card totals the turn and Open diff opens the Changes view at its first file in ${name}`, async () => {
    await open(browser!);
    const header = await browser!.run<string>(`return document.querySelector('.turn-files header').textContent.replace(/\\s+/g, ' ').trim();`);
    expect(header).toContain("2 changed files");
    expect(header).toContain("+3−2");
    expect(header).toContain("Open diff");
    // A tree, folders closed: the two directories, not the files.
    expect(await browser!.run<string[]>(`return [...document.querySelectorAll('.turn-files .entry')].map(row => row.querySelector('.name').textContent);`)).toEqual(["docs", "e2e"]);
    await browser!.run(`[...document.querySelectorAll('.turn-files header button')].find(button => button.textContent.trim() === 'Open diff').click(); await p.wait('.file[aria-current="true"]'); await p.frames(10);`);
    expect(await browser!.run<string>(`return document.querySelector('.file[aria-current="true"]').dataset.path;`)).toBe("e2e/login.spec.ts");
  }, 120000);

  test.skipIf(!browser)(`a compaction reads in sentence case, its summary behind the divider, in ${name}`, async () => {
    await open(browser!);
    const divider = await browser!.run<{ text: string; transform: string; summary: boolean }>(`const label = [...document.querySelectorAll('.divider-label')].find(el => el.textContent.includes('Context compacted'));
      return { text: label.textContent.trim(), transform: getComputedStyle(label).textTransform, summary: document.querySelector('.thread .timeline').textContent.includes('the unit suite passes.') && document.querySelector('.compaction-summary') !== null };`);
    expect(divider).toEqual({ text: "Context compacted from 182k tokens", transform: "none", summary: false });
    await browser!.run(`[...document.querySelectorAll('.divider-label')].find(el => el.textContent.includes('Context compacted')).click(); await p.frames(10);`);
    expect(await browser!.run<string>(`return document.querySelector('.compaction-summary').textContent.trim();`)).toBe("Fixed the login flake; the unit suite passes.");
  }, 120000);

  test.skipIf(!browser)(`a model change reads as a divider and an interrupt keeps its diagnostic behind a keyboard disclosure in ${name}`, async () => {
    await open(browser!);
    // Through the real conversation rows: a divider, not a work-log note.
    expect(await browser!.run<{ divider: boolean; note: boolean }>(`await p.scroll(false); const text = el => el.textContent.replace(/\\s+/g, ' ').trim();
      return { divider: [...document.querySelectorAll('.divider-label')].some(el => text(el) === 'Switched to anthropic/claude-opus-4'), note: [...document.querySelectorAll('.activity-stream, .activity-head')].some(el => el.textContent.includes('Model: anthropic')) };`)).toEqual({ divider: true, note: false });
    const stop = await browser!.run<{ divider: string; summary: string; focusable: boolean }>(`await p.scroll(true); const divider = document.querySelector('.divider.interrupted');
      const summary = divider.closest('[data-row-id]').querySelector('.error-event summary');
      summary.focus();
      return { divider: divider.textContent.replace(/\\s+/g, ' ').trim(), summary: summary.textContent.trim(), focusable: document.activeElement === summary };`);
    expect(stop).toEqual({ divider: "Run interrupted · Tool budget exhausted", summary: "Details", focusable: true });
    await browser!.run(`document.activeElement.click(); await p.frames(6);`);
    expect(await browser!.run<string>(`return document.querySelector('.divider.interrupted').closest('[data-row-id]').querySelector('.error-event pre').textContent;`)).toBe("Tool budget exhausted\nat step 4 of the deploy");
  }, 120000);
}

test.skipIf(!chromium && !webkit)("captures for comparison with T3's", async () => {
  const out = process.env.NOLI_TIMELINE_SCREENSHOT_DIR;
  if (!out) return;
  await mkdir(out, { recursive: true });
  for (const [name, browser] of [["chromium", chromium], ["webkit", webkit]] as const) {
    if (!browser) continue;
    for (const scheme of ["light", "dark"] as const) {
      await open(browser, scheme);
      const clip = await browser.run<Clip>(`const r = document.querySelector('.thread .scroll').getBoundingClientRect(); return { x: r.left, y: r.top, width: r.width, height: r.height };`);
      // A pointer over the first message, then over the first final answer, reveals each meta row.
      for (const [state, selector] of [["prompt-hover", ".user-message .bubble"], ["answer-hover", ".row.assistant .blocks"]] as const) {
        await browser.run(`document.querySelector('.thread .scroll').scrollTop = 0; await p.frames(10);`);
        const { x, y } = await browser.run<{ x: number; y: number }>(`const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return { x: r.left + Math.min(40, r.width / 2), y: r.top + r.height / 2 };`);
        await browser.pointer(x, y);
        await browser.run(`await p.sleep(300);`);
        await browser.shot(`${out}/noli-messages-${state}-${name}-${scheme}.png`, clip);
      }
      await browser.pointer(2, 2);
      await browser.run(`const s = document.querySelector('.thread .scroll'); s.scrollTop = s.scrollHeight; await p.frames(10); await p.sleep(300);`);
      await browser.shot(`${out}/noli-messages-end-${name}-${scheme}.png`, clip);
    }
  }
}, 120000);
