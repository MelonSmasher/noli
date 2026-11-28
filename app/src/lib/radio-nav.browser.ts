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
  console.warn(`Skipping radio rail browser tests: ${String(error)}`);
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
async function settle() {
  await evaluate(`(() => { const { promise, resolve } = Promise.withResolvers(); requestAnimationFrame(() => requestAnimationFrame(resolve)); return promise; })()`);
}
async function click(selector: string) {
  await waitFor(`!!document.querySelector(${JSON.stringify(selector)})?.checkVisibility()`);
  await evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
}
/** Escape, Tab, or Ctrl+T (the app treats Ctrl like ⌘; CDP's modifier 2 is Ctrl). */
async function key(key: "Escape" | "Tab" | "Ctrl+T") {
  const event = key === "Ctrl+T" ? { key: "t", code: "KeyT", modifiers: 2, windowsVirtualKeyCode: 84 } : { key, code: key, windowsVirtualKeyCode: key === "Escape" ? 27 : 9 };
  await view!.cdp("Input.dispatchKeyEvent", { type: "keyDown", ...event });
  await view!.cdp("Input.dispatchKeyEvent", { type: "keyUp", ...event });
}
type Box = { left: number; right: number; top: number; bottom: number; width: number; height: number };
const box = (selector: string) => evaluate<Box>(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height }; })()`);
const scheme = async (value: "light" | "dark") => {
  await view!.cdp("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value }] });
  await waitFor(`document.documentElement.style.colorScheme === ${JSON.stringify(value)}`);
  await settle();
};
/** Saves the window and a 2× close-up of the visible rail's footer (with the picker, if open) in both themes. */
async function capture(name: string) {
  const out = process.env.NOLI_BROWSER_SCREENSHOT_DIR;
  if (!out) return;
  for (const value of ["light", "dark"] as const) {
    await scheme(value);
    const full = await view!.cdp("Page.captureScreenshot", { format: "png" }) as { data: string };
    await Bun.write(`${out}/${name}-${value}.png`, Buffer.from(full.data, "base64"));
    const nav = await evaluate<Box>(`(() => { const nav = [...document.querySelectorAll('.app-nav')].find(n => n.checkVisibility()); const picker = document.querySelector('.picker'); const r = nav.getBoundingClientRect(), p = picker?.getBoundingClientRect() ?? r; const top = Math.min(r.top, p.top) - 8, bottom = Math.max(r.bottom, p.bottom) + 8; return { left: 0, right: 0, top, bottom, width: Math.max(r.right, p.right) + 12, height: bottom - top }; })()`);
    const zoom = await view!.cdp("Page.captureScreenshot", { format: "png", clip: { x: 0, y: Math.max(0, nav.top), width: nav.width, height: nav.height, scale: 2 } }) as { data: string };
    await Bun.write(`${out}/${name}-${value}-rail.png`, Buffer.from(zoom.data, "base64"));
  }
  await scheme("light");
}

// Desktop playback and native PCM stand-ins: start/resume report Live, stop reports Paused,
// and each sample read returns 100 ms of a 120 Hz tone until the sampler is stopped.
// Dictation start/stop/cancel are recorded so a test can tell a cancelled recording from a kept one.
const radioShell = `(() => {
  const internals = window.__TAURI_INTERNALS__, base = internals.invoke.bind(internals);
  const fixture = window.__radioFixture = { controls: [], reads: 0, stopped: new Set(), dictation: [] };
  const envelope = (kind, samples) => {
    const buffer = new ArrayBuffer(40 + samples.length * 4), view = new DataView(buffer);
    view.setUint32(0, 0x314c4f4e, true); view.setUint32(4, kind, true);
    view.setUint32(8, samples.length ? 48000 : 0, true); view.setUint32(12, samples.length, true);
    view.setBigUint64(32, BigInt(fixture.reads), true);
    new Float32Array(buffer, 40).set(samples);
    return buffer;
  };
  internals.invoke = async (cmd, args = {}, options) => {
    if (cmd === 'radio_playback_control') {
      fixture.controls.push(args.control.action);
      const status = args.control.action === 'start' || args.control.action === 'resume' ? 'live' : args.control.action === 'stop' ? 'paused' : null;
      if (status) setTimeout(() => base('plugin:event|emit', { event: 'noli://radio-playback', payload: { id: args.id, revision: args.revision, status } }), 30);
      return null;
    }
    if (cmd === 'radio_playback_timeout' || cmd === 'radio_samples_start') return null;
    if (cmd === 'radio_samples_stop') { fixture.stopped.add(args.id); return null; }
    if (cmd === 'dictation_start' || cmd === 'dictation_cancel') { fixture.dictation.push(cmd); return null; }
    if (cmd === 'dictation_stop') { fixture.dictation.push(cmd); return { text: '' }; }
    if (cmd === 'radio_samples_read') {
      const { promise, resolve } = Promise.withResolvers(); setTimeout(resolve, 40); await promise;
      if (fixture.stopped.has(args.id)) return envelope(4, []);
      const gain = .3 + .2 * Math.sin(++fixture.reads / 3);
      return envelope(1, Float32Array.from({ length: 4800 }, (_, i) => gain * Math.sin(2 * Math.PI * 120 * i / 48000)));
    }
    return base(cmd, args, options);
  };
})();`;

const inboxTool = "#inbox-sidebar .app-nav .radio-tool";
const metrics = '#inbox-sidebar .app-nav [data-view="usage"]';
const picker = ".picker";
const tracing = (selector: string) => `[...(document.querySelector(${JSON.stringify(selector)})?.textContent ?? '')].some(cell => cell >= '\u2801' && cell <= '\u28ff')`;

test.skipIf(!view)("the radio sits beside Metrics in the rail, opens its player there and keeps playing while rails hide", async () => {
  server = await createServer({ server: { host: "127.0.0.1", port: 0, strictPort: false }, clearScreen: false });
  await server.listen();
  const address = server.httpServer!.address();
  if (!address || typeof address === "string") throw new Error("Missing fixture server address");
  const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
  await view!.navigate("about:blank");
  await view!.cdp("Page.addScriptToEvaluateOnNewDocument", { source: `${fixture}\n${radioShell}` });
  await view!.cdp("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "light" }] });
  await view!.navigate(`http://127.0.0.1:${address.port}/?replies=2&older=0&backgroundThreads=0`);
  await waitFor(`!!document.querySelector(${JSON.stringify(metrics)})?.checkVisibility()`);

  // Disabled (the default): Settings and Metrics only.
  expect(await evaluate<number>(`document.querySelectorAll('.radio-tool').length`)).toBe(0);
  await capture("01-radio-off");

  // The Settings toggle shows it at once, as the same rail tool, in line after Metrics. Flagging the
  // shell only now keeps startup on the fixture's plain path while the player takes the desktop (stubbed) one.
  await evaluate(`(window.isTauri = true, localStorage.setItem('noli.radio.enabled', 'true'), dispatchEvent(new CustomEvent('noli:radio-enabled', { detail: true })))`);
  await waitFor(`!!document.querySelector(${JSON.stringify(inboxTool)})?.checkVisibility()`);
  const [chart, radio] = [await box(metrics), await box(inboxTool)];
  expect(radio).toMatchObject({ width: chart.width, height: chart.height, top: chart.top });
  expect(radio.left).toBeGreaterThanOrEqual(chart.right);
  expect(await evaluate<string>(`document.querySelector(${JSON.stringify(inboxTool)}).getAttribute('aria-label')`)).toBe("Radio");
  expect(await evaluate<string>(`document.querySelector(${JSON.stringify(inboxTool)}).dataset.tooltip`)).toBe("Radio");
  const glyph = await evaluate<[number, number]>(`[document.querySelector(${JSON.stringify(metrics)} + ' svg'), document.querySelector(${JSON.stringify(inboxTool)} + ' svg')].map(svg => svg.getBoundingClientRect().width)`);
  expect(glyph[1]).toBe(glyph[0]);
  await evaluate(`document.querySelector(${JSON.stringify(metrics)}).focus()`);
  await key("Tab");
  expect(await evaluate<boolean>(`document.activeElement === document.querySelector(${JSON.stringify(inboxTool)})`)).toBe(true);
  await evaluate(`document.activeElement.blur()`);
  await capture("02-radio-on");

  // The player opens from the button, above it and inside the window.
  await click(inboxTool);
  await waitFor(`!!document.querySelector('${picker}')?.checkVisibility()`);
  let panel = await box(picker);
  expect(panel.bottom).toBeLessThanOrEqual(radio.top);
  expect(panel.left).toBe(radio.left);
  expect(panel.top).toBeGreaterThanOrEqual(0);
  expect(await evaluate<string>(`document.querySelector(${JSON.stringify(inboxTool)}).getAttribute('aria-expanded')`)).toBe("true");
  await capture("03-player-stopped");

  await click('.picker button[aria-label="Play radio"]');
  await waitFor(`document.querySelector(${JSON.stringify(inboxTool)})?.getAttribute('aria-label') === 'Radio, playing'`);
  await waitFor(tracing(`${inboxTool} .mini`));
  await waitFor(tracing(".picker .wave"));
  expect(await evaluate<boolean>(`document.querySelector(${JSON.stringify(inboxTool)}).classList.contains('live')`)).toBe(true);
  // Live tint: the button takes the accent colour.
  expect(await evaluate<boolean>(`(() => { const probe = document.createElement('i'); probe.style.color = 'var(--accent)'; document.body.append(probe); const accent = getComputedStyle(probe).color; probe.remove(); return getComputedStyle(document.querySelector(${JSON.stringify(inboxTool)})).color === accent; })()`)).toBe(true);
  await capture("04-player-playing");

  // Escape closes the player and returns focus to its button.
  await key("Escape");
  await waitFor(`!document.querySelector('${picker}')`);
  expect(await evaluate<boolean>(`document.activeElement === document.querySelector(${JSON.stringify(inboxTool)})`)).toBe(true);
  await evaluate(`document.activeElement.blur()`);
  await capture("05-radio-playing");

  // Beside Metrics: Escape closes the player before it would leave the page.
  await click(metrics);
  await waitFor(`document.querySelector(${JSON.stringify(metrics)}).getAttribute('aria-pressed') === 'true'`);
  await click(inboxTool);
  await waitFor(`!!document.querySelector('${picker}')`);
  await key("Escape");
  await waitFor(`!document.querySelector('${picker}')`);
  expect(await evaluate<string>(`document.querySelector(${JSON.stringify(metrics)}).getAttribute('aria-pressed')`)).toBe("true");

  // Narrow Metrics stacks the sidebar on top: the player opens below the button and stays in the window.
  await view!.cdp("Emulation.setDeviceMetricsOverride", { width: 700, height: 800, deviceScaleFactor: 1, mobile: false });
  await settle();
  await click(inboxTool);
  await waitFor(`!!document.querySelector('${picker}')`);
  panel = await box(picker);
  const narrowTool = await box(inboxTool);
  expect(panel.top).toBeGreaterThanOrEqual(narrowTool.bottom);
  expect(panel.bottom).toBeLessThanOrEqual(800);
  expect(panel.right).toBeLessThanOrEqual(700);
  await capture("06-narrow-metrics-player");
  await key("Escape");
  await view!.cdp("Emulation.clearDeviceMetricsOverride");
  await click(metrics);
  await waitFor(`document.querySelector(${JSON.stringify(metrics)}).getAttribute('aria-pressed') === 'false'`);

  // Settings has its own rail; the same player shows there, still live.
  await click('#inbox-sidebar .app-nav [data-view="settings"]');
  await waitFor(`document.querySelector('.settings .radio-tool')?.getAttribute('aria-label') === 'Radio, playing'`);
  await waitFor(tracing(".settings .radio-tool .mini"));
  await capture("07-settings-rail-playing");
  await click('.settings .app-nav [data-view="settings"]');
  await waitFor(`!document.querySelector('#inbox-sidebar').hidden && !document.querySelector('.settings .app-nav')`);

  // Collapsing the sidebar hides the button with Metrics: audio continues, visualization stops.
  const starts = await evaluate<number>(`window.__radioFixture.controls.length`);
  await click('button[aria-label="Collapse sidebar"]');
  await waitFor(`!document.querySelector(${JSON.stringify(inboxTool)}).checkVisibility() && window.__radioFixture.stopped.size > 0`);
  await Bun.sleep(150);
  const reads = await evaluate<number>(`window.__radioFixture.reads`);
  await Bun.sleep(400);
  expect(await evaluate<number>(`window.__radioFixture.reads`)).toBe(reads);
  expect(await evaluate<string[]>(`window.__radioFixture.controls.slice(${starts})`)).not.toContain("stop");
  await click('button[aria-label="Expand sidebar"]');
  await waitFor(tracing(`${inboxTool} .mini`));
  expect(await evaluate<string>(`document.querySelector(${JSON.stringify(inboxTool)}).getAttribute('aria-label')`)).toBe("Radio, playing");

  // Regression (!325 review): with dictation recording, Escape closes only the open player; the next Escape cancels dictation.
  const mic = ".composer .microphone-button";
  await click('[data-thread-key="local/thread-long"] .row-hit');
  // Import in Chromium's module graph: a static Bun import would mutate a different singleton.
  await evaluate(`(async () => { const { dictation } = await import('/src/lib/dictation.svelte.ts'); dictation.supported = true; dictation.status = { enabled: true, selected_model: 'base', active_model: 'base', microphone: null, models: [], download: null, error: null }; })()`);
  await waitFor(`(() => { const button = document.querySelector(${JSON.stringify(mic)}); return !!button?.checkVisibility() && !button.disabled; })()`);
  await click(mic);
  await waitFor(`document.querySelector(${JSON.stringify(mic)}).getAttribute('aria-pressed') === 'true' && window.__radioFixture.dictation.includes('dictation_start')`);
  await click(inboxTool);
  await waitFor(`!!document.querySelector('${picker}')`);
  await key("Escape");
  await waitFor(`!document.querySelector('${picker}')`);
  await settle();
  expect(await evaluate<string>(`document.querySelector(${JSON.stringify(mic)}).getAttribute('aria-pressed')`)).toBe("true");
  expect(await evaluate<string[]>(`window.__radioFixture.dictation`)).toEqual(["dictation_start"]);
  await key("Escape");
  await waitFor(`document.querySelector(${JSON.stringify(mic)}).getAttribute('aria-pressed') === 'false' && window.__radioFixture.dictation.includes('dictation_cancel')`);

  // Regression (!325 review): a modal opened over the open player (⌘/Ctrl+T's palette) gets the first Escape, and the player stays as it was.
  const palette = 'dialog[aria-label="Choose a project"]';
  // Lifecycle controls only: the ducking fade after dictation still sends volume steps.
  const radioState = `JSON.stringify({ label: document.querySelector(${JSON.stringify(inboxTool)}).getAttribute('aria-label'), expanded: document.querySelector(${JSON.stringify(inboxTool)}).getAttribute('aria-expanded'), picker: !!document.querySelector('${picker}'), selected: document.querySelector('.picker .station-name.selected')?.textContent, controls: window.__radioFixture.controls.filter(action => action !== 'volume') })`;
  await click(inboxTool);
  await waitFor(`!!document.querySelector('${picker}')`);
  const before = await evaluate<string>(radioState);
  expect(JSON.parse(before)).toMatchObject({ label: "Radio, playing", expanded: "true", picker: true });
  await key("Ctrl+T");
  await waitFor(`!!document.querySelector('${palette}')?.open && document.activeElement === document.querySelector('[aria-label="Search projects"]')`);
  // Chromium ignores an Escape sent within a few frames of this palette's first showModal() even with the radio
  // closed (observed under CDP, unrelated to this change), so let the dialog settle before the single Escape.
  await Bun.sleep(300);
  await key("Escape");
  await waitFor(`!document.querySelector('${palette}')?.open`);
  await settle();
  expect(await evaluate<string>(radioState)).toBe(before);
  // With the modal gone, Escape belongs to the player again.
  await key("Escape");
  await waitFor(`!document.querySelector('${picker}')`);

  // Turning the radio off removes the button and releases playback.
  await evaluate(`(localStorage.setItem('noli.radio.enabled', 'false'), dispatchEvent(new CustomEvent('noli:radio-enabled', { detail: false })))`);
  await waitFor(`document.querySelectorAll('.radio-tool').length === 0 && window.__radioFixture.controls.at(-1) === 'stop'`);
}, 120_000);
