// Real app + synthetic IPC in Chromium. Included in `bun run test:browser`.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import type { ViteDevServer } from "vite";

let view: Bun.WebView | null = null;
let server: ViteDevServer | undefined;
const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1280, height: 800 });
} catch (error) {
  if (required) throw error;
  console.warn(`Skipping settings browser tests: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server?.close(); });
const evaluate = <T = unknown>(code: string) => view!.evaluate<T>(code);
async function waitFor(condition: string) {
  const deadline = performance.now() + 30_000;
  while (!(await evaluate<boolean>(condition))) {
    if (performance.now() > deadline) {
      const state = await evaluate<string>(`JSON.stringify({ text: document.body.innerText.slice(0, 500), errors: window.__settingsFixtureErrors })`);
      throw new Error(`Browser condition timed out: ${condition}\n${state}`);
    }
    await Bun.sleep(25);
  }
}
const KEYS: Record<string, { key: string; code: string; windowsVirtualKeyCode: number; text?: string }> = {
  "/": { key: "/", code: "Slash", windowsVirtualKeyCode: 191, text: "/" },
  f: { key: "f", code: "KeyF", windowsVirtualKeyCode: 70 },
  Escape: { key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 },
  ArrowDown: { key: "ArrowDown", code: "ArrowDown", windowsVirtualKeyCode: 40 },
  ArrowUp: { key: "ArrowUp", code: "ArrowUp", windowsVirtualKeyCode: 38 },
  ArrowRight: { key: "ArrowRight", code: "ArrowRight", windowsVirtualKeyCode: 39 },
  End: { key: "End", code: "End", windowsVirtualKeyCode: 35 },
  Enter: { key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: "\r" },
};
/** Presses a key through CDP; modifier 2 is Ctrl, which the app treats like ⌘. */
async function press(name: keyof typeof KEYS, modifiers = 0) {
  const { text, ...event } = KEYS[name]!;
  await view!.cdp("Input.dispatchKeyEvent", { type: text && !modifiers ? "keyDown" : "rawKeyDown", ...event, modifiers, ...(text && !modifiers ? { text } : {}) });
  await view!.cdp("Input.dispatchKeyEvent", { type: "keyUp", ...event, modifiers });
}
async function type(text: string) { await view!.cdp("Input.insertText", { text }); }
const focused = () => evaluate<string>(`document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.id ?? ''`);
const results = () => evaluate<string[]>(`[...document.querySelectorAll('#settings-search-results [role="option"] .title')].map(n => n.textContent)`);
const selected = () => evaluate<string>(`document.querySelector('#settings-search-results [aria-selected="true"] .title')?.textContent ?? ''`);
const scopeText = () => evaluate<string | null>(`document.querySelector('main .scope-control')?.textContent?.replace(/\\s+/g, ' ').trim() ?? null`);

test.skipIf(!view)("settings search opens with / and ⌘F, moves with arrows, opens a result and clears with Escape; scope is chosen once per page", async () => {
  server = await createServer({ server: { host: "127.0.0.1", port: 0, strictPort: false }, clearScreen: false });
  await server.listen();
  const address = server.httpServer!.address();
  if (!address || typeof address === "string") throw new Error("Missing fixture server address");
  const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
  await view!.navigate("about:blank");
  await view!.cdp("Page.addScriptToEvaluateOnNewDocument", { source: `${fixture}\nwindow.__settingsFixtureErrors = []; window.addEventListener('error', event => { if (window.__settingsFixtureErrors.length < 8) window.__settingsFixtureErrors.push(event.message || event.target?.src || 'resource error'); }, true);` });
  await view!.navigate(`http://127.0.0.1:${address.port}/?replies=2&older=0&backgroundThreads=0`);
  const settings = '#inbox-sidebar .app-nav [data-view="settings"]';
  await waitFor(`!!document.querySelector(${JSON.stringify(settings)})?.checkVisibility()`);
  await evaluate(`document.querySelector(${JSON.stringify(settings)}).click()`);
  await waitFor(`!!document.querySelector('.settings [data-section="general"]')`);

  // Bulk saves name their destination in the page header; the app titlebar has no picker.
  await waitFor(`!!document.querySelector('main .scope-control')`);
  expect(await scopeText()).toMatch(/^Save to/);
  expect(await evaluate<number>(`document.querySelectorAll('main .scope-control [aria-haspopup="menu"]').length`)).toBe(1);
  expect(await evaluate<number>(`document.querySelectorAll('.workspace-titlebar [aria-haspopup="menu"]').length`)).toBe(0);

  // Inheritance is quiet until an exception is made; explicit default remains available in the disclosure.
  await evaluate(`document.querySelector('.settings [data-section="source_control"]').click()`);
  await waitFor(`!!document.querySelector('#default-workspace select') && !document.querySelector('#default-workspace select').matches(':disabled')`);
  expect(await scopeText()).toMatch(/^Applies to/);
  expect(await evaluate<boolean>(`!!document.querySelector('#default-workspace .preference-scope > span')`)).toBe(false);
  await evaluate(`(() => { const control = document.querySelector('#default-workspace select'); control.value = 'checkout'; control.dispatchEvent(new Event('change', { bubbles: true })); })()`);
  await waitFor(`document.querySelector('#default-workspace .preference-scope > span')?.textContent === 'Changed on this machine'`);
  expect(await evaluate<boolean>(`document.querySelector('#default-workspace button[aria-label="Use default for default workspace"]').checkVisibility()`)).toBe(false);
  await evaluate(`document.querySelector('#default-workspace button[aria-label="Reset default workspace"]').click()`);
  await waitFor(`!document.querySelector('#default-workspace .preference-scope > span')`);
  await evaluate(`document.querySelector('#default-workspace summary').click()`);
  await waitFor(`document.querySelector('#default-workspace details').open`);
  expect(await evaluate<boolean>(`document.querySelector('#default-workspace button[aria-label="Use default for default workspace"]').checkVisibility()`)).toBe(true);
  expect(await evaluate<boolean>(`!!document.querySelector('#default-workspace button[aria-label="Inherit fleet for default workspace"]')`)).toBe(true);
  await evaluate(`document.querySelector('#default-workspace button[aria-label="Use default for default workspace"]').click()`);
  await waitFor(`document.querySelector('#default-workspace .preference-scope > span')?.textContent === 'Default on this machine'`);
  expect(await evaluate<boolean>(`document.querySelector('#default-workspace details').open`)).toBe(false);
  await evaluate(`document.querySelector('#default-workspace button[aria-label="Reset default workspace"]').click()`);
  await waitFor(`!document.querySelector('#default-workspace .preference-scope > span')`);
  await evaluate(`document.querySelector('.settings [data-section="machines"]').click()`);
  await waitFor(`!document.querySelector('main .scope-control')`);
  await evaluate(`document.querySelector('.settings [data-section="archived"]').click()`);
  await waitFor(`!!document.querySelector('main .scope-control')`);
  expect(await scopeText()).toMatch(/^View archived threads for/);

  // `/` focuses search from the page; typing filters, arrows move and wrap.
  await evaluate(`document.activeElement?.blur()`);
  await press("/");
  await waitFor(`document.activeElement?.getAttribute('aria-label') === 'Search settings'`);
  expect(await evaluate<string>(`document.querySelector('input[aria-label="Search settings"]').value`)).toBe("");
  await type("terminal");
  await waitFor(`document.querySelectorAll('#settings-search-results [role="option"]').length > 1`);
  const found = await results();
  expect(found[0]).toBe("Terminal font family");
  expect(await selected()).toBe(found[0]!);
  expect(await evaluate<boolean>(`!document.querySelector('.settings .nav-group')`)).toBe(true);
  await press("ArrowDown");
  expect(await selected()).toBe(found[1]!);
  await press("ArrowUp");
  await press("ArrowUp");
  expect(await selected()).toBe(found.at(-1)!);
  expect(await evaluate<string>(`document.querySelector('input[aria-label="Search settings"]').getAttribute('aria-activedescendant')`)).toBe(`settings-search-result-${found.length - 1}`);

  // Escape clears the query but stays in Settings, and the nav returns.
  await press("Escape");
  await waitFor(`!document.querySelector('#settings-search-results') && !!document.querySelector('.settings .nav-group')`);
  expect(await evaluate<string>(`document.querySelector('input[aria-label="Search settings"]').value`)).toBe("");
  expect(await evaluate<boolean>(`!!document.querySelector('.settings')`)).toBe(true);
  // A second Escape leaves the box; a third leaves Settings as before.
  await press("Escape");
  expect(await focused()).not.toBe("Search settings");
  expect(await evaluate<boolean>(`!!document.querySelector('.settings')`)).toBe(true);

  // ⌘F (Ctrl here) focuses search too; Enter opens the chosen setting on its page.
  await press("f", 2);
  await waitFor(`document.activeElement?.getAttribute('aria-label') === 'Search settings'`);
  await type("predictive echo");
  await waitFor(`document.querySelector('#settings-search-results [aria-selected="true"] .title')?.textContent === 'Predictive echo'`);
  await press("Enter");
  await waitFor(`document.querySelector('.settings [data-section="appearance"]')?.getAttribute('aria-current') === 'page'`);
  await waitFor(`document.activeElement?.id === 'predictive-echo'`);
  // Smooth scrolling brings it into view.
  await waitFor(`(() => { const r = document.getElementById('predictive-echo').getBoundingClientRect(); return r.top >= 0 && r.bottom <= innerHeight; })()`);
  // Appearance also has machine-scoped preferences, distinct from its device theme.
  expect(await scopeText()).toMatch(/^Save to/);

  // Slash in a text field types a slash rather than jumping to search.
  await evaluate(`document.getElementById('terminal-font').focus()`);
  await press("/");
  expect(await focused()).toBe("terminal-font");
  expect(await evaluate<string>(`document.getElementById('terminal-font').value`)).toBe("/");

  // A result on Agent runtime opens its tab; the tab row moves with arrows.
  await press("f", 2);
  await type("plugins");
  await waitFor(`document.querySelector('#settings-search-results [aria-selected="true"] .title')?.textContent === 'Plugins'`);
  await press("Enter");
  await waitFor(`document.getElementById('omp-tab-plugins')?.getAttribute('aria-selected') === 'true'`);
  expect(await evaluate<number>(`document.querySelectorAll('main #agent-runtime-machine').length`)).toBe(1);
  expect(await scopeText()).toBeNull();
  await evaluate(`document.getElementById('omp-tab-plugins').focus()`);
  await press("ArrowRight");
  await waitFor(`document.getElementById('omp-tab-runtime')?.getAttribute('aria-selected') === 'true'`);

  // Diagnostics from this device's client name no machine; the server source does.
  await evaluate(`document.querySelector('.settings [data-section="diagnostics"]').click()`);
  await waitFor(`document.querySelector('main .scope-control')?.textContent.includes('View diagnostics for')`);
  expect(await evaluate<number>(`document.querySelectorAll('main .scope-control [aria-haspopup="menu"]').length`)).toBe(1);
  await evaluate(`(() => { const select = document.getElementById('diagnostics-source-select'); select.value = 'client'; select.dispatchEvent(new Event('change', { bubbles: true })); })()`);
  await waitFor(`document.querySelector('main .scope-control')?.textContent.includes('From this device')`);
  expect(await evaluate<number>(`document.querySelectorAll('main .scope-control [aria-haspopup="menu"]').length`)).toBe(0);
  await evaluate(`(() => { const select = document.getElementById('diagnostics-source-select'); select.value = 'server'; select.dispatchEvent(new Event('change', { bubbles: true })); })()`);
  await waitFor(`document.querySelectorAll('main .scope-control [aria-haspopup="menu"]').length === 1`);

  // In a short, narrow window the search popup stays on screen and its results scroll.
  await view!.cdp("Emulation.setDeviceMetricsOverride", { width: 620, height: 320, deviceScaleFactor: 1, mobile: false });
  await press("f", 2);
  await type("e");
  await waitFor(`document.querySelectorAll('#settings-search-results [role="option"]').length > 8`);
  expect(await evaluate<boolean>(`(() => { const popup = document.querySelector('.settings-search').getBoundingClientRect(); const list = document.getElementById('settings-search-results'); return popup.bottom <= innerHeight && list.scrollHeight > list.clientHeight; })()`)).toBe(true);
  await press("End");
  await waitFor(`(() => { const list = document.getElementById('settings-search-results'), r = list.querySelector('[aria-selected="true"]').getBoundingClientRect(), l = list.getBoundingClientRect(); return r.bottom <= l.bottom + 1 && r.top >= l.top - 1; })()`);
  await press("Escape");
  await view!.cdp("Emulation.clearDeviceMetricsOverride");

  // No results says so.
  await press("f", 2);
  await type("zzzz no setting");
  await waitFor(`document.querySelector('.settings-search [role="status"]')?.textContent === 'No settings found'`);
  await press("Escape");
}, 120_000);
