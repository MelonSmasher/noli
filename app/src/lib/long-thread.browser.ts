// Long-thread regression guards (#326): the real renderer on the synthetic
// integrator-shaped thread (2,848 items, a 300-entry work log at its end),
// synthetic IPC only. Counters, never clocks: each fails on the old code.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import { ACTIVITY_ROW_ENTRIES } from "@melonsmasher/noli-presentation/timeline";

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
  console.warn(`Skipping long-thread browser tests: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server.close(); });
const browserTest = test.skipIf(!view);
const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
// Counts per-element animation queries, document-wide discovery and
// structured clones (Svelte snapshots clone every value with it).
const probe = String.raw`(() => {
  const counts = { elementAnimations: 0, documentAnimations: 0, clones: 0 };
  const elementAnimations = Element.prototype.getAnimations;
  Element.prototype.getAnimations = function (...args) { counts.elementAnimations++; return elementAnimations.apply(this, args); };
  const documentAnimations = Document.prototype.getAnimations;
  Document.prototype.getAnimations = function (...args) { counts.documentAnimations++; return documentAnimations.apply(this, args); };
  const clone = window.structuredClone;
  window.structuredClone = (...args) => { counts.clones++; return clone(...args); };
  window.__long326 = {
    counts,
    reset() { for (const key of Object.keys(counts)) counts[key] = 0; },
    async frames(n = 12) { for (let i = 0; i < n; i++) { const next = Promise.withResolvers(); requestAnimationFrame(next.resolve); await next.promise; } },
    async ready() {
      for (let i = 0; i < 1200; i++) {
        if (document.querySelector('.thread [data-row-id]') && document.querySelector('.thread .scroll')?.getAttribute('aria-busy') !== 'true') return;
        await this.frames(1);
      }
      throw new Error('The conversation never finished opening');
    },
  };
})();`;
if (view) {
  await view.navigate("about:blank");
  await view.cdp("Page.addScriptToEvaluateOnNewDocument", { source: fixture + "\n" + probe });
}
const evaluate = <T>(code: string) => view!.evaluate<T>(`(async () => { const p = window.__long326; ${code} })()`);
type Counts = { elementAnimations: number; documentAnimations: number; clones: number };
const counts = () => evaluate<Counts>("return { ...p.counts };");

async function open() {
  await view!.navigate(`${origin}/?shape=integrator&backgroundThreads=0&seed=7`);
  await evaluate(`
    for (let i = 0; i < 600 && !document.querySelector('[data-thread-key="local/thread-long"] .row-hit'); i++) await p.frames(1);
    document.querySelector('[data-thread-key="local/thread-long"] .row-hit').click();
    await p.ready();
    await p.frames(30);`);
}

browserTest("a long turn's work log mounts no entries closed, and only the chunks near its list's viewport open", async () => {
  await open();
  const closed = await evaluate<{ entries: number; rows: number }>(`
    return { entries: document.querySelectorAll('.thread [data-activity-id]').length, rows: document.querySelectorAll('.thread [data-row-id]').length };`);
  // The fixture's newest work log has about 300 entries; closed, it is one T3 summary row (noli#338).
  expect(closed.entries).toBe(0);
  expect(closed.rows).toBeGreaterThan(1);
  const opened = await evaluate<{ entries: number; chunks: number; mounted: number }>(`
    const group = [...document.querySelectorAll('.thread [data-work-group]')].at(-1);
    group.querySelector('.activity-head').click(); await p.frames(20);
    const chunks = [...group.querySelectorAll('[data-chunk]')];
    return { entries: group.querySelectorAll('[data-activity-id]').length, chunks: chunks.length, mounted: chunks.filter(chunk => chunk.childElementCount).length };`);
  expect(opened.chunks).toBeGreaterThan(3);
  expect(opened.entries).toBeGreaterThan(0);
  expect(opened.mounted).toBeLessThanOrEqual(3);
  expect(opened.entries).toBeLessThanOrEqual(3 * ACTIVITY_ROW_ENTRIES);
}, 120000);

browserTest("typing into the dock never queries the animations of every live row", async () => {
  await open();
  await evaluate(`document.querySelector('.thread .composer-slot [contenteditable="true"], .thread .composer-slot textarea').focus(); await p.frames(4); p.reset();`);
  for (const char of "long threads type fast") {
    await view!.cdp("Input.dispatchKeyEvent", { type: "keyDown", key: char, text: char, unmodifiedText: char });
    await view!.cdp("Input.dispatchKeyEvent", { type: "keyUp", key: char });
    await evaluate("await p.frames(1);");
  }
  await evaluate("await p.frames(4);");
  const typed = await counts();
  // One document-wide discovery per frame with DOM changes, never one query per mounted live row.
  expect(typed.elementAnimations).toBe(0);
  expect(typed.documentAnimations).toBeGreaterThan(0);
  expect(typed.documentAnimations).toBeLessThanOrEqual(2 * "long threads type fast".length + 8);
}, 120000);

browserTest("live events cost the same however long the thread has been open and working", async () => {
  await open();
  // Clones per working cycle, measured early and again after 200 more cycles.
  const cycle = async () => {
    await evaluate("await window.__noliPerf.agent.replay(5); await p.frames(6); p.reset(); await window.__noliPerf.agent.replay(20); await p.frames(6);");
    return (await counts()).clones / 20;
  };
  const early = await cycle();
  await evaluate("await window.__noliPerf.agent.replay(200); await p.ready(); await p.frames(12);");
  const later = await cycle();
  // Live order positions grow with every cycle; reading them must not.
  expect(later).toBeLessThanOrEqual(early * 1.25 + 20);
}, 180000);

browserTest("a long work log is one row whose open list keeps its place and follows its end", async () => {
  await open();
  const shown = await evaluate<{ atEnd: boolean; last: boolean; first: boolean; height: number }>(`
    const group = [...document.querySelectorAll('.thread [data-work-group]')].at(-1);
    group.querySelector('.activity-head').click(); await p.frames(20);
    const list = group.querySelector('.work-list');
    list.scrollTop = list.scrollHeight; await p.frames(20);
    const chunks = [...list.querySelectorAll(':scope > [data-chunk]')];
    return {
      atEnd: list.scrollHeight - list.scrollTop - list.clientHeight <= 4,
      last: chunks.at(-1).childElementCount > 0, first: chunks[0].childElementCount > 0,
      height: list.getBoundingClientRect().height,
    };`);
  // One mounted row per log; its open list is capped at min(18rem, 50vh) and windows its chunks.
  expect(shown.height).toBeLessThanOrEqual(288.5);
  expect(shown.atEnd).toBe(true);
  expect({ last: shown.last, first: shown.first }).toEqual({ last: true, first: false });
  // New entries keep a list that is at its end at its end.
  expect(await evaluate<boolean>(`await window.__noliPerf.agent.replay(5); await p.ready(); await p.frames(20);
    const list = [...document.querySelectorAll('.thread [data-work-group] .work-list')].at(-1);
    return !!list && list.scrollHeight - list.scrollTop - list.clientHeight <= 4;`)).toBe(true);
}, 120000);

browserTest("switching away and back reopens the agent's newest work", async () => {
  await open();
  await evaluate(`await window.__noliPerf.agent.replay(30); await p.ready(); await p.frames(12);
    document.querySelector('[data-thread-key="local/thread-short-1"] .row-hit').click(); await p.frames(30);
    document.querySelector('[data-thread-key="local/thread-long"] .row-hit').click(); await p.ready(); await p.frames(30);`);
  // Reopened at its end (#333), the newest work is the last row: its work log. A fresh open
  // list starts at its top, as T3's does; scrolled to its end, it mounts the newest call.
  const reopened = await evaluate<{ last: string; gap: number; lastRowIsLog: boolean; shown: boolean }>(`const last = window.__noliPerf.agent.stats().lastCall;
    const scroll = document.querySelector('.thread .scroll');
    const gap = Math.round(scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight);
    const row = [...document.querySelectorAll('.thread [data-row-id]')].at(-1);
    const group = [...row.querySelectorAll('[data-work-group]')].at(-1);
    group?.querySelector(':scope > .work-row > .activity-head').click(); await p.frames(20);
    const list = group?.querySelector('.work-list'); if (list) { list.scrollTop = list.scrollHeight; list.dispatchEvent(new Event('scroll')); } await p.frames(20);
    return { last, gap, lastRowIsLog: !!group, shown: !!row.querySelector('[data-activity-id="' + last + '"]') };`);
  expect(reopened).toEqual({ last: "tool:agent-call-30", gap: 0, lastRowIsLog: true, shown: true });
}, 120000);

browserTest("copying across an open work group includes the entries its list hasn't mounted", async () => {
  await open();
  const copied = await evaluate<{ unmounted: number; first: string; last: string; text: string }>(`
    const group = [...document.querySelectorAll('.thread [data-work-group]')].at(-1);
    group.querySelector(':scope > .work-row > .activity-head').click(); await p.frames(20);
    const list = group.querySelector('.work-list');
    const label = () => [...list.querySelectorAll('[data-activity-id] .work-row > .activity-head .text')];
    // The newest entry's row text while mounted, then back to the top, where its part unmounts again.
    list.scrollTop = list.scrollHeight; list.dispatchEvent(new Event('scroll')); await p.frames(20);
    const last = label().at(-1).textContent;
    list.scrollTop = 0; list.dispatchEvent(new Event('scroll')); await p.frames(20);
    const first = label()[0].textContent;
    const unmounted = list.querySelectorAll(':scope > [data-copy-gap]').length;
    const range = document.createRange(); range.selectNodeContents(group);
    const selection = getSelection(); selection.removeAllRanges(); selection.addRange(range); await p.frames(2);
    // A copy event with its own data transfer, as the browser sends the timeline on Cmd+C;
    // unhandled, the browser would copy the selection's rendered text.
    const clipboardData = new DataTransfer();
    const handled = !group.dispatchEvent(new ClipboardEvent('copy', { clipboardData, bubbles: true, cancelable: true }));
    const text = handled ? clipboardData.getData('text/plain') : selection.toString();
    return { unmounted, first, last, text };`);
  expect(copied.unmounted).toBeGreaterThan(0);
  expect(copied.text).toContain(copied.first);
  expect(copied.text).toContain(copied.last);
  expect(copied.text.indexOf(copied.first)).toBeLessThan(copied.text.lastIndexOf(copied.last));
}, 120000);

// The newest open work group of the long log, its list, and a scroll that waits for windowing to settle.
const openLastGroup = `
  const group = [...document.querySelectorAll('.thread [data-work-group]')].at(-1);
  if (!group.querySelector(':scope > .work-row.open')) group.querySelector(':scope > .work-row > .activity-head').click();
  await p.frames(20);
  const list = group.querySelector('.work-list');
  const scrollList = async top => { list.scrollTop = top; list.dispatchEvent(new Event('scroll')); await p.frames(30); };
`;

browserTest("windowing an open list keeps the part holding focus or a selection end mounted", async () => {
  await open();
  const kept = await evaluate<{ focused: boolean; focusConnected: boolean; anchorConnected: boolean; focusEndConnected: boolean; firstMounted: boolean; restored: boolean }>(`${openLastGroup}
    const first = list.querySelector('[data-activity-id] .work-row > button.activity-head');
    first.focus();
    await scrollList(list.scrollHeight);
    const focused = document.activeElement === first, focusConnected = first.isConnected;
    // A selection from the first part into the second, made with both in view, then the list scrolled away from both.
    first.blur();
    const rows = [...list.querySelectorAll('[data-chunk]')];
    await scrollList(rows[0].offsetHeight - list.clientHeight / 2);
    const start = [...rows[0].querySelectorAll('.text')].at(-1), end = rows[1].querySelector('.text');
    const range = document.createRange(); range.setStart(start.firstChild, 0); range.setEnd(end.firstChild, 1);
    const selection = getSelection(); selection.removeAllRanges(); selection.addRange(range);
    await scrollList(list.scrollHeight);
    const anchorConnected = selection.anchorNode?.isConnected ?? false, focusEndConnected = selection.focusNode?.isConnected ?? false;
    const firstMounted = rows[0].childElementCount > 0;
    // Once the selection is gone, the far parts unmount again.
    selection.removeAllRanges(); await p.frames(30); await scrollList(list.scrollHeight - 1); await scrollList(list.scrollHeight);
    return { focused, focusConnected, anchorConnected, focusEndConnected, firstMounted, restored: rows[0].childElementCount === 0 };`);
  expect(kept).toEqual({ focused: true, focusConnected: true, anchorConnected: true, focusEndConnected: true, firstMounted: true, restored: true });
}, 120000);

browserTest("an open list left at its end reopens at its end once its last part is measured", async () => {
  await open();
  const reopened = await evaluate<{ gap: number }>(`${openLastGroup}
    // WebKit has no scroll anchoring; lay the list out as it does.
    document.head.append(Object.assign(document.createElement('style'), { textContent: '.work-list { overflow-anchor: none; }' }));
    await scrollList(list.scrollHeight);
    // The last entry opened, so its part is far taller than an estimate.
    [...list.querySelectorAll('[data-activity-id] .work-row:not(.open) > button.activity-head')].at(-1).click(); await p.frames(20);
    await scrollList(list.scrollHeight);
    // The whole row scrolls out of the window and back: the group mounts again from scratch.
    const scroll = document.querySelector('.thread .scroll'), rowId = group.closest('[data-row-id]').dataset.rowId;
    scroll.scrollTop = 0; scroll.dispatchEvent(new Event('scroll')); await p.frames(30);
    const unmounted = !document.querySelector('.thread [data-row-id="' + rowId + '"]');
    scroll.scrollTop = scroll.scrollHeight; scroll.dispatchEvent(new Event('scroll')); await p.frames(60);
    const again = document.querySelector('.thread [data-row-id="' + rowId + '"] [data-work-group] .work-list');
    if (!unmounted || !again) throw new Error('The work log never remounted');
    return { gap: Math.round(again.scrollHeight - again.scrollTop - again.clientHeight) };`);
  expect(reopened.gap).toBeLessThanOrEqual(4);
}, 120000);

browserTest("find's reveal is one-shot: a group the reader collapses after find stays closed through a remount and new entries", async () => {
  await open();
  const state = await evaluate<{ opened: boolean; shown: boolean; unmounted: boolean; remounted: boolean; afterRemount: boolean; afterAppend: boolean }>(`
    // The newest work log: its row, and its last group.
    await window.__noliPerf.agent.replay(3); await p.ready(); await p.frames(20);
    const rowId = [...document.querySelectorAll('.thread [data-row-id]')].filter(el => el.querySelector('[data-work-group]')).at(-1).dataset.rowId;
    const group = () => [...(document.querySelector('.thread [data-row-id="' + rowId + '"]')?.querySelectorAll('[data-work-group]') ?? [])].at(-1);
    const isOpen = () => !!group()?.querySelector(':scope > .work-row.open');
    const head = () => group().querySelector(':scope > .work-row > .activity-head');
    // The label of its newest call, read from the open group; the group closed again.
    head().click(); await p.frames(20);
    const list = group().querySelector('.work-list'); list.scrollTop = list.scrollHeight; list.dispatchEvent(new Event('scroll')); await p.frames(30);
    const last = window.__noliPerf.agent.stats().lastCall;
    const query = list.querySelector('[data-activity-id="' + last + '"] .work-row > .activity-head .text').textContent;
    head().click(); await p.frames(20);
    // Find it; the label may repeat earlier in the thread, so step back from the first match to the newest.
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', metaKey: true, ctrlKey: true, bubbles: true })); await p.frames(6);
    const input = document.querySelector('.find-bar input'); input.value = query; input.dispatchEvent(new Event('input', { bubbles: true })); await p.frames(20);
    document.querySelector('button[aria-label="Previous match"]').click();
    for (let i = 0; i < 120 && !isOpen(); i++) await p.frames(1);
    await p.frames(20);
    const opened = isOpen(), shown = !!group()?.querySelector('[data-activity-id="' + last + '"]');
    // Find closes and the reader collapses the group.
    document.querySelector('button[aria-label="Close find"]').click(); await p.frames(10);
    head().click(); await p.frames(10);
    // The work log scrolls out of the window and back, then the agent appends entries to it.
    const scroll = document.querySelector('.thread .scroll');
    scroll.dispatchEvent(new WheelEvent('wheel', { deltaY: -scroll.scrollTop, bubbles: true }));
    scroll.scrollTop = 0; scroll.dispatchEvent(new Event('scroll')); await p.frames(30);
    const unmounted = !group();
    document.querySelector('button[aria-label="Scroll to bottom"]')?.click();
    for (let i = 0; i < 120 && !group(); i++) await p.frames(1);
    await p.frames(15);
    const remounted = !!group(), afterRemount = isOpen();
    await window.__noliPerf.agent.replay(3); await p.ready(); await p.frames(30);
    return { opened, shown, unmounted, remounted, afterRemount, afterAppend: isOpen() };`);
  expect(state).toEqual({ opened: true, shown: true, unmounted: true, remounted: true, afterRemount: false, afterAppend: false });
}, 120000);
