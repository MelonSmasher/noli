#!/usr/bin/env bun
import { chromium } from 'playwright';
import type { Page } from 'playwright';
import { resolve, join, extname, sep } from 'node:path';
import { existsSync, statSync } from 'node:fs';
interface Report { instrumentationAvailable: boolean; actualMarkdownParses: number; summary: { sourceRows: number }; [name: string]: unknown }
interface Background {
  reset(): number;
  start(options: { mode: string; remote: boolean; activeThreads: number; hz: number; burst: number; durationMs: number }): number;
  stop(): void;
  report(): Report;
  armInteraction(id: string): void;
  subscriptions(): unknown;
  summary(machine: string, id: string, patch?: Record<string, unknown>, revision?: string): unknown;
  inspectRow(machine: string, id: string): unknown;
}
declare global { interface Window { __noliBackground: Background; __noliPerf: { counts: unknown; unhandled: string[] } } }
interface TransitionSnapshot { label: string; statuses: string[]; classes: string; title: string | null; order: string[] }
const args = process.argv.slice(2);
function arg(name: string, fallback: string) { const index = args.indexOf('--' + name); return index < 0 ? fallback : args[index + 1]; }
const build = resolve(arg('build', '')), out = resolve(arg('out', 'background-profile-result.json'));
const label = arg('label', 'unnamed'), replies = Number(arg('replies', '500')), threads = Number(arg('threads', '500'));
const durationMs = Number(arg('duration-ms', '2400')), runs = Number(arg('runs', '3'));
const cadence = arg('cadence', 'realistic'), hz = Number(arg('hz', cadence === 'burst' ? '60' : '30')), burst = Number(arg('burst', cadence === 'burst' ? '8' : '1'));
const activeThreads = Number(arg('active-threads', '8'));
const modes = arg('modes', 'idle,identical,revision,status,same-revision-status').split(',');
const scenarios = arg('scenarios', 'selected-single,selected-many,selected-remote,collapsed,settings,no-selection').split(',');
const instrumentationRequired = !args.includes('--allow-uninstrumented');
const profileCpu = args.includes('--cpu-profile');
if (!existsSync(join(build, 'index.html'))) throw new Error('--build must be a production app/build with index.html');
for (const [name, value] of Object.entries({ replies, threads, activeThreads, durationMs, runs, hz, burst })) if (!Number.isInteger(value) || value < 1) throw new Error(`Invalid ${name}: ${value}`);
for (const mode of modes) if (!['idle', 'identical', 'revision', 'status', 'same-revision-status'].includes(mode)) throw new Error(`Unknown mode ${mode}`);
for (const scenario of scenarios) if (!['selected-single', 'selected-many', 'selected-remote', 'collapsed', 'settings', 'no-selection'].includes(scenario)) throw new Error(`Unknown scenario ${scenario}`);
if (!['realistic', 'burst'].includes(cadence)) throw new Error(`Unknown cadence ${cadence}`);
if (args.includes('--transitions') && (!scenarios.includes('selected-single') || !modes.includes('idle'))) throw new Error('--transitions requires selected-single scenario and idle mode');
const server = Bun.serve({ hostname: '127.0.0.1', port: 0, async fetch(req) {
  const url = new URL(req.url), path = resolve(build, '.' + decodeURIComponent(url.pathname));
  if (path !== build && !path.startsWith(build + sep)) return new Response('Not found', { status: 404 });
  const file = existsSync(path) && !statSync(path).isDirectory() ? path : join(build, 'index.html');
  return new Response(Bun.file(file), { headers: { 'cache-control': 'no-store', ...(extname(file) === '.js' ? { 'content-type': 'text/javascript' } : {}) } });
} });
const browser = await chromium.launch({ headless: !args.includes('--headed'), args: ['--disable-background-timer-throttling', '--disable-renderer-backgrounding', '--disable-backgrounding-occluded-windows'] });
const script = await Bun.file(join(import.meta.dir, 'ipc.js')).text() + '\n' + await Bun.file(join(import.meta.dir, 'background.js')).text();
const results: unknown[] = [];
const metadata = { label, build, chromium: browser.version(), replies, threadsPerMachine: threads, inboxRows: threads * 2 + 3, activeThreads, durationMs, runs, cadence, hz, burst, viewport: { width: 1440, height: 900 }, seed: 7, instrumentationRequired, scenarios, modes, started: new Date().toISOString(), exclusions: ['native Tauri shell', 'real server/database/transport', 'WKWebView/WebView2'] };
async function save() { await Bun.write(out, JSON.stringify({ metadata, results }, null, 2)); }
const ROW = '[data-thread-key="local/thread-long"] .row-hit', COMPOSER = '.thread .composer-slot .prompt-input';
async function stable(page: Page) { await page.waitForTimeout(600); await page.evaluate(() => { const { promise, resolve } = Promise.withResolvers<void>(); requestAnimationFrame(() => requestAnimationFrame(() => resolve())); return promise; }); }
async function phase(page: Page, scenario: string, mode: string, interactions: boolean) {
  const input = scenario === 'settings' ? page.locator('#terminal-font') : scenario === 'no-selection' ? page.locator('[aria-label="Search threads"]') : page.locator(COMPOSER);
  if (interactions) { if (scenario === 'settings' || scenario === 'no-selection') await input.fill(''); else await input.evaluate(el => { el.textContent = ''; el.dispatchEvent(new Event('input', { bubbles: true })); }); await input.focus(); }
  const cpu = profileCpu ? await page.context().newCDPSession(page) : null;
  if (cpu) { await cpu.send('Profiler.enable'); await cpu.send('Profiler.setSamplingInterval', { interval: 1000 }); await cpu.send('Profiler.start'); }
  const t0 = await page.evaluate(options => { const bg = window.__noliBackground; const t0 = bg.reset(); if (options.mode !== 'idle') bg.start(options); return t0; }, { mode, remote: scenario === 'selected-remote', activeThreads: scenario === 'selected-single' ? 1 : Math.min(activeThreads, threads), hz, burst, durationMs });
  const interactionsResults: unknown[] = [];
  if (interactions) {
    const text = 'background typing remains responsive';
    for (let i = 0; i < text.length; i++) {
      await page.evaluate(id => window.__noliBackground.armInteraction(id), `key-${i}`);
      const begin = performance.now();
      await page.keyboard.type(text[i]);
      interactionsResults.push({ id: `key-${i}`, kind: 'typing', automationRoundTripMs: performance.now() - begin });
      await page.waitForTimeout(22);
    }
    // The composer is contenteditable: its text uses no-break spaces where a typed space would collapse.
    const value = scenario === 'settings' || scenario === 'no-selection' ? await input.inputValue() : (await input.textContent() ?? '').replaceAll('\u00a0', ' ');
    interactionsResults.push({ kind: 'typing-integrity', expected: text, value, ok: text === value });
    if (value !== text) throw new Error(`Typing integrity failure: expected ${JSON.stringify(text)}, received ${JSON.stringify(value)}`);
    // Real production UI clicks, after stationary measurements. Settings Back then
    // return; other views collapse/expand once. Never change the selected B.
    const selector = scenario === 'settings' ? '.back-button' : '.sidebar-toggle';
    await page.evaluate(() => window.__noliBackground.armInteraction('click-0'));
    let begin = performance.now(); await page.locator(selector).click();
    interactionsResults.push({ id: 'click-0', kind: 'click', automationRoundTripMs: performance.now() - begin });
    await page.waitForTimeout(100);
    await page.evaluate(() => window.__noliBackground.armInteraction('click-1'));
    begin = performance.now();
    await page.locator(scenario === 'settings' ? '.app-nav [data-view="settings"]' : '.sidebar-toggle').click();
    interactionsResults.push({ id: 'click-1', kind: 'click', automationRoundTripMs: performance.now() - begin });
  }
  // Wait in browser time, so an overloaded renderer cannot shorten the window.
  await page.evaluate(async ({ t0, durationMs }) => { const remain = t0 + durationMs - performance.now(); if (remain > 0) { const wait = Promise.withResolvers<void>(); setTimeout(wait.resolve, remain); await wait.promise; } window.__noliBackground.stop(); const frames = Promise.withResolvers<void>(); requestAnimationFrame(() => requestAnimationFrame(() => frames.resolve())); await frames.promise; }, { t0, durationMs });
  const report = await page.evaluate(() => window.__noliBackground.report());
  if (interactions && mode !== 'idle') {
    const events = report.trustedEvents;
    // The contenteditable composer cancels `input` (it applies text itself), so its typing is the keydown.
    const active = (type: string) => Array.isArray(events) && events.some(event => typeof event === 'object' && event !== null && 'type' in event && event.type === type && 'backgroundActive' in event && event.backgroundActive === true);
    if (!(active('input') || active('keydown')) || !active('click')) throw new Error('Interaction coverage requires typing and click during active summaries; increase --duration-ms');
  }
  const cpuProfile = cpu ? (await cpu.send('Profiler.stop')).profile : null;
  if (cpu) await cpu.detach();
  return { phase: interactions ? 'interaction' : 'stationary', interactionsResults, report, cpuProfile };
}
async function scrollPhase(page: Page, scenario: string, mode: string) {
  if (scenario === 'settings' || scenario === 'no-selection') return { available: false };
  const scroll = page.locator('.thread .scroll');
  const box = await scroll.boundingBox();
  if (!box) throw new Error('Selected B scroll viewport absent');
  await page.evaluate(() => { const el = document.querySelector('.thread .scroll'); if (el) el.scrollTop = el.scrollHeight; });
  await stable(page);
  await page.evaluate(options => { const bg = window.__noliBackground; bg.reset(); if (options.mode !== 'idle') bg.start(options); }, { mode, remote: scenario === 'selected-remote', activeThreads: scenario === 'selected-single' ? 1 : Math.min(activeThreads, threads), hz, burst, durationMs });
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  const from = await scroll.evaluate(el => ({ top: el.scrollTop, height: el.scrollHeight }));
  const steps = Math.max(8, Math.floor(durationMs / 40)), delta = Math.max(100, Math.ceil(from.top / steps));
  for (let i = 0; i < steps; i++) { await page.mouse.wheel(0, -delta); await page.waitForTimeout(16); }
  await page.evaluate(() => window.__noliBackground.stop());
  await page.waitForTimeout(150);
  return { available: true, steps, delta, from, to: await scroll.evaluate(el => ({ top: el.scrollTop, height: el.scrollHeight })), report: await page.evaluate(() => window.__noliBackground.report()), interpretation: 'Newly visible B rows may parse legitimately; compare idle scroll and stationary phase separately.' };
}
async function transitionProbe(page: Page) {
  const snapshots: TransitionSnapshot[] = [];
  const snapshot = async (label: string) => snapshots.push(await page.evaluate(label => {
    const row = document.querySelector('[data-thread-key="local/thread-bg-0"]');
    return { label, statuses: row ? Array.from(row.querySelectorAll('[role="img"]')).map(el => el.getAttribute('aria-label') ?? '') : [], classes: row?.className ?? '', title: row?.querySelector('.row-hit')?.getAttribute('aria-label') ?? null, order: Array.from(document.querySelectorAll('[data-thread-key]')).map(el => el.getAttribute('data-thread-key') ?? '') };
  }, label));
  await page.evaluate(() => {
    const bg = window.__noliBackground;
    bg.summary('local', 'thread-bg-0', { activity: 'starting' });
    bg.summary('local', 'thread-bg-0', { activity: 'running' });
    bg.summary('local', 'thread-bg-0', { activity: 'idle', unread: true, needs_attention: false });
  });
  await stable(page); await snapshot('rapid-start-running-idle');
  await page.evaluate(() => window.__noliBackground.summary('local', 'thread-bg-0', { activity: 'needs_input', unread: true }, 'same'));
  await stable(page); await snapshot('same-revision-needs-input');
  await page.evaluate(() => window.__noliBackground.summary('local', 'thread-bg-0', { activity: 'failed', unread: true, needs_attention: true, attention_reason: 'Probe failure' }));
  await stable(page); await snapshot('problem');
  await page.evaluate(() => window.__noliBackground.summary('local', 'thread-bg-0', { activity: 'idle', unread: false, needs_attention: false }));
  await stable(page); await snapshot('read');
  await page.evaluate(() => window.__noliBackground.summary('local', 'thread-bg-0', { title: 'STALE MUST NOT APPEAR', activity: 'running' }, 'older'));
  await stable(page); await snapshot('older-rejected');
  const rowIndex = snapshots[0].order.indexOf('local/thread-bg-0');
  const checks = {
    rapidCompletionOrderObserved: rowIndex === 0,
    rapidCompletionDone: snapshots[0].statuses.includes('Done'),
    sameRevisionActivityApplied: snapshots[1].statuses.includes('Waiting for input'),
    attentionAndFailureApplied: snapshots[2].statuses.includes('Problem'),
    readApplied: snapshots[3].statuses.includes('Read'),
    olderRevisionRejected: !snapshots[4].title?.includes('STALE MUST NOT APPEAR') && snapshots[4].statuses.includes('Read'),
  };
  if (Object.values(checks).some(passed => !passed)) throw new Error(`Transition acceptance failed: ${JSON.stringify({ checks, snapshots })}`);
  return { checks, snapshots };
}
try {
  for (let run = 0; run < runs; run++) for (const scenario of scenarios) for (const mode of modes) {
    const context = await browser.newContext({ viewport: metadata.viewport, deviceScaleFactor: 1 });
    await context.addInitScript({ content: script });
    const page = await context.newPage(), errors: string[] = [];
    const pageErrors: string[] = [];
    page.on('pageerror', e => { pageErrors.push(e.message); errors.push(e.message); }); page.on('console', msg => { if (msg.type() === 'error') errors.push(msg.text()); });
    try {
      await page.goto(`http://127.0.0.1:${server.port}/?replies=${replies}&older=60&backgroundThreads=${threads}&seed=7`);
      await page.locator(ROW).waitFor({ timeout: 60000 }); await stable(page);
      if (scenario !== 'no-selection') {
        await page.locator(ROW).click(); await page.locator(COMPOSER).waitFor({ timeout: 60000 }); await stable(page);
      }
      if (scenario === 'collapsed') await page.locator('.sidebar-toggle').click();
      if (scenario === 'settings') {
        await page.locator('.app-nav [data-view="settings"]').click();
        await page.locator('.settings .nav-item', { hasText: 'Appearance' }).click();
        await page.locator('#terminal-font').waitFor();
      }
      await stable(page);
      const available = await page.evaluate(() => window.__noliBackground.report().instrumentationAvailable);
      if (instrumentationRequired && !available) throw new Error('Actual marked counters absent. Build separate app with prepare.ts; do not claim DOM installs are parse counts.');
      const before = await page.evaluate(() => ({ subscriptions: window.__noliBackground.subscriptions(), counts: window.__noliPerf.counts, documentNodes: document.querySelectorAll('*').length, rows: document.querySelectorAll('.row-slot').length, selected: document.querySelector('[data-thread-key].active')?.getAttribute('data-thread-key') ?? null }));
      const stationary = await phase(page, scenario, mode, false);
      const interaction = await phase(page, scenario, mode, true);
      const scroll = await scrollPhase(page, scenario, mode);
      let transitions = null;
      if (args.includes('--transitions') && scenario === 'selected-single' && mode === 'idle') transitions = await transitionProbe(page);
      results.push({ run, scenario, mode, before, stationary, interaction, scroll, transitions, errors, unhandledIpc: await page.evaluate(() => window.__noliPerf.unhandled) });
      await save();
      if (pageErrors.length) throw new Error(`Production renderer page errors: ${JSON.stringify(pageErrors)}`);
      console.log(`${label} run=${run} ${scenario}/${mode} parses=${stationary.report.actualMarkdownParses} summaries=${stationary.report.summary.sourceRows}`);
    } catch (error) {
      results.push({ run, scenario, mode, error: error instanceof Error ? error.message : String(error), errors }); await save(); throw error;
    } finally { await context.close(); }
  }
} finally { await browser.close(); server.stop(); }
