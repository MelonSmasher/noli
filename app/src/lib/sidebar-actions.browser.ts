// Real Sidebar + synthetic IPC in Chromium. Archive/delete belong only to the Settled shelf.
import { afterAll, expect, test } from "bun:test";
import { createServer, type ViteDevServer } from "vite";

let view: Bun.WebView | null = null;
let server: ViteDevServer | undefined;
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1000 });
} catch (error) {
  if (process.env.NOLI_BROWSER_TESTS_REQUIRED === "1") throw error;
  console.warn(`Skipping sidebar action browser tests: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server?.close(); });
const evaluate = <T = unknown>(code: string) => view!.evaluate<T>(code);
async function waitFor(condition: string) {
  const deadline = performance.now() + 30_000;
  while (!(await evaluate<boolean>(condition))) {
    if (performance.now() > deadline) throw new Error(`Browser condition timed out: ${condition}`);
    await Bun.sleep(25);
  }
}
const row = (id: string) => `[data-thread-key="local/${id}"]`;
const cleanupButtons = (id: string) => `${row(id)} button[aria-label^="Archive "], ${row(id)} button[aria-label^="Delete "]`;
async function menu(id: string, keyboard = false) {
  await evaluate(`(() => {
    const hit = document.querySelector(${JSON.stringify(row(id) + " .row-hit")});
    hit.focus();
    hit.dispatchEvent(${keyboard ? 'new KeyboardEvent("keydown", { key: "F10", shiftKey: true, bubbles: true })' : 'new MouseEvent("contextmenu", { clientX: 120, clientY: 180, bubbles: true, cancelable: true })'});
  })()`);
  await waitFor(`!!document.querySelector('.thread-menu')`);
  return evaluate<string[]>(`[...document.querySelectorAll('.thread-menu [role="menuitem"]')].map(button => button.textContent.trim()).filter(label => label === 'Archive' || label === 'Delete')`);
}
async function closeMenu() {
  await evaluate(`document.querySelector('.thread-menu').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))`);
  await waitFor(`!document.querySelector('.thread-menu')`);
}

test.skipIf(!view)("only Settled rows offer archive/delete, including context menus and live shelf changes", async () => {
  server = await createServer({ server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
  await server.listen();
  const address = server.httpServer!.address();
  if (!address || typeof address === "string") throw new Error("Missing fixture address");
  const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
  await view!.navigate("about:blank");
  await view!.cdp("Page.addScriptToEvaluateOnNewDocument", { source: fixture + `
    (() => {
      const threads = window.__noliPerf.backend.threads;
      const base = threads[window.__noliPerf.THREAD];
      const settled = { ...base.settlement, settled: true };
      for (const [id, extra] of Object.entries({
        main: {}, working: { activity: 'running' }, waiting: { activity: 'waiting' },
        draft: { state: 'draft' }, settled: { settlement: settled },
        snoozed: { settlement: settled, snoozed_until_ms: Date.now() + 3600000 },
        input: { settlement: settled, activity: 'needs_input' },
      })) threads[id] = { ...base, id, title: id, ...extra };
    })();` });
  await view!.navigate(`http://127.0.0.1:${address.port}/?replies=2&older=0&backgroundThreads=0`);
  await waitFor(`!!document.querySelector(${JSON.stringify(row("main"))})`);
  await evaluate(`[...document.querySelectorAll('.live-shelf button[aria-expanded="false"], .snoozed button[aria-expanded="false"], .settled button[aria-expanded="false"]')].forEach(button => button.click())`);
  for (const id of ["main", "working", "waiting", "draft", "snoozed", "input", "settled"]) {
    await waitFor(`!!document.querySelector(${JSON.stringify(row(id))})`);
    expect(await evaluate<number>(`document.querySelectorAll(${JSON.stringify(cleanupButtons(id))}).length`)).toBe(id === "settled" ? 2 : 0);
    expect(await menu(id, id === "waiting" || id === "settled")).toEqual(id === "settled" ? ["Archive", "Delete"] : []);
    await closeMenu();
  }
  expect(await evaluate<number>(`document.querySelectorAll('.settled-head [aria-label="Archive all settled threads"], .settled-head [aria-label="Delete all settled threads"]').length`)).toBe(2);

  // The open context menu and row actions must follow a thread out of Settled immediately.
  expect(await menu("settled")).toEqual(["Archive", "Delete"]);
  await evaluate(`(async () => { const { store } = await import('/src/lib/store.svelte.ts'); store.servers.local.threads.settled.settlement.settled = false; })()`);
  await waitFor(`document.querySelectorAll(${JSON.stringify(cleanupButtons("settled"))}).length === 0 && ![...document.querySelectorAll('.thread-menu [role="menuitem"]')].some(button => ['Archive', 'Delete'].includes(button.textContent.trim()))`);
  await closeMenu();
  // Dynamic imports run in Chromium's module graph; static Bun imports mutate a different store.
  await evaluate(`(async () => { const { store } = await import('/src/lib/store.svelte.ts'); store.servers.local.threads.settled.settlement.settled = true; })()`);
  await waitFor(`document.querySelectorAll(${JSON.stringify(cleanupButtons("settled"))}).length === 2`);

  // Disabling optional shelves sends Working/Waiting to the main list, not to cleanup eligibility.
  await evaluate(`(async () => { const { sidebarPreferences } = await import('/src/lib/sidebar-preferences.svelte.ts'); sidebarPreferences.setWorking(false); sidebarPreferences.setWaiting(false); })()`);
  await waitFor(`!document.querySelector('.live-shelf')`);
  for (const id of ["working", "waiting"]) {
    expect(await evaluate<number>(`document.querySelectorAll(${JSON.stringify(cleanupButtons(id))}).length`)).toBe(0);
    expect(await menu(id, true)).toEqual([]);
    await closeMenu();
  }

  // A hidden rail retains its presentation, then catches up in the same rows.
  const main = JSON.stringify(row("main"));
  const snoozed = JSON.stringify(row("snoozed"));
  await evaluate(`(() => {
    window.__retainedRows = [document.querySelector(${main}), document.querySelector(${snoozed})];
    document.querySelector('#inbox-sidebar [data-view="settings"]').click();
  })()`);
  await waitFor(`document.querySelector('#inbox-sidebar').hidden`);
  // Import in Chromium to update its running store rather than Bun's module graph.
  await evaluate(`(async () => {
    const { store } = await import('/src/lib/store.svelte.ts');
    store.servers.local.threads.main.title = 'Updated main';
    store.servers.local.threads.snoozed.title = 'Updated snoozed';
  })()`);
  expect(await evaluate<string[]>(`window.__retainedRows.map(row => row.querySelector('.title').textContent.trim())`)).toEqual(["main", "snoozed"]);
  await evaluate(`document.querySelector('.page-header .back-button').click()`);
  await waitFor(`!document.querySelector('#inbox-sidebar').hidden && document.querySelector(${main} + ' .title')?.textContent.trim() === 'Updated main' && document.querySelector(${snoozed} + ' .title')?.textContent.trim() === 'Updated snoozed'`);
  expect(await evaluate<boolean>(`window.__retainedRows.every((row, i) => row === document.querySelector([${main}, ${snoozed}][i]))`)).toBe(true);
}, 120_000);
