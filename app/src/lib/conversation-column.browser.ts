// Real app + synthetic IPC in Chromium. Run by `bun run test:browser`, not plain `bun test`.
import { afterAll, expect, test } from "bun:test";
import { createServer, type ViteDevServer } from "vite";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
let view: Bun.WebView | null = null;
let server: ViteDevServer | undefined;
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1000 });
} catch (error) {
  if (required) throw error;
  console.warn(`Skipping conversation column browser tests: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server?.close(); });

const evaluate = <T>(code: string) => view!.evaluate<T>(code);
async function waitFor(condition: string) {
  const deadline = performance.now() + 30_000;
  while (!(await evaluate<boolean>(condition))) {
    if (performance.now() > deadline) throw new Error(`Browser condition timed out: ${condition}`);
    await Bun.sleep(50);
  }
}
async function settle() {
  await evaluate(`(() => { const { promise, resolve } = Promise.withResolvers(); requestAnimationFrame(() => requestAnimationFrame(resolve)); return promise; })()`);
}
async function capture(name: string) {
  const out = process.env.NOLI_BROWSER_SCREENSHOT_DIR;
  if (!out) return;
  const screenshot = await view!.cdp("Page.captureScreenshot", { format: "png" }) as { data: string };
  await Bun.write(`${out}/${name}.png`, Buffer.from(screenshot.data, "base64"));
}
async function archive(archived: boolean) {
  // Import inside Chromium's module graph; a top-level Bun import would load a different store.
  await evaluate(`(async () => { const { store } = await import('/src/lib/store.svelte.ts'); const perf = window.__noliPerf, thread = perf.backend.threads[perf.THREAD]; thread.state = ${JSON.stringify(archived ? "archived" : "active")}; thread.revision++; store.closeThread(); await store.openThread(perf.MACHINE, perf.THREAD, null, thread); })()`);
  await waitFor(`!!document.querySelector(${JSON.stringify(archived ? ".readonly-dock .session-dock" : ".composer .session-dock")}) && !!document.querySelector('.thread .row.assistant')`);
}

type Measurement = { width: number; sidebar: boolean; terminal: boolean; mode: string; pane: number[]; timeline: number[]; composer: number[]; dock: number[]; scrollable: boolean; terminalVisible: boolean; scrollbar: number };

test.skipIf(!view)("composer card shares both timeline content edges across pane sizes and dock states", async () => {
  server = await createServer({ server: { host: "127.0.0.1", port: 0, strictPort: false }, clearScreen: false });
  await server.listen();
  const address = server.httpServer!.address();
  if (!address || typeof address === "string") throw new Error("Missing fixture server address");
  const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
  await view!.navigate("about:blank");
  const agents = [{ id: "fixture-child", agent: "Layout reviewer", kind: "sub", state: "completed", status: "completed", parent_id: null, task: "Review the conversation column", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: Date.UTC(2026, 8, 1) }];
  await view!.cdp("Page.addScriptToEvaluateOnNewDocument", { source: `window.__NOLI_FIXTURE__ = ${JSON.stringify({ agents, threads: { "thread-empty": { title: "Empty conversation", items: [] } } })};\n${fixture}` });
  await view!.navigate(`http://127.0.0.1:${address.port}/?replies=8&older=0&seed=7`);
  await waitFor(`!!document.querySelector('[data-thread-key="local/thread-long"] .row-hit')`);
  await evaluate(`document.querySelector('[data-thread-key="local/thread-long"] .row-hit').click()`);
  await waitFor(`!!document.querySelector('.thread .row.assistant') && !!document.querySelector('.thread .composer .box') && !!document.querySelector('.thread .session-dock')`);
  await waitFor(`!!document.querySelector('.session-dock [aria-label="Show agent lineage"]')`);
  // Retain native scrollbar space on platforms with non-overlay scrollbars.
  await evaluate(`document.querySelector('.thread .scroll').style.scrollbarGutter = 'stable'`);
  const measurements: Measurement[] = [];
  for (const width of [390, 768, 1024, 1440, 1920]) {
    await view!.cdp("Emulation.setDeviceMetricsOverride", { width, height: 1000, deviceScaleFactor: 1, mobile: false });
    for (const sidebar of [false, true]) {
      await evaluate(`(() => { const toggle = document.querySelector('.sidebar-toggle'); if ((toggle.getAttribute('aria-expanded') === 'true') !== ${sidebar}) toggle.click(); })()`);
      for (const terminal of [false, true]) {
        await evaluate(`(() => { const toggle = document.querySelector('.session-dock button[aria-controls="workspace-terminal"]'); if ((toggle.getAttribute('aria-pressed') === 'true') !== ${terminal}) toggle.click(); })()`);
        await waitFor(`(document.querySelector('#workspace-terminal')?.checkVisibility() ?? false) === ${terminal}`);
        for (const mode of ["comfortable", "wide", "full"]) {
          // Exercise the presentation classes used by the persisted Chat width preference.
          await evaluate(`(() => { const thread = document.querySelector('.thread'); thread.classList.toggle('wide', ${mode === "wide"}); thread.classList.toggle('full', ${mode === "full"}); })()`);
          await settle();
          const geometry = await evaluate<Omit<Measurement, "width" | "sidebar" | "terminal" | "mode">>(`(() => {
            const edges = selector => { const r = document.querySelector(selector).getBoundingClientRect(); return [r.left, r.right]; };
            const scroll = document.querySelector('.thread .scroll');
            return { pane: edges('.thread'), timeline: edges('.thread .row.assistant'), composer: edges('.thread .composer .box'), dock: edges('.thread .session-dock'), scrollable: scroll.scrollHeight > scroll.clientHeight,
              terminalVisible: document.querySelector('#workspace-terminal')?.checkVisibility() ?? false, scrollbar: scroll.offsetWidth - scroll.clientWidth };
          })()`);
          measurements.push({ width, sidebar, terminal, mode, ...geometry });
          if (mode === "comfortable") await capture(`${width}-sidebar-${sidebar}-terminal-${terminal}`);
        }
      }
    }
  }
  // Exercise the actual background-work dock, not an independently sized test
  // element, beside a real neighbouring notification in the same stack (#308).
  await evaluate(`(() => {
    const perf = window.__noliPerf, thread = perf.backend.threads[perf.THREAD], now = Date.now();
    perf.live({ event: 'notice', level: 'info', message: 'Layout fixture notice beside the waiting card.', source: 'layout-308' });
    perf.live({ event: 'work', work: { settled: false, streaming: false, admitted_submission: false,
      queued: 0, hidden_queued: 0, pending_async_work: true, jobs: [{ id: 'layout-ci', kind: 'bash',
        label: 'glab ci status --live', started_ms: now - 60000, agent_id: null }, { id: 'layout-review', kind: 'bash',
        label: 'bun run check', started_ms: now - 30000, agent_id: null }], undelivered_results: 0 },
      progress_ms: now, progress_observed_ms: now });
    thread.activity = 'waiting'; thread.revision++;
    perf.emitThread([{ type: 'summary', thread }]);
    const terminal = document.querySelector('.session-dock button[aria-controls="workspace-terminal"]');
    if (terminal.getAttribute('aria-pressed') === 'true') terminal.click();
  })()`);
  await waitFor(`!!document.querySelector('.thread .settling') && !!document.querySelector('.thread .notice-dock')`);
  // It appears collapsed: title and one-line preview, the list one click away.
  expect(await evaluate<{ open: boolean; body: boolean; preview: string }>(`(() => { const card = document.querySelector('.thread .settling');
    return { open: card.open, body: card.querySelector('.body').checkVisibility(), preview: card.querySelector('summary .preview').textContent }; })()`))
    .toEqual({ open: false, body: false, preview: "glab ci status --live, bun run check" });
  const waitingEdges: { width: number; sidebar: boolean; mode: string; banner: number[]; notice: number[]; composer: number[] }[] = [];
  for (const width of [390, 768, 1024, 1440, 1920]) {
    await view!.cdp("Emulation.setDeviceMetricsOverride", { width, height: 1000, deviceScaleFactor: 1, mobile: false });
    for (const sidebar of [false, true]) {
      await evaluate(`(() => { const toggle = document.querySelector('.sidebar-toggle'); if ((toggle.getAttribute('aria-expanded') === 'true') !== ${sidebar}) toggle.click(); })()`);
      for (const mode of ["comfortable", "wide", "full"]) {
        await evaluate(`(() => { const thread = document.querySelector('.thread'); thread.classList.toggle('wide', ${mode === "wide"}); thread.classList.toggle('full', ${mode === "full"}); })()`);
        await settle();
        const edges = await evaluate<{ banner: number[]; notice: number[]; composer: number[] }>(`(() => {
          const edges = selector => { const rect = document.querySelector(selector).getBoundingClientRect(); return [rect.left, rect.right]; };
          return { banner: edges('.thread .settling'), notice: edges('.thread .notice-dock'), composer: edges('.thread .composer .box') };
        })()`);
        waitingEdges.push({ width, sidebar, mode, ...edges });
        const label = JSON.stringify({ width, sidebar, mode, ...edges });
        for (const edge of [0, 1]) expect(Math.abs(edges.banner[edge]! - edges.notice[edge]!), label).toBeLessThanOrEqual(1);
        // The stack grows out of the composer, inset from its edges.
        expect(edges.banner[0], label).toBeGreaterThan(edges.composer[0]!);
        expect(edges.banner[1], label).toBeLessThan(edges.composer[1]!);
        if (mode === "comfortable") await capture(`waiting-${width}-sidebar-${sidebar}`);
      }
    }
  }
  if (process.env.NOLI_BROWSER_SCREENSHOT_DIR) await Bun.write(`${process.env.NOLI_BROWSER_SCREENSHOT_DIR}/waiting-edges.json`, JSON.stringify(waitingEdges, null, 2));
  // Each conversation starts collapsed, including a new binding on the same
  // thread while the card stays shown throughout.
  await evaluate(`document.querySelector('.thread .settling summary').click()`);
  await waitFor(`document.querySelector('.thread .settling').open === true`);
  await evaluate(`(async () => {
    // Import inside Chromium's module graph; a top-level Bun import would load a different store.
    const { store } = await import('/src/lib/store.svelte.ts');
    window.__card308 = document.querySelector('.thread .settling');
    window.__view308 = store.viewKey;
    const snapshot = JSON.parse(JSON.stringify(store.open.snapshot));
    snapshot.thread = { ...snapshot.thread, binding_id: 'binding-308-next', revision: snapshot.thread.revision + 1 };
    window.__noliPerf.emitThread([{ type: 'snapshot', reason: 'replaced', snapshot: { ...snapshot, position: 5000 } }]);
  })()`);
  await waitFor(`(async () => (await import('/src/lib/store.svelte.ts')).store.viewKey !== window.__view308)()`);
  await settle();
  expect(await evaluate<{ same: boolean; open: boolean }>(`(() => { const card = document.querySelector('.thread .settling'); return { same: card === window.__card308, open: card.open }; })()`))
    .toEqual({ same: true, open: false });
  await evaluate(`(() => { const perf = window.__noliPerf, thread = perf.backend.threads[perf.THREAD];
    perf.live({ event: 'notice', level: 'info', message: '', source: 'layout-308' });
    perf.live({ event: 'work', work: null }); thread.activity = 'idle'; thread.revision++;
    perf.emitThread([{ type: 'summary', thread }]); })()`);
  await waitFor(`!document.querySelector('.thread .settling') && !document.querySelector('.thread .notice-dock')`);
  if (process.env.NOLI_BROWSER_SCREENSHOT_DIR) await Bun.write(`${process.env.NOLI_BROWSER_SCREENSHOT_DIR}/edges.json`, JSON.stringify(measurements, null, 2));
  const states: { width: number; sidebar: boolean; mode: string; kind: string; content: number[]; dock: number[]; previousDock?: number[]; reference: number[] }[] = [];
  for (const kind of ["archived", "welcome"]) {
    if (kind === "welcome") {
      await evaluate(`document.querySelector('[data-thread-key="local/thread-empty"] .row-hit').click()`);
      await waitFor(`!!document.querySelector('.composer-slot.welcoming .greeting')`);
    }
    for (const width of [390, 768, 1024, 1440, 1920]) {
      await view!.cdp("Emulation.setDeviceMetricsOverride", { width, height: 1000, deviceScaleFactor: 1, mobile: false });
      for (const sidebar of [false, true]) {
        await evaluate(`(() => { const toggle = document.querySelector('.sidebar-toggle'); if ((toggle.getAttribute('aria-expanded') === 'true') !== ${sidebar}) toggle.click(); })()`);
        for (const mode of ["comfortable", "wide", "full"]) {
          await evaluate(`(() => { const thread = document.querySelector('.thread'); thread.classList.toggle('wide', ${mode === "wide"}); thread.classList.toggle('full', ${mode === "full"}); })()`);
          let previousDock: number[] | undefined;
          if (kind === "archived") {
            // Reopen the same fixture as an archived snapshot, as the archive page does.
            await evaluate(`(() => { const toggle = document.querySelector('.session-dock button[aria-controls="workspace-terminal"]'); if (toggle.getAttribute('aria-pressed') === 'true') toggle.click(); })()`);
            await settle();
            previousDock = await evaluate<number[]>(`(() => { const r = document.querySelector('.thread .session-dock').getBoundingClientRect(); return [r.left, r.right]; })()`);
            await archive(true);
          }
          await settle();
          const geometry = await evaluate<{ content: number[]; dock: number[]; reference: number[] }>(`(() => {
            const edges = selector => { const r = document.querySelector(selector).getBoundingClientRect(); return [r.left, r.right]; };
            const dock = document.querySelector('.readonly-dock');
            const box = dock?.getBoundingClientRect(), style = dock && getComputedStyle(dock);
            return { content: dock ? [box.left + parseFloat(style.paddingLeft), box.right - parseFloat(style.paddingRight)] : edges('.composer .box'),
              dock: edges('.thread .session-dock'), reference: edges(${JSON.stringify(kind === "archived" ? ".thread .row.assistant" : ".greeting")}) };
          })()`);
          states.push({ width, sidebar, mode, kind, previousDock, ...geometry });
          if (mode === "comfortable") await capture(`${kind}-${width}-sidebar-${sidebar}`);
          if (kind === "archived") await archive(false);
        }
      }
    }
  }
  if (process.env.NOLI_BROWSER_SCREENSHOT_DIR) await Bun.write(`${process.env.NOLI_BROWSER_SCREENSHOT_DIR}/state-edges.json`, JSON.stringify(states, null, 2));
  for (const state of states) {
    const label = JSON.stringify(state);
    if (state.kind === "welcome") {
      expect(Math.abs((state.content[0]! + state.content[1]!) / 2 - (state.reference[0]! + state.reference[1]!) / 2), label).toBeLessThanOrEqual(1);
    } else {
      for (const edge of [0, 1]) {
        expect(Math.abs(state.content[edge]! - state.reference[edge]!), label).toBeLessThanOrEqual(1);
        expect(Math.abs(state.dock[edge]! - state.previousDock![edge]!), label).toBeLessThanOrEqual(1);
      }
    }
  }
  for (const sample of measurements) {
    const label = JSON.stringify(sample);
    expect(Math.abs(sample.timeline[0]! - sample.composer[0]!), label).toBeLessThanOrEqual(1);
    expect(Math.abs(sample.timeline[1]! - sample.composer[1]!), label).toBeLessThanOrEqual(1);
    expect(sample.dock[0], label).toBeGreaterThanOrEqual(sample.composer[0]!);
    expect(sample.dock[1], label).toBeLessThanOrEqual(sample.composer[1]!);
    expect(sample.scrollable, label).toBe(true);
    if (sample.pane[1]! - sample.pane[0]! <= 600) {
      expect(Math.abs((sample.composer[0]! - sample.pane[0]!) - (sample.pane[1]! - sample.composer[1]!)), label).toBeLessThanOrEqual(1);
    }
    expect(sample.terminalVisible, label).toBe(sample.terminal);
  }
}, 120_000);
