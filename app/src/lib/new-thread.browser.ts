// Real app + synthetic IPC in Chromium. Included in `bun run test:browser`.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import type { ViteDevServer } from "vite";
import { ICONS } from "@melonsmasher/noli-presentation/brand";
import { mkdtemp, mkdir } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";

let view: Bun.WebView | null = null;
let server: ViteDevServer | undefined;
const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1000 });
} catch (error) {
  if (required) throw error;
  console.warn(`Skipping new-thread browser tests: ${String(error)}`);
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
async function settleFocus() {
  // Modal dismissal and the composer's requested autofocus finish on animation frames.
  await evaluate(`(() => { const { promise, resolve } = Promise.withResolvers(); requestAnimationFrame(() => requestAnimationFrame(resolve)); return promise; })()`);
}
async function click(selector: string) {
  await waitFor(`(() => { const element = document.querySelector(${JSON.stringify(selector)}); return !!element && !element.disabled; })()`);
  await evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
}
async function focus(selector: string) {
  await waitFor(`(() => { const element = document.querySelector(${JSON.stringify(selector)}); return !!element && !element.disabled; })()`);
  await settleFocus();
  await evaluate(`document.querySelector(${JSON.stringify(selector)}).focus()`);
  await waitFor(`document.activeElement === document.querySelector(${JSON.stringify(selector)})`);
}
async function fill(selector: string, text: string) {
  await focus(selector);
  await evaluate(`(() => { const input = document.querySelector(${JSON.stringify(selector)}); input.focus(); if (input.isContentEditable) input.textContent = ${JSON.stringify(text)}; else input.value = ${JSON.stringify(text)}; input.dispatchEvent(new Event('input', { bubbles: true })); })()`);
}
async function key(key: string, code = key, modifiers = 0) {
  const windowsVirtualKeyCode = key === "Enter" ? 13 : key === "Tab" ? 9 : key === "Escape" ? 27 : key === "Backspace" ? 8 : key === "ArrowDown" ? 40 : key === "Home" ? 36 : key.toUpperCase().charCodeAt(0);
  await view!.cdp("Input.dispatchKeyEvent", { type: "keyDown", key, code, modifiers, windowsVirtualKeyCode, ...(key === "Enter" ? { text: "\r" } : {}) });
  await view!.cdp("Input.dispatchKeyEvent", { type: "keyUp", key, code, modifiers, windowsVirtualKeyCode });
}
const palette = 'dialog[aria-label="Choose a project"]';
const search = '[aria-label="Search projects"]';
const branch = 'button[aria-label="Base branch"]';
const workspace = 'button[aria-label="Workspace"]';
const picker = '.draft-project .project-picker';
const closed = `!document.querySelector('${palette}')`;
async function openPalette() {
  await settleFocus();
  await click('button[aria-label="New thread"]');
  await waitFor(`!!document.querySelector('${palette}')?.open && document.activeElement === document.querySelector('${search}')`);
}

test.skipIf(!view)("project-first creation, native keyboard actions, disabled rows, collapsed sidebar and remote branch scope", async () => {
  const out = process.env.NOLI_BROWSER_SCREENSHOT_DIR ?? await mkdtemp(join(tmpdir(), "noli-new-thread-"));
  await mkdir(out, { recursive: true });
  const checks: string[] = [];
  const capture = async (name: string) => {
    const screenshot = await view!.cdp("Page.captureScreenshot", { format: "png" }) as { data: string };
    await Bun.write(join(out, name + ".png"), Buffer.from(screenshot.data, "base64"));
  };
  // Import in Chromium's module graph: a static Bun import would mutate a different store.
  const store = `const { store } = await import('/src/lib/store.svelte.ts');`;
  server = await createServer({ server: { host: "127.0.0.1", port: 0, strictPort: false }, clearScreen: false });
  await server.listen();
  const address = server.httpServer!.address();
  if (!address || typeof address === "string") throw new Error("Missing fixture server address");
  const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
  await view!.navigate("about:blank");
  const fixtureScript = await view!.cdp("Page.addScriptToEvaluateOnNewDocument", { source: fixture }) as { identifier: string };
  await view!.navigate(`http://127.0.0.1:${address.port}/?replies=2&older=0&backgroundThreads=0`);
  await openPalette();
  expect(await evaluate<number>(`document.querySelectorAll('.composer-slot').length`)).toBe(0);
  expect(await evaluate<number>(`document.querySelectorAll('${palette} [role="option"]').length`)).toBe(2);
  expect(await evaluate<boolean>(`[...document.querySelectorAll('${palette} [role="option"]')].some(row => /Local|Remote Linux/.test(row.textContent))`)).toBe(false);
  expect(await evaluate<boolean>(`document.activeElement === document.querySelector('${search}')`)).toBe(true);
  expect(await evaluate<boolean>(`document.querySelector('${palette} [role="option"]')?.textContent.includes('No project')`)).toBe(true);
  expect(await evaluate<string>(`document.querySelector('${search}').getAttribute('aria-activedescendant')`)).toBe("new-thread-project-0");
  await key("Enter");
  await waitFor(closed);
  await waitFor(`document.querySelector('.workspace-label')?.textContent === 'Temporary workspace'`);
  expect(await evaluate<string>(`document.querySelector('.thread-head .device-name')?.textContent`)).toBe("Local");
  expect(await evaluate<number>(`window.__noliPerf.queueProbe.snapshot().calls.filter(call => call.command === 'threads.create').length`)).toBe(0);
  checks.push("No project is first and initially highlighted; Enter opens a local temporary-workspace draft without creating a thread");
  await openPalette();
  await capture("01-project-palette");
  await key("Tab");
  expect(await evaluate<string>(`document.activeElement?.getAttribute('aria-label')`)).toBe("Close project picker");
  await key("Enter");
  await waitFor(closed);
  checks.push("Enter on the close button closes instead of selecting the highlighted project");
  await openPalette();
  await key("Tab"); await key("Tab"); await key("Tab");
  expect(await evaluate<boolean>(`document.activeElement?.textContent.includes('noli')`)).toBe(true);
  await key("Enter");
  await waitFor(closed);
  await waitFor(`document.querySelector('.thread-head .device-name')?.textContent === 'Local'`);
  expect(await evaluate<string>(`document.querySelector('${picker}')?.textContent`)).toBe("noli");
  expect(await evaluate<boolean>(`document.querySelector('.greeting h1')?.textContent.includes('What should we build in')`)).toBe(false);
  checks.push("Enter on a Tab-focused row selects that row, not the search highlight; a project held by this device opens there; Noli greeting stays unchanged");
  await click(picker);
  await fill(search, "noli");
  await waitFor(`document.querySelectorAll('${palette} [role="option"]').length === 1 && document.querySelector('${palette} [role="option"]')?.textContent.includes('fixture/noli')`);
  await key("Home"); await key("Enter");
  await waitFor(closed);
  expect(await evaluate<string>(`document.querySelector('${picker}')?.textContent`)).toBe("noli");
  checks.push("Project search, Home and Enter choose the highlighted project");
  const machinePicker = 'button[aria-label="Machine"]';
  const machineOptions = '[role="listbox"][aria-label="Machines"] [role="option"]';
  await click(machinePicker);
  await waitFor(`[...document.querySelectorAll('${machineOptions}')].map(option => option.textContent).join() === 'Local,Remote Linux'`);
  await click(`${machineOptions}:last-child`);
  await waitFor(`document.querySelector('.thread-head .device-name')?.textContent === 'Remote Linux'`);
  expect(await evaluate<string>(`document.querySelector('${picker}')?.textContent`)).toBe("noli");
  checks.push("The draft's machine picker offers every machine holding the project and switches to that machine's checkout");
  await waitFor(`(async () => { ${store} return store.preferencesCurrent('local'); })()`);
  await evaluate(`(async () => { ${store} const { deviceIcons } = await import('/src/lib/deviceIcons.svelte.ts'); await deviceIcons.set(store.pendingChat.machineId, 'star'); })()`);
  const starPath = ICONS.star[0]!.attrs.d;
  await waitFor(`document.querySelector('${machinePicker} svg path')?.getAttribute('d') === ${JSON.stringify(starPath)}`);
  await click(machinePicker);
  await waitFor(`document.querySelector('${machineOptions}[aria-selected="true"] svg path')?.getAttribute('d') === ${JSON.stringify(starPath)}`);
  expect(await evaluate<boolean>(`[...document.querySelectorAll('${machineOptions}')].every(option => !!option.querySelector('svg'))`)).toBe(true);
  await capture('machine-icons');
  // Keep the menu mounted to verify that its icons react without reopening.
  await evaluate(`(async () => { ${store} const { deviceIcons } = await import('/src/lib/deviceIcons.svelte.ts'); await deviceIcons.set(store.pendingChat.machineId, null); })()`);
  const linuxPath = ICONS.linux[0]!.children![0]!.attrs.d;
  await waitFor(`document.querySelector('${machinePicker} svg path')?.getAttribute('d') === ${JSON.stringify(linuxPath)}`);
  await waitFor(`document.querySelector('${machineOptions}[aria-selected="true"] svg path')?.getAttribute('d') === ${JSON.stringify(linuxPath)}`);
  // A fleet update arrives through the local preferences stream, not this remote machine's client id.
  await evaluate(`(() => { const backend = window.__noliPerf.backend; const snapshot = backend.preferenceSnapshot('local'); const entry = snapshot.entries.find(entry => entry.key.field === 'machine_icon' && entry.key.machine === 'srv-remote'); entry.local = null; entry.fleet = { mode: 'set', value: { field: 'machine_icon', value: 'laptop' } }; entry.effective = entry.fleet.value; entry.source = 'fleet'; snapshot.revision = String(Number(snapshot.revision) + 1); backend.publishPreferences('local'); })()`);
  const laptopPath = ICONS.laptop[1]!.attrs.d;
  await waitFor(`document.querySelector('${machinePicker} svg path')?.getAttribute('d') === ${JSON.stringify(laptopPath)}`);
  await waitFor(`document.querySelector('${machineOptions}[aria-selected="true"] svg path')?.getAttribute('d') === ${JSON.stringify(laptopPath)}`);
  expect(await evaluate<boolean>(`document.querySelector('${machineOptions}[aria-selected="false"] svg path')?.getAttribute('d') !== ${JSON.stringify(laptopPath)}`)).toBe(true);
  await capture('fleet-machine-icons');
  await key('Escape');
  checks.push('Machine picker and options follow live device icon overrides and Automatic restores the OS icon');

  await click('button[aria-label="Collapse sidebar"]');
  await click(picker);
  await waitFor(`!!document.querySelector('${palette}')?.open && !document.querySelector('#inbox-sidebar').hidden`);
  expect(await evaluate<boolean>(`document.querySelector('${palette}').getBoundingClientRect().width > 0`)).toBe(true);
  await capture("06-collapsed-sidebar-project-picker");
  await key("Escape"); await waitFor(closed);
  checks.push("Heading picker reopens the collapsed sidebar and presents a visible modal; Escape keeps the draft");
  await click(picker);
  await waitFor(`!!document.querySelector('${palette}')?.open`);
  await click('button[aria-label="Collapse sidebar"]');
  await waitFor(closed);
  await click('button[aria-label="Expand sidebar"]');
  expect(await evaluate<boolean>(closed)).toBe(true);
  checks.push("Hiding the sidebar dismisses change-project state without resurrecting its modal");

  await focus(workspace); await key("Enter");
  await waitFor(`!!document.querySelector('[role="listbox"][aria-label="Workspace"]')?.contains(document.activeElement)`);
  await key("ArrowDown");
  await waitFor(`document.activeElement === document.querySelector('[role="listbox"][aria-label="Workspace"] [role="option"]:last-child')`);
  await key("Enter");
  await waitFor(`document.querySelector('${workspace}')?.textContent.includes('Current checkout') && !document.querySelector('[role="listbox"][aria-label="Workspace"]')`);
  await focus(workspace); await key("Enter");
  await waitFor(`!!document.querySelector('[role="listbox"][aria-label="Workspace"]')?.contains(document.activeElement)`);
  await key("Home");
  await waitFor(`document.activeElement === document.querySelector('[role="listbox"][aria-label="Workspace"] [role="option"]:first-child')`);
  await key("Enter");
  await waitFor(`document.querySelector('${workspace}')?.textContent.includes('New worktree') && !document.querySelector('[role="listbox"][aria-label="Workspace"]')`);
  const calls = `window.__noliPerf.queueProbe.snapshot().calls.filter(call => call.command !== 'preferences.apply' || call.request.edits.some(edit => edit.key.field === 'remote_branch'))`;
  await waitFor(`(async () => { ${store} return store.preferencesCurrent(window.__noliPerf.backend.REMOTE); })()`);
  await evaluate(`(async () => { ${store} store.preferencesStatus[window.__noliPerf.backend.REMOTE].state = 'loading'; })()`);
  await focus(branch); await key("Enter");
  await waitFor(`document.activeElement === document.querySelector('[aria-label="Search branches"]')`);
  await waitFor(`document.querySelector('.branch-preference [role="status"]')?.textContent.includes('will not be remembered')`);
  expect(await evaluate<boolean>(`document.querySelector('[aria-label="Remember remote branch scope"]').disabled`)).toBe(true);
  await capture("07-branch-preferences-not-ready");
  await fill('[aria-label="Search branches"]', "origin/main"); await key("Enter");
  await waitFor(`document.querySelector('${branch}')?.textContent.includes('origin/main') && !document.querySelector('[aria-label="Search branches"]')`);
  expect(await evaluate<number>(`${calls}.filter(call => call.command === 'preferences.apply').length`)).toBe(0);
  expect(await evaluate<boolean>(`document.body.textContent.includes('Load current preference updates before saving')`)).toBe(false);
  await evaluate(`(async () => { ${store} store.preferencesStatus[window.__noliPerf.backend.REMOTE].state = 'live'; })()`);
  checks.push("A remote branch remains selectable while preferences load, with an inline hint and no remembering request or error toast");
  await focus(branch); await key("Enter");
  await waitFor(`document.activeElement === document.querySelector('[aria-label="Search branches"]')`);
  await fill('[aria-label="Search branches"]', "origin/main"); await key("Enter");
  await waitFor(`document.querySelector('${branch}')?.textContent.includes('origin/main') && !document.querySelector('[aria-label="Search branches"]')`);
  await waitFor(`${calls}.some(call => call.command === 'preferences.apply')`);
  expect(await evaluate<string>(`${calls}.filter(call => call.command === 'preferences.apply').at(-1).request.scope`)).toBe("this_machine");
  await waitFor(`!!document.querySelector('${branch}') && !document.querySelector('${branch}').disabled`);
  await evaluate(`(async () => { ${store} store.preferences[window.__noliPerf.backend.REMOTE].sync.group_id = 'fixture-group'; })()`);
  await click(branch);
  await waitFor(`!!document.querySelector('[aria-label="Remember remote branch scope"]')`);
  await evaluate(`(() => { const select = document.querySelector('[aria-label="Remember remote branch scope"]'); select.value = 'fleet'; select.dispatchEvent(new Event('change', { bubbles: true })); })()`);
  await fill('[aria-label="Search branches"]', "origin/main"); await key("Enter");
  await waitFor(`${calls}.some(call => call.command === 'preferences.apply' && call.request.scope === 'fleet')`);
  expect(await evaluate<string>(`${calls}.filter(call => call.command === 'preferences.apply').at(-1).request.edits[0].key.field`)).toBe("remote_branch");
  checks.push("Keyboard operates both sub-bar pickers; remote branch remembering supports this-machine and fleet scopes");
  const edges = await evaluate<[number, number, number, number]>(`(() => { const strip = document.querySelector('.workspace-subbar'), box = document.querySelector('.composer .box').getBoundingClientRect(), rect = strip.getBoundingClientRect(), css = getComputedStyle(strip); return [rect.left + parseFloat(css.paddingLeft), rect.right - parseFloat(css.paddingRight), box.left, box.right]; })()`);
  expect(Math.abs(edges[0] - edges[2])).toBeLessThan(2);
  expect(Math.abs(edges[1] - edges[3])).toBeLessThan(2);
  await capture("02-chosen-project-composer");
  checks.push("The workspace sub-bar shares the merged conversation-column composer edges");

  await fill('[role="textbox"][aria-label="Message"]', "Build the project optimistically");
  await evaluate(`window.__noliPerf.queueProbe.hold('threads.create')`);
  await click('button[aria-label="Send message"]');
  await waitFor(`document.querySelector('.thread .row.user')?.textContent.includes('Build the project optimistically')`);
  expect(await evaluate<boolean>(`!!document.querySelector('.workspace-subbar')`)).toBe(false);
  expect(await evaluate<boolean>(`document.querySelector('.thread-head [aria-current="page"]')?.textContent === 'Build the project optimistically'`)).toBe(true);
  expect(await evaluate<number>(`document.querySelectorAll('[aria-label="New thread setup"] .row').length`)).toBe(1);
  expect(await evaluate<boolean>(`!!document.querySelector('.setup-steps[aria-busy="true"] .live')`)).toBe(true);
  expect(await evaluate<boolean>(`[...document.querySelectorAll('.setup-strip button')].some(button => button.textContent === 'Cancel setup')`)).toBe(true);
  expect(await evaluate<boolean>(`!!document.querySelector('[aria-label="Cancel pending message"]')`)).toBe(false);
  const create = await evaluate<Record<string, unknown>>(`${calls}.find(call => call.command === 'threads.create')`);
  expect(create.base).toBe("refs/remotes/origin/main");
  expect(await evaluate<number>(`${calls}.filter(call => call.command === 'threads.create').length`)).toBe(1);
  await capture("03-optimistic-first-send");
  await evaluate(`window.__noliPerf.queueProbe.hold('turns.send')`);
  await evaluate(`window.__noliPerf.queueProbe.release('threads.create')`);
  await waitFor(`(async () => { ${store} return store.pendingChat?.setup?.phase === 'sending'; })()`);
  expect(await evaluate<boolean>(`(async () => { ${store} const setup = store.pendingChat.setup; return setup.steps.slice(0, 2).every(step => step.startedMs !== null && step.endedMs >= step.startedMs); })()`)).toBe(true);
  expect(await evaluate<boolean>(`!!document.querySelector('.setup-strip') && !document.querySelector('[aria-label="New thread setup"] .row')`)).toBe(true);
  await evaluate(`window.__noliPerf.queueProbe.release('turns.send')`);
  await waitFor(`!document.querySelector('.setup-strip')`);
  expect(await evaluate<number>(`document.querySelectorAll('[aria-label="New thread setup"] .row').length`)).toBe(0);
  checks.push("First send renders before creation resolves, creates once with the full ref, and locks machine/workspace");

  // The previous draft ran on Remote Linux; a new No project draft still starts on this device.
  await openPalette();
  await fill(search, "not a matching project");
  await key("n", "KeyN", 3);
  await waitFor(closed);
  await waitFor(`document.querySelector('.workspace-label')?.textContent === 'Temporary workspace'`);
  expect(await evaluate<string>(`document.querySelector('.thread-head .device-name')?.textContent`)).toBe("Local");
  await click('button[aria-label="Machine"]');
  expect(await evaluate<string[]>(`[...document.querySelectorAll('[aria-label="Machines"] [role="option"]')].map(option => option.textContent.trim())`)).toEqual(["Local", "Remote Linux"]);
  await click('[aria-label="Machines"] [role="option"]:last-child');
  await waitFor(`document.querySelector('.thread-head .device-name')?.textContent === 'Remote Linux'`);
  // Re-choosing No project in this draft keeps the explicit machine.
  await click(picker);
  await waitFor(`!!document.querySelector('${palette}')?.open`);
  await key("n", "KeyN", 3);
  await waitFor(closed);
  expect(await evaluate<string>(`document.querySelector('.thread-head .device-name')?.textContent`)).toBe("Remote Linux");
  await capture("04-no-project-composer");
  checks.push("No project defaults to this device after a remote draft, lists this device first, and keeps an explicit machine when re-chosen");
  await openPalette(); await key("1", "Digit1", 2); await waitFor(closed);
  await waitFor(`document.querySelector('${picker}')?.textContent === 'noli'`);
  checks.push("Numbered project shortcut chooses a project without a create/title step");

  await evaluate(`(async () => { ${store} store.machine(window.__noliPerf.backend.REMOTE).state = { state: 'disconnected' }; })()`);
  await openPalette(); await key("1", "Digit1", 2); await waitFor(closed);
  await waitFor(`document.querySelector('${picker}')?.textContent === 'noli' && document.querySelector('.thread-head .device-name')?.textContent === 'Local'`);
  checks.push("A project stays selectable on this device while another machine holding it is offline");
  await evaluate(`(async () => { ${store} store.servers.local.projects[Object.keys(store.servers.local.projects)[0]].clone = { state: 'cloning' }; })()`);
  await openPalette(); await key("1", "Digit1", 2);
  await waitFor(`document.querySelector('${palette} [role="status"]')?.textContent.includes('still cloning')`);
  await key("Escape"); await waitFor(closed);
  checks.push("Keyboard selection of a project with no usable checkout explains why it cannot be chosen");

  await view!.cdp("Page.removeScriptToEvaluateOnNewDocument", { identifier: fixtureScript.identifier });
  const emptyScript = await view!.cdp("Page.addScriptToEvaluateOnNewDocument", { source: "window.__NOLI_FIXTURE__ = { projects: [], empty: true };\n" + fixture }) as { identifier: string };
  await view!.navigate(`http://127.0.0.1:${address.port}/?replies=0&older=0&backgroundThreads=0`);
  await waitFor(`!!document.querySelector('${palette}')?.open`);
  await waitFor(`document.activeElement === document.querySelector('${search}')`);
  expect(await evaluate<number>(`document.querySelectorAll('.composer-slot').length`)).toBe(0);
  expect(await evaluate<number>(`document.querySelectorAll('${palette} [role="option"]').length`)).toBe(1);
  await capture("05-empty-startup-palette");
  await key("Enter"); await waitFor(closed);
  await waitFor(`document.querySelector('.workspace-label')?.textContent === 'Temporary workspace'`);
  expect(await evaluate<number>(`${calls}.filter(call => call.command === 'threads.create').length`)).toBe(0);
  checks.push("Empty startup shows the project palette first; choosing No project creates no thread");

  // Same remote on two machines, a remote-only project, same names with different remotes, and no-remote folders.
  const checkout = (id: string, name: string, path: string, key?: string) => ({ id, name, path, is_git: !!key, default_branch: "main", ...(key ? { repository: { key } } : {}), revision: 1 });
  const hosts = {
    projects: [checkout("local-noli", "noli", "/Users/perf/src/noli", "fixture/noli"), checkout("local-tools", "tools", "/Users/perf/src/tools", "github.com/alpha/tools"), checkout("local-scratch", "scratch", "/Users/perf/scratch")],
    remoteProjects: [checkout("remote-noli", "noli", "/home/perf/noli", "fixture/noli"), checkout("remote-tools", "tools", "/home/perf/tools", "github.com/beta/tools"), checkout("remote-api", "api", "/home/perf/api", "github.com/team/api"), checkout("remote-scratch", "scratch", "/home/perf/scratch")],
    empty: true,
  };
  await view!.cdp("Page.removeScriptToEvaluateOnNewDocument", { identifier: emptyScript.identifier });
  await view!.cdp("Page.addScriptToEvaluateOnNewDocument", { source: `window.__NOLI_FIXTURE__ = ${JSON.stringify(hosts)};\n` + fixture });
  await view!.navigate(`http://127.0.0.1:${address.port}/?replies=0&older=0&backgroundThreads=0`);
  await waitFor(`!!document.querySelector('${palette}')?.open && document.querySelectorAll('${palette} [role="option"]').length === 7`);
  const rowNames = `[...document.querySelectorAll('${palette} [role="option"] .identity > span')].map(name => name.textContent)`;
  expect(await evaluate<string[]>(rowNames)).toEqual(["No project", "noli", "tools", "scratch", "tools", "api", "scratch"]);
  expect(await evaluate<string[]>(`[...document.querySelectorAll('${palette} [role="option"] small')].map(detail => detail.textContent)`))
    .toEqual(["Temporary workspace", "fixture/noli", "github.com/alpha/tools", "/Users/perf/scratch", "github.com/beta/tools", "github.com/team/api", "/home/perf/scratch"]);
  await capture("08-grouped-project-palette");
  checks.push("One row per shared remote; same names with different remotes and no-remote folders stay separate; no machine labels");

  const mouse = async (type: string, x: number, y: number) => { await view!.cdp("Input.dispatchMouseEvent", { type, x, y, button: "left", buttons: type === "mouseReleased" ? 0 : 1, clickCount: 1 }); };
  const box = () => evaluate<{ left: number; top: number; right: number; bottom: number }>(`(() => { const { left, top, right, bottom } = document.querySelector('${palette}').getBoundingClientRect(); return { left, top, right, bottom }; })()`);
  const inputBox = await evaluate<{ x: number; y: number }>(`(() => { const rect = document.querySelector('${search}').getBoundingClientRect(); return { x: rect.left + 10, y: rect.top + rect.height / 2 }; })()`);
  let rect = await box();
  expect(rect.left).toBeGreaterThan(40);
  await mouse("mousePressed", inputBox.x, inputBox.y); await mouse("mouseMoved", rect.left - 30, rect.top + 20); await mouse("mouseReleased", rect.left - 30, rect.top + 20);
  await mouse("mousePressed", rect.left + 4, rect.bottom - 4); await mouse("mouseReleased", rect.left + 4, rect.bottom - 4);
  await settleFocus();
  expect(await evaluate<boolean>(`!!document.querySelector('${palette}')?.open`)).toBe(true);
  checks.push("Dragging from inside to the backdrop, or clicking inside the modal, keeps it open");
  await mouse("mousePressed", rect.left - 30, rect.top + 20); await mouse("mouseReleased", rect.left - 30, rect.top + 20);
  await waitFor(closed);
  checks.push("Clicking the backdrop dismisses the project picker");

  const draft = `(async () => { ${store} return store.pendingChat && [store.pendingChat.machineId, store.pendingChat.projectId].join(); })()`;
  await openPalette();
  await click(`${palette} [role="option"]:nth-child(2)`);
  await waitFor(closed);
  await waitFor(`${draft}.then(value => value === 'local,local-noli')`);
  await click(machinePicker);
  await waitFor(`[...document.querySelectorAll('${machineOptions}')].map(option => option.textContent).join() === 'Local,Remote Linux'`);
  await click(`${machineOptions}:last-child`);
  await waitFor(`${draft}.then(value => value === 'remote-perf,remote-noli')`);
  await capture("09-grouped-project-machine-picker");
  checks.push("A shared project opens on this device; the machine picker lists only machines holding it and switches to that machine's checkout");

  await fill('[role="textbox"][aria-label="Message"]', "Keep this draft");
  await click(picker);
  await waitFor(`!!document.querySelector('${palette}')?.open`);
  rect = await box();
  await mouse("mousePressed", rect.left - 30, rect.top + 20); await mouse("mouseReleased", rect.left - 30, rect.top + 20);
  await waitFor(closed);
  await settleFocus();
  expect(await evaluate<string>(`(async () => { ${store} return store.composerDraft(store.composerKey).text; })()`)).toBe("Keep this draft");
  expect(await evaluate<string | null>(draft)).toBe("remote-perf,remote-noli");
  checks.push("Backdrop dismissal while changing a project keeps the draft, its machine and its project");

  const pick = async (text: string, expected: string) => {
    await click(picker);
    await fill(search, text);
    await waitFor(`document.querySelectorAll('${palette} [role="option"]').length >= 1`);
    await key("Enter");
    await waitFor(closed);
    await waitFor(`${draft}.then(value => value === ${JSON.stringify(expected)})`);
  };
  await pick("fixture/noli", "remote-perf,remote-noli");
  checks.push("Re-choosing the draft's current project keeps its explicitly chosen machine");
  await pick("team/api", "remote-perf,remote-api");
  expect(await evaluate<boolean>(`!document.querySelector('${machinePicker}')`)).toBe(true);
  await pick("alpha/tools", "local,local-tools");
  expect(await evaluate<boolean>(`!document.querySelector('${machinePicker}')`)).toBe(true);
  await pick("beta/tools", "remote-perf,remote-tools");
  await pick("/home/perf/scratch", "remote-perf,remote-scratch");
  expect(await evaluate<boolean>(`!document.querySelector('${machinePicker}')`)).toBe(true);
  checks.push("Remote-only and single-machine projects open on the machine that holds them and offer no other machine");
  await pick("fixture/noli", "local,local-noli");
  checks.push("Choosing a different shared project from a remote draft starts on this device's checkout");

  await evaluate(`(async () => { ${store} store.machine(window.__noliPerf.backend.REMOTE).state = { state: 'disconnected' }; })()`);
  await openPalette();
  await waitFor(`[...document.querySelectorAll('${palette} [role="option"]')].find(row => row.textContent.includes('team/api'))?.disabled === true`);
  expect(await evaluate<boolean>(`[...document.querySelectorAll('${palette} [role="option"]')].find(row => row.textContent.includes('fixture/noli'))?.disabled`)).toBe(false);
  await fill(search, "team/api"); await key("Enter");
  await waitFor(`document.querySelector('${palette} [role="status"]')?.textContent.includes('only on offline machines')`);
  await key("Escape"); await waitFor(closed);
  checks.push("A project held only by offline machines is disabled and explains why; a shared one stays available");
  await Bun.write(join(out, "browser-results.json"), JSON.stringify({ checks }, null, 2));
}, 120_000);
