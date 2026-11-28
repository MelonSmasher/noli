#!/usr/bin/env bun
// Markdown/highlight/sanitize main-thread cost in the production build (#138).
// Requires a prepare.ts copy: every marked/hljs/DOMPurify call site is timed.
// Scenarios: open (large thread open, then historical tool expansions), stream
// (selected reply growing --chunk bytes at --hz to --stream-bytes while a key
// is typed every 120 ms), edit-preview (live diff growing to --diff-lines),
// tool-output (expanded running bash output growing to --output-lines), switch
// (long ⇄ short thread). Background A while B is selected is measure.ts.
//   bun markdown.ts --build <copy>/build --out r.json [--cpu-throttle 4] [--scenarios stream,switch]
// Per update: instrumented markdown time (lexer/parser incl. highlight/sanitize,
// CodeBlock highlight/sanitize), long tasks with their markdown share,
// frame intervals, keydown→next-frame, and producer lateness (backpressure).
import { chromium } from 'playwright';
import type { Page } from 'playwright';
import { resolve, join, extname, sep } from 'node:path';
import { existsSync, statSync } from 'node:fs';
interface Call { name: string; start: number; ms: number; bytes: number | null }
interface LongTask { start: number; duration: number }
interface PerfReport { windowMs: number; longTasks: { count: number; max: number; total: number; entries: LongTask[] }; frames: { count: number; p50: number; p95: number; max: number; over50ms: number }; events: unknown; markdownInstalls: number }
interface Bg { reset(): number; calls(from?: number): Call[]; report(): { inputToFrame: unknown; clickToFrame: unknown; trustedEvents?: unknown } }
interface Perf {
  report(from?: number, to?: number): PerfReport; waitQuiet(quietMs?: number, timeoutMs?: number, since?: number): Promise<{ lastMutation: number; paint: number; timedOut: boolean }>;
  startReply(id?: string): string; delta(id: string, text: string): void; endReply(id: string): void; sampleMarkdown(i: number): string;
  live(event: unknown): void; toolStarted(id?: string, name?: string): string; toolOutput(id: string, output: string): void;
}
declare global { interface Window { __noliBackground: Bg; __noliPerf: Perf } }
const args = process.argv.slice(2);
const arg = (name: string, fallback: string) => { const index = args.indexOf('--' + name); return index < 0 ? fallback : args[index + 1]!; };
const build = resolve(arg('build', '')), out = resolve(arg('out', 'markdown-profile-result.json')), label = arg('label', 'unnamed');
const replies = Number(arg('replies', '500')), toolLines = Number(arg('tool-lines', '120')), throttle = Number(arg('cpu-throttle', '1'));
const hz = Number(arg('hz', '30')), streamBytes = Number(arg('stream-bytes', '60000')), chunk = Number(arg('chunk', '64'));
const diffLines = Number(arg('diff-lines', '1200')), outputLines = Number(arg('output-lines', '3000')), switches = Number(arg('switches', '6'));
const backgroundThreads = Number(arg('background-threads', '24')), cpuProfile = args.includes('--cpu-profile');
const SCENARIOS = ['open', 'stream', 'edit-preview', 'tool-output', 'switch', 'navigation'];
const scenarios = arg('scenarios', SCENARIOS.slice(0, 5).join(',')).split(',');
for (const s of scenarios) if (!SCENARIOS.includes(s)) throw new Error(`Unknown scenario ${s}`);
if (!existsSync(join(build, 'index.html'))) throw new Error('--build must be a prepare.ts production build with index.html');
const server = Bun.serve({ hostname: '127.0.0.1', port: 0, async fetch(req) {
  const path = resolve(build, '.' + decodeURIComponent(new URL(req.url).pathname));
  if (path !== build && !path.startsWith(build + sep)) return new Response('Not found', { status: 404 });
  const file = existsSync(path) && !statSync(path).isDirectory() ? path : join(build, 'index.html');
  return new Response(Bun.file(file), { headers: { 'cache-control': 'no-store', ...(extname(file) === '.js' ? { 'content-type': 'text/javascript' } : {}) } });
} });
const browser = await chromium.launch({ headless: true, args: ['--disable-background-timer-throttling', '--disable-renderer-backgrounding', '--disable-backgrounding-occluded-windows'] });
const script = await Bun.file(join(import.meta.dir, 'ipc.js')).text() + '\n' + await Bun.file(join(import.meta.dir, 'background.js')).text();
const metadata = { label, build, chromium: browser.version(), replies, older: 60, toolLines, backgroundThreads, cpuThrottle: throttle, hz, streamBytes, chunk, diffLines, outputLines, switches, viewport: { width: 1440, height: 900 }, seed: 7, started: new Date().toISOString(), exclusions: ['native Tauri shell', 'real server/transport', 'WKWebView/WebView2'] };
const results: Record<string, unknown> = {};
const ROW = '[data-thread-key="local/thread-long"] .row-hit', COMPOSER = '.thread .composer-slot .prompt-input';
const stats = (values: number[]) => { const s = [...values].sort((a, b) => a - b), p = (q: number) => s[Math.min(s.length - 1, Math.floor(q * (s.length - 1) + 0.5))] ?? 0; return { count: s.length, total: s.reduce((a, b) => a + b, 0), p50: p(.5), p95: p(.95), max: s.at(-1) ?? 0 }; };
/** Per instrumented call site: count, total and distribution of inclusive time. Highlight is nested inside parser/parse. */
function attribute(calls: Call[]) {
  const names = [...new Set(calls.map(c => c.name))];
  return Object.fromEntries(names.map(n => [n, stats(calls.filter(c => c.name === n).map(c => c.ms))]));
}
// Top-level markdown work per render: lexer+parser(+nested highlight)+sanitize, parse+sanitize; CodeBlock highlight+sanitize.
const TOP: Record<string, true> = { 'markdown.parse': true, 'markdown.lexer': true, 'markdown.parser': true, 'markdown.sanitize': true, 'codeblock.highlight': true, 'codeblock.sanitize': true };
const topMs = (calls: Call[]) => calls.filter(c => TOP[c.name]).reduce((a, c) => a + c.ms, 0);
/** Long tasks with the markdown/highlight/sanitize time that ran inside each. */
function longTaskShare(tasks: LongTask[], calls: Call[]) {
  return tasks.map(t => ({ start: Math.round(t.start), duration: Math.round(t.duration), markdownMs: Math.round(topMs(calls.filter(c => c.start >= t.start && c.start < t.start + t.duration)) * 10) / 10 }));
}
async function page(): Promise<Page> {
  const context = await browser.newContext({ viewport: metadata.viewport, deviceScaleFactor: 1 });
  await context.addInitScript({ content: script });
  const p = await context.newPage();
  p.on('pageerror', e => { throw new Error(`Production renderer page error: ${e.message}`); });
  await p.goto(`http://127.0.0.1:${server.port}/?replies=${replies}&older=60&backgroundThreads=${backgroundThreads}&toolLines=${toolLines}&seed=7`);
  await p.locator(ROW).waitFor({ timeout: 60000 });
  await p.waitForTimeout(500);
  if (throttle > 1) { const cdp = await p.context().newCDPSession(p); await cdp.send('Emulation.setCPUThrottlingRate', { rate: throttle }); }
  if (!await p.evaluate(() => typeof window.__noliBackground.calls === 'function')) throw new Error('Run against a prepare.ts build (timed instrumentation absent)');
  return p;
}
async function quietWindow(p: Page, t0: number) {
  const quiet = await p.evaluate(t0 => window.__noliPerf.waitQuiet(500, 120000, t0), t0);
  return p.evaluate(({ t0, quiet }) => ({ quiet, toPaintMs: quiet.paint - t0, report: window.__noliPerf.report(t0, quiet.paint + 1), calls: window.__noliBackground.calls(t0) }), { t0, quiet });
}
async function openThread(p: Page) {
  const t0 = await p.evaluate(() => window.__noliBackground.reset());
  await p.locator(ROW).click();
  await p.locator(COMPOSER).waitFor({ timeout: 60000 });
  const w = await quietWindow(p, t0);
  return { toPaintMs: w.toPaintMs, longTasks: longTaskShare(w.report.longTasks.entries, w.calls), longTaskCount: w.report.longTasks.count, longTaskTotal: w.report.longTasks.total, frames: w.report.frames, markdownTopMs: topMs(w.calls), markdownInstalls: w.report.markdownInstalls, calls: attribute(w.calls) };
}
async function scenarioOpen() {
  const p = await page();
  const open = await openThread(p);
  // Expand historical activity groups and tool cards (tool outputs through CodeBlock), scrolling up to find them.
  const expansions = [];
  for (let scrolls = 0; expansions.length < 12 && scrolls < 30;) {
    // A collapsed group or tool card inside the viewport; tagged so the click targets that exact element.
    const found = await p.evaluate(() => {
      const view = document.querySelector('.thread .scroll')!.getBoundingClientRect();
      const target = [...document.querySelectorAll<HTMLElement>('.thread .scroll summary.group-head, .thread .scroll .tool-head[aria-expanded="false"]')]
        .find(el => { const r = el.getBoundingClientRect(); return r.top >= view.top && r.bottom <= view.bottom && !(el.tagName === 'SUMMARY' && el.closest('details')?.open); });
      document.querySelector('[data-md-target]')?.removeAttribute('data-md-target');
      target?.setAttribute('data-md-target', '');
      return !!target;
    });
    if (!found) {
      await p.evaluate(() => { const el = document.querySelector('.thread .scroll'); if (el) el.scrollTop -= 600; });
      await p.waitForTimeout(300); scrolls++; continue;
    }
    const t0 = await p.evaluate(() => window.__noliBackground.reset());
    await p.locator('[data-md-target]').click();
    const w = await quietWindow(p, t0);
    const codeblock = w.calls.filter(c => c.name.startsWith('codeblock.'));
    expansions.push({ toPaintMs: w.toPaintMs, longTasks: longTaskShare(w.report.longTasks.entries, w.calls), markdownTopMs: topMs(w.calls), codeblockCalls: codeblock.length, codeblockBytes: codeblock.filter(c => c.name === 'codeblock.highlight').reduce((a, c) => a + (c.bytes ?? 0), 0) });
  }
  await p.context().close();
  return { open, expansions };
}
/** Drives `pump(step)` at --hz in the page while the composer is typed into; returns per-update cost. */
async function streamed(p: Page, kind: string, steps: number) {
  await p.locator(COMPOSER).focus();
  const t0 = await p.evaluate(() => window.__noliBackground.reset());
  const done = p.evaluate(async ({ kind, steps, hz, streamBytes, chunk, diffLines, outputLines }) => {
    const perf = window.__noliPerf, marks: { t: number; bytes: number }[] = [];
    let text = '', id = '', call = '';
    if (kind === 'stream') {
      for (let i = 1; text.length < streamBytes; i++) text += (i > 1 ? '\n\n' : '') + perf.sampleMarkdown(1000 + i);
      text = text.slice(0, streamBytes);
      id = perf.startReply();
    } else {
      call = `${kind}-live`;
      const lines = kind === 'edit-preview' ? diffLines : outputLines;
      const body: string[] = [];
      for (let i = 0; i < lines; i++) body.push(kind === 'edit-preview'
        ? `${['+', '-', ' '][i % 3]}  const value${i} = rows.filter((row) => row.binding_id === binding && row.position < ${i}); // keep window ${i}`
        : `app/src/lib/store.svelte.ts:${i}: The timeline store rebuilds every row whenever a live delta arrives (${i}).`);
      text = body.join('\n');
      perf.live({ event: 'tool_started', tool: { call_id: call, name: kind === 'edit-preview' ? 'edit' : 'bash', arguments: kind === 'edit-preview' ? { path: 'app/src/lib/store.svelte.ts', previewDiff: '' } : { command: 'cargo test' }, intent: 'Live', output: '' } });
    }
    const wait = Promise.withResolvers<void>();
    if (kind !== 'stream') {
      // Delivery is pulled once per frame; wait for the live card, then open it as a reader would (edit previews open themselves).
      let card: HTMLElement | null = null;
      for (let frame = 0; frame < 120 && !card; frame++) {
        await new Promise<void>(r => requestAnimationFrame(() => r()));
        card = document.querySelector<HTMLElement>('.thread .scroll .tool-head[aria-label*="running"]');
      }
      if (!card) throw new Error('Live tool card absent');
      if (kind === 'tool-output' && card.getAttribute('aria-expanded') === 'false') card.click();
    }
    const per = kind === 'stream' ? chunk : Math.ceil(text.length / steps), begin = performance.now(), period = 1000 / hz;
    let sent = 0, tick = 0;
    const pump = () => {
      const next = Math.min(text.length, sent + per), piece = text.slice(sent, next);
      marks.push({ t: performance.now(), bytes: next });
      if (kind === 'stream') perf.delta(id, piece);
      else if (kind === 'edit-preview') perf.live({ event: 'tool_started', tool: { call_id: call, name: 'edit', arguments: { path: 'app/src/lib/store.svelte.ts', previewDiff: text.slice(0, next) }, intent: 'Live', output: '' } });
      else perf.toolOutput(call, text.slice(0, next));
      sent = next; tick++;
      if (sent >= text.length) { wait.resolve(); return; }
      setTimeout(pump, Math.max(0, begin + tick * period - performance.now()));
    };
    setTimeout(pump, period);
    await wait.promise;
    await new Promise<void>(r => requestAnimationFrame(() => requestAnimationFrame(() => r())));
    return { marks, end: performance.now(), lateness: marks.map((m, i) => Math.max(0, m.t - (begin + (i + 1) * period))) };
  }, { kind, steps, hz, streamBytes, chunk, diffLines, outputLines });
  // A reader types while the reply grows: real key presses, event→next frame recorded by background.js.
  let finished = false; void done.then(() => { finished = true; }, () => { finished = true; });
  let typed = '';
  while (!finished) { const c = 'abcdefghij'[typed.length % 10]!; await p.keyboard.type(c); typed += c; await p.waitForTimeout(120); }
  const stream = await done;
  const value = await p.locator(COMPOSER).textContent() ?? '';
  if (value !== typed) throw new Error(`Typing integrity failure: ${JSON.stringify(typed)} vs ${JSON.stringify(value)}`);
  const data = await p.evaluate(({ t0, end }) => ({ report: window.__noliPerf.report(t0, end), calls: window.__noliBackground.calls(t0), keyToFrame: window.__noliBackground.interactionFrames().filter(e => e.type === 'keydown').map(e => e.ms) }), { t0, end: stream.end });
  // Assign each instrumented call to the update that preceded it.
  const per = stream.marks.map((m, i) => { const until = stream.marks[i + 1]?.t ?? stream.end; const cs = data.calls.filter(c => c.start >= m.t && c.start < until); return { bytes: m.bytes, ms: topMs(cs), renders: cs.filter(c => c.name === 'markdown.lexer' || c.name === 'markdown.parse' || c.name === 'codeblock.highlight').length }; });
  const buckets: Record<string, unknown> = {};
  const size = kind === 'stream' ? 10000 : Math.ceil(stream.marks.at(-1)!.bytes / 6 / 1000) * 1000;
  for (const u of per) { const b = `${Math.floor(u.bytes / size) * size / 1000}-${(Math.floor(u.bytes / size) + 1) * size / 1000}KB`; ((buckets[b] ??= []) as number[]).push(u.ms); }
  return {
    updates: per.length, finalBytes: stream.marks.at(-1)?.bytes, typed: typed.length,
    longTaskCount: data.report.longTasks.count, longTaskTotal: data.report.longTasks.total, longTaskMax: data.report.longTasks.max, longTasks: longTaskShare(data.report.longTasks.entries, data.calls),
    frames: data.report.frames, keyToFrame: stats(data.keyToFrame), events: data.report.events, lateness: stats(stream.lateness),
    perUpdateMarkdownMs: stats(per.map(u => u.ms)), perUpdateBySize: Object.fromEntries(Object.entries(buckets).map(([k, v]) => [k, stats(v as number[])])),
    rendersPerUpdate: stats(per.map(u => u.renders)), calls: attribute(data.calls),
  };
}
async function scenarioLive(kind: string) {
  const p = await page();
  await openThread(p);
  const steps = kind === 'stream' ? Math.ceil(streamBytes / chunk) : kind === 'edit-preview' ? Math.ceil(diffLines / 4) : Math.ceil(outputLines / 10);
  const r = await streamed(p, kind, steps);
  await p.context().close();
  return r;
}
async function scenarioSwitch() {
  const p = await page();
  await openThread(p);
  const rounds = [];
  for (let i = 0; i < switches; i++) {
    for (const target of ['[data-thread-key="local/thread-short-1"] .row-hit', ROW]) {
      const t0 = await p.evaluate(() => window.__noliBackground.reset());
      await p.locator(target).click();
      await p.locator(COMPOSER).waitFor();
      const w = await quietWindow(p, t0);
      rounds.push({ to: target.includes('short') ? 'short' : 'long', toPaintMs: w.toPaintMs, longTaskCount: w.report.longTasks.count, longTaskMax: w.report.longTasks.max, longTasks: longTaskShare(w.report.longTasks.entries, w.calls), markdownTopMs: topMs(w.calls), renders: w.calls.filter(c => c.name === 'markdown.lexer' || c.name === 'markdown.parse').length, frames: w.report.frames });
    }
  }
  await p.context().close();
  return { rounds };
}
/** Settings → Back to the selected long thread (the conversation remounts), --switches times; click → next frame and long tasks. */
async function scenarioNavigation() {
  const p = await page();
  await openThread(p);
  const cdp = cpuProfile ? await p.context().newCDPSession(p) : null;
  if (cdp) { await cdp.send('Profiler.enable'); await cdp.send('Profiler.setSamplingInterval', { interval: 200 }); }
  const rounds = [];
  for (let i = 0; i < switches; i++) {
    await p.locator('.app-nav [data-view="settings"]').click();
    await p.locator('.settings').waitFor();
    await p.waitForTimeout(400);
    if (cdp && i === switches - 1) await cdp.send('Profiler.start');
    const t0 = await p.evaluate(() => window.__noliBackground.reset());
    await p.locator('.back-button').click();
    await p.locator(COMPOSER).waitFor();
    const w = await quietWindow(p, t0);
    const click = await p.evaluate(() => window.__noliBackground.interactionFrames().filter(e => e.type === 'click').map(e => e.ms));
    rounds.push({ clickToFrameMs: click[0] ?? null, toPaintMs: w.toPaintMs, longTasks: longTaskShare(w.report.longTasks.entries, w.calls), markdownTopMs: topMs(w.calls), renders: w.calls.filter(c => c.name === 'markdown.lexer' || c.name === 'markdown.parse').length, frames: w.report.frames });
  }
  const profile = cdp ? (await cdp.send('Profiler.stop')).profile : null;
  await p.context().close();
  return { rounds, clickToFrame: stats(rounds.flatMap(r => r.clickToFrameMs === null ? [] : [r.clickToFrameMs])), cpuProfile: profile };
}
try {
  for (const s of scenarios) {
    results[s] = s === 'open' ? await scenarioOpen() : s === 'switch' ? await scenarioSwitch() : s === 'navigation' ? await scenarioNavigation() : await scenarioLive(s);
    await Bun.write(out, JSON.stringify({ metadata, results }, null, 2));
    console.log(`${label} ${s} done`);
  }
} finally { await browser.close(); server.stop(); }
