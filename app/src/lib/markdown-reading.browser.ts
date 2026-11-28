// Real renderer, synthetic IPC and Chromium only. No installed app is launched.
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
  console.warn(`Skipping Markdown reading browser tests: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server?.close(); });
const evaluate = <T>(code: string) => view!.evaluate<T>(code);
async function waitFor(condition: string) {
  const deadline = performance.now() + 30_000;
  while (!(await evaluate<boolean>(condition))) {
    if (performance.now() > deadline) throw new Error(`Browser condition timed out: ${condition}`);
    await Bun.sleep(30);
  }
}
async function settle() {
  await evaluate(`(() => { const { promise, resolve } = Promise.withResolvers(); requestAnimationFrame(() => requestAnimationFrame(resolve)); return promise; })()`);
}
async function capture(name: string) {
  const out = process.env.NOLI_295_SCREENSHOT_DIR;
  if (!out) return;
  const shot = await view!.cdp("Page.captureScreenshot", { format: "png" }) as { data: string };
  await Bun.write(`${out}/${name}.png`, Buffer.from(shot.data, "base64"));
}

test.skipIf(!view)("timeline reading controls preserve wrap preference, table data and thinking reader position", async () => {
  server = await createServer({ server: { host: "127.0.0.1", port: 0, strictPort: false }, clearScreen: false });
  await server.listen();
  const address = server.httpServer!.address();
  if (!address || typeof address === "string") throw new Error("Missing fixture server address");
  const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
  await view!.navigate("about:blank");
  await view!.cdp("Page.addScriptToEvaluateOnNewDocument", { source: fixture });
  const url = `http://127.0.0.1:${address.port}/?replies=8&older=0&seed=7`;
  await view!.navigate(url);
  await waitFor(`!!document.querySelector('[data-thread-key="local/thread-long"] .row-hit')`);
  await evaluate(`document.querySelector('[data-thread-key="local/thread-long"] .row-hit').click()`);
  await waitFor(`!!document.querySelector('.thread .row.assistant')`);
  // A reader scroll: upward input detaches the timeline before the offset moves.
  await evaluate(`(() => { const el = document.querySelector('.thread .scroll'); el.dispatchEvent(new WheelEvent('wheel', { deltaY: -el.scrollTop, bubbles: true })); el.scrollTop = 0; })()`);
  await settle();
  // Completed work is folded by default; inspect its activity at full density.
  await evaluate(`document.querySelector('.turn-fold[aria-expanded="false"]')?.click()`);
  await waitFor(`!!document.querySelector('.activity-head')`);
  await settle();
  const density = await evaluate<{ headers: number[]; prose: string }>(`(() => ({ headers: [...document.querySelectorAll('.activity-head')].map(el => el.getBoundingClientRect().height), prose: getComputedStyle(document.querySelector('.row.assistant .md')).fontSize }))()`);
  await capture("after-density");
  if (process.env.NOLI_295_SCREENSHOT_DIR) await Bun.write(`${process.env.NOLI_295_SCREENSHOT_DIR}/after-density.json`, JSON.stringify(density, null, 2));
  expect(density.headers.length).toBeGreaterThan(0);
  // T3's work rows (noli#338): 26 px each, as estimateRowHeight assumes.
  expect(density.headers.every(height => height === 26)).toBe(true);
  // Assistant prose at T3 Code's size (noli#338).
  expect(density.prose).toBe("14px");

  const code = `const value = "${"long-code-".repeat(60)}";`;
  const markdown = `Reading controls fixture\n\n\`\`\`ts\n${code}\n\`\`\`\n\n| Name | Value |\n| --- | --- |\n| A \\| B | \`code\` & **bold** |\n| comma,quote\" | two<br>lines |\n| Formula | =1+1 |\n\n[Issue](https://github.com/pingdotgg/t3code/issues/42)\n\n<script>window.__unsafeMarkdown = true</script><button onclick="window.__unsafeMarkdown=true">Unsafe control</button>`;
  await evaluate(`window.__noliPerf.appendDurable(${JSON.stringify(markdown)})`);
  await settle();
  await evaluate(`document.querySelector('[aria-label="Scroll to bottom"]')?.click()`);
  await waitFor(`!![...document.querySelectorAll('.row.assistant .md')].find(el => el.textContent.includes('Reading controls fixture'))`);
  await evaluate(`(() => { window.__reading = [...document.querySelectorAll('.row.assistant .md')].find(el => el.textContent.includes('Reading controls fixture')); window.__copied = []; Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async text => { window.__copied.push(text); } } }); })()`);
  await waitFor(`!!window.__reading.querySelector('[aria-label="Wrap code lines"]')`);
  expect(await evaluate<string>(`getComputedStyle(window.__reading.querySelector('pre')).whiteSpace`)).toBe("pre");
  // Headless Linux Chromium reports hover:none even without touch emulation.
  // Both controls stay visible there, just as they do on touch devices.
  await view!.cdp("Input.dispatchMouseEvent", { type: "mouseMoved", x: 0, y: 0 });
  const canHover = await evaluate<boolean>(`matchMedia('(hover: hover)').matches`);
  const controlOpacities = () => evaluate<string[]>(`['.code-copy-button', '.code-wrap-button'].map(selector => getComputedStyle(window.__reading.querySelector(selector)).opacity)`);
  expect(await controlOpacities()).toEqual(canHover ? ["0", "0"] : ["1", "1"]);
  for (const selector of [".code-copy-button", ".code-wrap-button"]) {
    await evaluate(`window.__reading.querySelector('${selector}').focus()`);
    expect(await controlOpacities()).toEqual(["1", "1"]);
    await evaluate(`window.__reading.querySelector('${selector}').blur()`);
    expect(await controlOpacities()).toEqual(canHover ? ["0", "0"] : ["1", "1"]);
  }
  await evaluate(`window.__reading.querySelector('[aria-label="Wrap code lines"]').click()`);
  await waitFor(`window.__reading.querySelector('[aria-label="Wrap code lines"]').getAttribute('aria-pressed') === 'true'`);
  expect(await evaluate<string>(`getComputedStyle(window.__reading.querySelector('pre')).whiteSpace`)).toBe("pre-wrap");
  expect(await evaluate<boolean>(`window.__reading.querySelector('pre').scrollWidth <= window.__reading.querySelector('pre').clientWidth + 1`)).toBe(true);
  await evaluate(`window.__reading.querySelector('[aria-label="Copy code"]').click()`);
  await waitFor(`window.__copied.length === 1`);
  expect(await evaluate<string>(`window.__copied[0]`)).toBe(code);
  for (const label of ["Copy table as Markdown", "Copy table as TSV"]) {
    await evaluate(`window.__reading.querySelector('[aria-label="${label}"]').click()`);
  }
  await waitFor(`window.__copied.length === 3`);
  expect(await evaluate<string>(`window.__copied[1]`)).toBe('| Name | Value |\n| --- | --- |\n| A \\| B | `code` & **bold** |\n| comma,quote" | two<br>lines |\n| Formula | =1+1 |');
  expect(await evaluate<string>(`window.__copied[2]`)).toBe('Name\tValue\nA | B\tcode & bold\n"comma,quote"""\t"two\nlines"\nFormula\t\'=1+1');
  expect(await evaluate<string>(`getComputedStyle(window.__reading.querySelector('.table-actions')).userSelect`)).toBe("none");
  await waitFor(`window.__reading.querySelector('.table-status').textContent === ''`);
  await evaluate(`window.__reading.querySelector('[aria-label="Export table as CSV"]').click()`);
  await waitFor(`window.__noliPerf.fixture.savedTextFiles?.length === 1 && window.__reading.querySelector('.table-status').textContent === 'Table saved as CSV'`);
  expect(await evaluate<string>(`window.__noliPerf.fixture.savedTextFiles[0].text`)).toBe('Name,Value\r\nA | B,code & bold\r\n"comma,quote""","two\nlines"\r\nFormula,\'=1+1');
  expect(await evaluate<string>(`window.__noliPerf.fixture.savedTextFiles[0].kind`)).toBe("csv");
  for (const [result, notice] of [["cancelled", "CSV export cancelled"], ["failed", "Could not save CSV. Try again."]]) {
    await evaluate(`(() => { window.__noliPerf.fixture.textSaveResult = ${JSON.stringify(result)}; window.__reading.querySelector('[aria-label="Export table as CSV"]').click(); })()`);
    await waitFor(`window.__reading.querySelector('.table-status').textContent === ${JSON.stringify(notice)}`);
  }
  await evaluate(`(() => { window.__noliPerf.fixture.textSaveResult = 'saved'; window.__reading.querySelector('[aria-label="Export table as CSV"]').click(); })()`);
  await waitFor(`window.__reading.querySelector('.table-status').textContent === 'Table saved as CSV'`);
  // This module needs DOM and Vite-compiled runes, so load it inside Chromium,
  // not through a static import in Bun's separate test VM.
  const spreadsheet = await evaluate<{ csv: string; tsv: string; markdown: string }>(`(async () => {
    const { tableText } = await import('/src/lib/markdown-reading.svelte.ts');
    const table = document.createElement('table');
    for (const value of ['Value', '=1+1', '+SUM(A1)', '-1', '@cmd', '\\t=2', '\\r=3', 'ordinary', 'normal\\tmiddle']) table.insertRow().insertCell().textContent = value;
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    const label = document.createElementNS('http://www.w3.org/2000/svg', 'text');
    label.textContent = 'hidden SVG text'; svg.append(label); table.rows[0].cells[0].append(svg);
    const markdown = tableText(table, 'markdown'); svg.remove();
    return { csv: tableText(table, 'csv'), tsv: tableText(table, 'tsv'), markdown };
  })()`);
  expect(spreadsheet.csv).toBe(['Value', "'=1+1", "'+SUM(A1)", "'-1", "'@cmd", "'\t=2", '"\'\r=3"', 'ordinary', 'normal\tmiddle'].join('\r\n'));
  expect(spreadsheet.tsv).toBe(['Value', "'=1+1", "'+SUM(A1)", "'-1", "'@cmd", '"\'\t=2"', '"\'\r=3"', 'ordinary', '"normal\tmiddle"'].join('\n'));
  expect(spreadsheet.markdown).not.toContain("hidden SVG text");
  expect(await evaluate<boolean>(`!!window.__unsafeMarkdown || !!window.__reading.querySelector('script, button[onclick]')`)).toBe(false);
  expect(await evaluate<boolean>(`!!window.__reading.querySelector('a.forge-link')`)).toBe(true);
  await evaluate(`window.__reading.scrollIntoView({ block: 'start' })`);
  await settle();
  await capture("after-reading-controls");

  await evaluate(`(() => { window.__noliPerf.startReply('thinking-reading'); window.__noliPerf.live({ event: 'stream_delta', message_id: 'thinking-reading', block: 0, kind: 'thinking', text: Array.from({length: 80}, (_, i) => 'Reasoning line ' + i + '\\n\\n').join('') }); })()`);
  // The live thought sits in its work group (noli#338): open the group, then the thought.
  await waitFor(`!![...document.querySelectorAll('[data-work-group]')].at(-1)`);
  await evaluate(`(() => { const group = [...document.querySelectorAll('[data-work-group]')].at(-1); const head = group.querySelector(':scope > .work-row:not(.open) > .activity-head'); head?.click(); })()`);
  await waitFor(`!![...document.querySelectorAll('[data-work-group] [data-category="thinking"]')].at(-1)`);
  await evaluate(`[...document.querySelectorAll('[data-work-group] [data-category="thinking"]')].at(-1).querySelector('.work-row:not(.open) > .activity-head')?.click()`);
  await waitFor(`!!document.querySelector('.thinking-scroll')`);
  await evaluate(`window.__thinking = document.querySelector('.thinking-scroll')`);
  await settle();
  expect(await evaluate<boolean>(`window.__thinking.clientHeight <= 384 && window.__thinking.scrollHeight > window.__thinking.clientHeight`)).toBe(true);
  await evaluate(`window.__noliPerf.live({ event: 'stream_delta', message_id: 'thinking-reading', block: 0, kind: 'thinking', text: '\\n\\nLive tail one' })`);
  await waitFor(`window.__thinking.textContent.includes('Live tail one')`);
  await settle();
  expect(await evaluate<number>(`window.__thinking.scrollHeight - window.__thinking.scrollTop - window.__thinking.clientHeight`)).toBeLessThanOrEqual(4);
  await evaluate(`(() => { window.__thinking.scrollTop = 100; window.__thinking.dispatchEvent(new Event('scroll')); window.__detached = window.__thinking.scrollTop; })()`);
  await evaluate(`window.__noliPerf.live({ event: 'stream_delta', message_id: 'thinking-reading', block: 0, kind: 'thinking', text: '\\n\\nDetached live tail' })`);
  await waitFor(`window.__thinking.textContent.includes('Detached live tail')`);
  await settle();
  expect(await evaluate<boolean>(`Math.abs(window.__thinking.scrollTop - window.__detached) < 1`)).toBe(true);
  await evaluate(`(() => { window.__thinking.scrollTop = window.__thinking.scrollHeight; window.__thinking.dispatchEvent(new Event('scroll')); })()`);
  await evaluate(`window.__noliPerf.live({ event: 'stream_delta', message_id: 'thinking-reading', block: 0, kind: 'thinking', text: '\\n\\nReattached live tail' })`);
  await waitFor(`window.__thinking.textContent.includes('Reattached live tail')`);
  await settle();
  expect(await evaluate<number>(`window.__thinking.scrollHeight - window.__thinking.scrollTop - window.__thinking.clientHeight`)).toBeLessThanOrEqual(4);
  await evaluate(`window.__thinking.scrollIntoView({ block: 'center' })`);
  await settle();
  await capture("after-thinking");

  // Preference survives a new document and a fresh Markdown mount on this device.
  await view!.navigate(url);
  await waitFor(`!!document.querySelector('[data-thread-key="local/thread-long"] .row-hit')`);
  await evaluate(`document.querySelector('[data-thread-key="local/thread-long"] .row-hit').click()`);
  await waitFor(`!!document.querySelector('.thread .row.assistant')`);
  await evaluate(`window.__noliPerf.appendDurable(${JSON.stringify(markdown)})`);
  await waitFor(`!![...document.querySelectorAll('[aria-label="Wrap code lines"]')].find(el => el.getAttribute('aria-pressed') === 'true')`);
}, 120_000);
