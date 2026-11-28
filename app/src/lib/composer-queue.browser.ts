// Real composer + production store, synthetic IPC only. Included in `bun run test:browser`.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
let view: Bun.WebView | null = null;
try {
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0 ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1000 });
} catch (error) {
  if (required) throw error;
  console.warn(`Skipping composer queue browser tests: ${String(error)}`);
}
const server = view ? await createServer({ server: { host: "127.0.0.1", port: 0, strictPort: false }, clearScreen: false, logLevel: "error" }) : null;
afterAll(async () => { view?.close(); await server?.close(); });
if (server) await server.listen();
const address = server?.httpServer!.address();
if (view && (!address || typeof address === "string")) throw new Error("Missing composer fixture address");
if (view) {
  await view.navigate("about:blank");
  await view.cdp("Page.addScriptToEvaluateOnNewDocument", { source: await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text() });
}
const browserTest = test.skipIf(!view);
const COMPOSER = ".thread .composer-slot .prompt-input";
const probe = "window.__noliPerf.queueProbe";
// Resolve inside Chromium's module graph; a static Bun import would mutate a different store.
const storeImport = "const { store } = await import('/src/lib/store.svelte.ts');";
const evaluate = <T = unknown>(code: string) => view!.evaluate<T>(code);
async function frames() {
  await evaluate(`(() => { const { promise, resolve } = Promise.withResolvers(); requestAnimationFrame(() => requestAnimationFrame(resolve)); return promise; })()`);
}
async function waitFor(condition: string) {
  await evaluate(`(async () => {
    const deadline = performance.now() + 30000;
    while (!(${condition})) {
      if (performance.now() > deadline) throw new Error(${JSON.stringify(`Composer condition timed out: ${condition}`)});
      const { promise, resolve } = Promise.withResolvers(); requestAnimationFrame(resolve); await promise;
    }
  })()`);
}
async function fill(text: string) {
  await evaluate(`(() => {
    const input = document.querySelector(${JSON.stringify(COMPOSER)});
    input.focus(); input.textContent = ${JSON.stringify(text)};
    input.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await frames();
}
async function enter(modifiers = 0, autoRepeat = false) {
  await evaluate(`document.querySelector(${JSON.stringify(COMPOSER)}).focus()`);
  await view!.cdp("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, modifiers, autoRepeat, text: "\r" });
  await view!.cdp("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, modifiers });
  await frames();
}
async function open() {
  if (!address || typeof address === "string") throw new Error("Missing fixture address");
  await view!.navigate(`http://127.0.0.1:${address.port}/?replies=2&older=0&backgroundThreads=0&seed=7`);
  await waitFor(`document.querySelector('[data-thread-key="local/thread-long"] .row-hit')`);
  await evaluate(`document.querySelector('[data-thread-key="local/thread-long"] .row-hit').click()`);
  await waitFor(`document.querySelector(${JSON.stringify(COMPOSER)})`);
  await evaluate(`window.__busy = window.__noliPerf.startReply()`);
  await frames();
}
async function queue(text: string) {
  await fill(text); await enter();
  await waitFor(`${probe}.snapshot().queue.items.some(item => item.text === ${JSON.stringify(text)})`);
}
const queuedTexts = () => evaluate<string[]>(`${probe}.snapshot().queue.items.map(item => item.text)`);
const turnTexts = () => evaluate<string[]>(`${probe}.snapshot().turns.map(item => item.text)`);

browserTest("empty Enter steers one FIFO head, optimistically, and held Enter cannot drain the rest", async () => {
  await open();
  await queue("FIFO first"); await queue("FIFO second");
  await evaluate(`${probe}.hold('queued.steer')`);
  await enter();
  await waitFor(`${probe}.snapshot().gated.some(gate => gate.command === 'queued.steer')`);
  expect(await queuedTexts()).toEqual(["FIFO first", "FIFO second"]); // Server admission is still blocked.
  expect(await evaluate<string[]>(`[...document.querySelectorAll('.queue .q-text')].map(row => row.textContent)`)).toEqual(["FIFO second"]);
  expect(await evaluate<string[]>(`[...document.querySelectorAll('.thread .row.user')].map(row => row.textContent).filter(text => text.includes('FIFO'))`)).toEqual([expect.stringContaining("FIFO first")]);
  await enter(0, true);
  expect(await evaluate<number>(`${probe}.snapshot().calls.filter(call => call.command === 'queued.steer').length`)).toBe(1);
  expect(await evaluate<number>(`${probe}.release('queued.steer')`)).toBe(1);
  await waitFor(`${probe}.snapshot().turns.length === 1`);
  expect(await queuedTexts()).toEqual(["FIFO second"]);
  await enter();
  await waitFor(`${probe}.snapshot().turns.length === 2`);
  expect(await turnTexts()).toEqual(["FIFO first", "FIFO second"]);
  expect(await evaluate<string[]>(`${probe}.snapshot().turns.map(turn => turn.delivery)`)).toEqual(["steer", "steer"]);
  expect(await queuedTexts()).toEqual([]);
  await enter();
  expect(await turnTexts()).toEqual(["FIFO first", "FIFO second"]);
}, 120000);

browserTest("a second Enter promotes a just-queued follow-up before its admission reply", async () => {
  await open();
  await evaluate(`${probe}.hold('queued.add')`);
  await fill("Pending FIFO head"); await enter();
  await waitFor(`${probe}.snapshot().gated.some(gate => gate.command === 'queued.add')`);
  await waitFor(`document.querySelector('.queue .q-saving') && !document.querySelector(${JSON.stringify(COMPOSER)}).textContent`);
  await enter();
  expect(await evaluate<number>(`document.querySelectorAll('.queue .q-text').length`)).toBe(0);
  expect(await evaluate<boolean>(`[...document.querySelectorAll('.thread .row.user')].some(row => row.textContent.includes('Pending FIFO head'))`)).toBe(true);
  expect(await turnTexts()).toEqual([]);
  expect(await evaluate<number>(`${probe}.release('queued.add')`)).toBe(1);
  await waitFor(`${probe}.snapshot().turns.length === 1`);
  expect(await turnTexts()).toEqual(["Pending FIFO head"]);
  expect(await queuedTexts()).toEqual([]);
}, 120000);

browserTest("empty Enter preserves newline, IME, attachments, edits, unavailable steering and held idle queues", async () => {
  await open(); await queue("Guarded FIFO head");
  await enter(8); // Shift+Enter remains a newline.
  expect(await evaluate<string>(`document.querySelector(${JSON.stringify(COMPOSER)}).innerText`)).toContain("\n");
  await fill("");
  await evaluate(`document.querySelector(${JSON.stringify(COMPOSER)}).dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, isComposing: true }))`);
  await frames();
  await enter(2); await enter(4); await enter(1); // Ctrl, Meta and Alt are not plain Enter.
  expect(await turnTexts()).toEqual([]);
  await evaluate(`(async () => { ${storeImport} store.setComposerImages(store.composerDraft(store.composerKey), [{ name: 'draft.png', mime_type: 'image/png', data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=' }]); })()`);
  await frames(); await enter();
  await waitFor(`${probe}.snapshot().queue.items.length === 2`);
  expect(await queuedTexts()).toEqual(["Guarded FIFO head", ""]);
  expect(await evaluate<string>(`${probe}.snapshot().queue.items[1].images[0].name`)).toBe("draft.png");
  await evaluate(`document.querySelector('[aria-label="Edit queued message"]').click()`);
  await fill(""); await enter();
  expect(await turnTexts()).toEqual([]);
  expect(await queuedTexts()).toEqual(["Guarded FIFO head", ""]);
  await evaluate(`document.querySelector('[aria-label="Cancel editing queued message"]').click()`);
  await evaluate(`(async () => { ${storeImport} store.open.snapshot.live.capabilities = store.open.snapshot.live.capabilities.filter(capability => capability !== 'steer'); })()`);
  await frames(); await enter();
  expect(await turnTexts()).toEqual([]);
  expect(await queuedTexts()).toEqual(["Guarded FIFO head", ""]);
  await evaluate(`(() => { window.__noliPerf.endReply(window.__busy); ${probe}.holdQueue('restarted'); })()`);
  await frames(); await enter();
  await waitFor(`${probe}.snapshot().queue.held === null`);
  expect(await queuedTexts()).toEqual(["Guarded FIFO head", ""]);
  expect(await turnTexts()).toEqual([]);
  expect(await evaluate<string[]>(`window.__noliPerf.unhandled`)).toEqual([]);
}, 120000);

browserTest("empty Enter in an agent question never promotes a queued follow-up", async () => {
  await open(); await queue("Question keeps FIFO head");
  await evaluate(`(async () => {
    ${storeImport}
    store.open.snapshot.items = [...store.open.snapshot.items, {
      id: 'shortcut-question', binding_id: store.open.snapshot.thread.binding_id, entry_id: null,
      turn_id: null, on_path: true, created_ms: Date.now(),
      body: { kind: 'input', request_id: 'shortcut-question', title: 'Continue?', state: 'live', answer: null, prompt: { kind: 'confirm', message: 'Continue?' } }
    }];
  })()`);
  await waitFor(`document.querySelector('[aria-label="Agent question"]')`);
  await enter();
  expect(await queuedTexts()).toEqual(["Question keeps FIFO head"]);
  expect(await turnTexts()).toEqual([]);
}, 120000);

browserTest("skill completion keeps native text through deletion, undo and optimistic send without rerendering history", async () => {
  await open();
  await evaluate(`(() => { window.__noliPerf.endReply(window.__busy); window.__noliPerf.fixture.commands = [
    { name: 'skill:review', source: 'skill', description: 'Review changes for correctness', hint: 'arguments' },
    { name: 'skill:review-loop', source: 'skill', description: 'Review and fix changes', hint: 'arguments' }
  ]; document.querySelector(${JSON.stringify(COMPOSER)}).focus(); })()`);
  await view!.cdp("Input.insertText", { text: "Use /rev" });
  await waitFor(`document.querySelectorAll('.skill-option').length === 2`);
  const key = async (key: string, code: string, keyCode: number, modifiers = 0) => {
    await view!.cdp("Input.dispatchKeyEvent", { type: "keyDown", key, code, windowsVirtualKeyCode: keyCode, modifiers });
    await view!.cdp("Input.dispatchKeyEvent", { type: "keyUp", key, code, windowsVirtualKeyCode: keyCode, modifiers });
    await frames();
  };
  await key("Tab", "Tab", 9);
  await waitFor(`document.querySelector(${JSON.stringify(COMPOSER + " .skill-chip")})`);
  const draftText = () => evaluate<string>(`(async () => { ${storeImport} return store.composerDraft(store.composerKey).text; })()`);
  expect(await draftText()).toBe("Use /skill:review ");
  await key("Backspace", "Backspace", 8); // Trailing space, then the whole atom.
  await key("Backspace", "Backspace", 8);
  expect(await draftText()).toBe("Use ");
  await key("z", "KeyZ", 90, 2);
  expect(await draftText()).toBe("Use /skill:review");
  expect(await evaluate<boolean>(`!!document.querySelector(${JSON.stringify(COMPOSER + " .skill-chip")})`)).toBe(true);
  await view!.cdp("Input.insertText", { text: " these changes" });
  await evaluate(`${probe}.hold('turns.send')`);
  await enter();
  await waitFor(`document.querySelector('.row.user .skill-chip')`);
  expect(await evaluate<string>(`document.querySelector('.row.user .skill-chip').textContent`)).toBe("review");
  expect(await evaluate<boolean>(`!!document.querySelector('.row.user .skill-chip svg')`)).toBe(true);
  expect(await evaluate<string[]>(`${probe}.snapshot().turns.map(turn => turn.text)`)).toEqual([]);
  await evaluate(`${probe}.release('turns.send')`);
  await waitFor(`${probe}.snapshot().turns.length === 1`);
  expect(await turnTexts()).toEqual(["Use /skill:review these changes"]);
  // Typing another skill must not replace an already rendered message's DOM.
  await evaluate(`window.__skillMessage = document.querySelector('.row.user .skill-chip')`);
  await view!.cdp("Input.insertText", { text: "$review-loop" });
  await waitFor(`document.querySelectorAll('.skill-option').length === 1`);
  await key("Tab", "Tab", 9);
  expect(await draftText()).toBe("/skill:review-loop ");
  expect(await evaluate<boolean>(`window.__skillMessage === document.querySelector('.row.user .skill-chip')`)).toBe(true);
  expect(await evaluate<string[]>(`window.__noliPerf.unhandled`)).toEqual([]);
}, 120000);
