#!/usr/bin/env bun
// Renderer-only idle baseline. The native provider/RPC acceptance run is separate.
import { chromium } from "playwright";
import { resolve, join, sep, extname } from "node:path";
import { existsSync, statSync, mkdtempSync, chmodSync } from "node:fs";
import { tmpdir } from "node:os";
import assert from "node:assert/strict";

const args = process.argv.slice(2);
const option = (name: string) => { const index = args.indexOf(`--${name}`); return index < 0 ? undefined : args[index + 1]; };
const regressions = args.includes("--regressions");
const buildArg = option("build");
if (!buildArg) throw new Error("Pass --build with a parent-qualified production app build.");
const build = resolve(buildArg);
if (!existsSync(join(build, "index.html"))) throw new Error("The production build has no index.html.");
const samples = Number(option("samples") ?? 40);
if (!Number.isInteger(samples) || samples < 20 || samples > 200) throw new Error("Use 20 to 200 measured samples.");
const directory = mkdtempSync(join(tmpdir(), "noli-issue-pane-idle-"));
chmodSync(directory, 0o700);
const output = join(directory, regressions ? "issue-pane-regressions.json" : "issue-pane-p95.json");
const baseFixture = await Bun.file(join(import.meta.dir, "background-profile/ipc.js")).text();
const issueFixture = String.raw`
(() => {
  const regression = window.__noliIssueRegressionMode === true;
  let hold = null, pending = null;
  const providerUnavailable = new URLSearchParams(location.search).has('issueOffline');
  window.__noliIssueActions = [];
  window.__noliIssueControl = { arm: value => { hold = value; }, held: () => pending !== null, release: fail => { const current = pending; pending = null; if (!current) throw new Error('No held read'); fail ? current.reject(new Error('Delayed fixture failure')) : current.resolve(); } };
  const origin = 'https://git.fixture.invalid';
  const account = '019a12a0-0000-7000-8000-000000000001';
  const repository = { origin, id: { provider: 'gitlab', project_id: '17' } };
  const now = Date.UTC(2026, 0, 1);
  const forge = { origin: { id: origin, provider: 'gitlab', web_base: origin, rest_base: origin + '/api/v4', graphql_url: origin + '/api/graphql', revision: 1, ca_policy: null, ssh_hosts: [], legacy_hosts: [] }, probe: null, accounts: [{ id: account, origin, user_id: '4', login: 'idle-fixture', method: 'scoped_token', scopes: ['read_api'], installations: [], verified_ms: now, scope: 'this_machine', state: 'ready', source_machine: null, authorization_generation: 1 }] };
  const context = { repository, account, authorization_generation: 1, binding_generation: 1, origin_revision: 1, ca_policy: null };
  const actor = { origin, account, user_id: '4', login: 'idle-fixture', authorization_generation: 1, binding_generation: 1 };
  const prefs = { revision: '1', entries: [{ key: { field: 'issue_filters' }, effective: { field: 'issue_filters', value: [] }, default_value: { field: 'issue_filters', value: [] }, source: 'default', local: null, fleet: null, candidates: [], conflict: false }], sync: { authorized: false, peers: [], pending: 0, conflicts: [], last_sync_ms: null }, pending: false };
  const user = { id: '4', login: 'idle-fixture', display_name: 'Idle fixture' };
  const issues = Array.from({ length: 100 }, (_, index) => ({ handle: { origin, account, repository: repository.id, kind: 'issue', resource: { type: 'gitlab', id: String(100 + index), number: String(index + 1) }, web_url: origin + '/team/private/-/issues/' + (index + 1) }, title: 'Private idle issue ' + (index + 1), body: window.__noliPerf.sampleMarkdown(index + 1), state: 'opened', author: user, assignees: [user], labels: ['performance', 'native'], milestone: { id: '8', title: 'Tasks' }, created_ms: now, updated_ms: now, confidential: true, issue_type: 'issue' }));
  const providerText = '[README.md](README.md) [Local file](noli-file:README.md) [Provider context](noli-context:' + encodeURIComponent(JSON.stringify({version:1,kind:'workspace',label:'Provider context',mode:'live',text:'',source:{machineId:'local',threadId:'thread-long',referenceId:'unrelated-reference'}})) + ') [Provider resource](noli-forge:resource?handle=' + encodeURIComponent(JSON.stringify(issues[0].handle)) + ') [Upstream web](https://git.fixture.invalid/team/private)';
  if (regression) for (const issue of issues) issue.body = providerText;
  const original = window.__TAURI_INTERNALS__.invoke;
  let callCount = 0;
  window.__noliIssueSamples = [];
  window.addEventListener('noli:issue-pane-ready', event => window.__noliIssueSamples.push(event.detail));
  window.__TAURI_INTERNALS__.invoke = async (name, args = {}) => {
    if (name === 'client_call') {
      window.__noliIssueActions.push({ name, command: args.call.command });
      const command = args.call.command;
      if (command.command === 'forge') {
        if (command.request.op === 'cache_context') return { command: 'forge', result: { op: 'cache_context', result: context } };
        if (command.request.op === 'diagnostics') return { command: 'forge', result: { op: 'diagnostics', result: { actor, repository, checked_ms: now, permissions: {}, access_level: 40, projects: { state: 'supported' }, graphql: { state: 'supported' }, limitations: [] } } };
        if (command.request.op === 'bind_repository') return { command: 'forge', result: { op: 'bind_repository', result: { repository, account, generation: 1 } } };
        throw new Error('Idle fixture refuses forge writes');
      }
      if (command.command === 'preferences.get') return { command: command.command, result: prefs };
      if (command.command === 'forge.issues') {
        callCount++;
        if (providerUnavailable && !command.request.offline) throw new Error('Private fixture provider unavailable');
        if (JSON.stringify(command.owner) !== JSON.stringify({ type: 'repository', repository, account })) throw new Error('Wrong private fixture owner');
        const read = command.request.read;
        let data;
        const page = (items) => ({ items, next_page: null, truncated: false });
        if (read.action === 'list') data = { type: 'list', value: { items: issues.slice((read.page - 1) * 50, read.page * 50), next_page: read.page === 1 ? 2 : null, truncated: false } };
        else if (read.action === 'detail') {
          const issue = issues.find(issue => issue.handle.resource.id === read.handle.resource.id);
          if (!issue) throw new Error('Unknown private fixture issue');
          data = { type: 'detail', value: issue };
        } else if (read.action === 'timeline') data = { type: 'timeline', value: { items: Array.from({ length: regression ? 2 : 50 }, (_, index) => ({ id: String(index + 1), event: 'commented', body: regression ? providerText : window.__noliPerf.sampleMarkdown(index + 101), author: user, created_ms: now + index * 60000, resource: regression && index === 0 ? { ...issues[0].handle, kind: 'review', repository: { provider: 'gitlab', project_id: '18' }, web_url: origin + '/team/other/-/merge_requests/1' } : null, commit: null })), next_page: regression && read.page === 1 ? 2 : null, truncated: false } };
        else if (read.action === 'relations') data = { type: 'relations', value: regression && read.kind === 'children' ? { support: { state: 'supported' }, permission: { state: 'allowed' }, page: page([{ kind: 'children', target: issues[50].handle, title: 'Deferred child' }]) } : { support: { state: 'unsupported', reason: 'Private baseline excludes relation payloads' }, permission: { state: 'unknown', reason: 'Not exercised' }, page: page([]) } };
        else if (read.action === 'metadata') data = { type: 'metadata', value: page([]) };
        else throw new Error('Unknown private fixture request');
        if (hold && read.action === hold.action && (hold.number === undefined || read.handle?.resource.number === hold.number) && (hold.page === undefined || read.page === hold.page)) {
          hold = null;
          pending = Promise.withResolvers();
          await pending.promise;
        }
        return structuredClone({ command: 'forge.issues', result: { owner: command.owner, context, snapshot: { data, fetched_ms: now, freshness: command.request.offline ? { state: 'stale', reason: 'offline', checked_ms: now } : { state: 'fresh', checked_ms: now }, validators: { etag: null, last_modified: null } } } });
      }
    }
    if (name === 'links_open') window.__noliIssueActions.push({ name, args });
    const result = await original(name, args);
    if (name === 'client_open' && args.stream.stream === 'preferences') setTimeout(() => window.__noliPerf.emit({ machine_id: args.machineId, stream_id: result, event: { kind: 'items', items: [{ stream: 'preferences', item: prefs }] } }), 0);
    if (name === 'client_next') {
      for (const envelope of result.envelopes) for (const item of envelope.event.items ?? []) {
        if (item.stream === 'server') item.item.forges = [forge];
        if (item.stream === 'shell' && item.item.type === 'snapshot') for (const project of item.item.projects) project.repository = { key: 'git.fixture.invalid/team/private', remote: 'origin', path: 'team/private', forge: 'gitlab', host: 'git.fixture.invalid', web_url: origin + '/team/private', origin, stable: repository.id };
      }
    }
    return result;
  };
  window.__noliIssueFixtureReport = () => ({ callCount, issueCount: issues.length, discussionEntries: 50, generatedSeed: 7 });
})();
`;
const fixture = `window.__noliIssueRegressionMode = ${regressions};\n` + baseFixture + "\n" + issueFixture;
await Bun.write(join(directory, "fixture.js"), fixture);
const server = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(request) {
  const url = new URL(request.url);
  const path = resolve(build, "." + decodeURIComponent(url.pathname));
  if (path !== build && !path.startsWith(build + sep)) return new Response("Not found", { status: 404 });
  const file = existsSync(path) && !statSync(path).isDirectory() ? path : join(build, "index.html");
  return new Response(Bun.file(file), { headers: { "cache-control": "no-store", ...(extname(file) === ".js" ? { "content-type": "text/javascript" } : {}) } });
} });
const browser = await chromium.launch({ headless: true, args: ["--disable-background-timer-throttling", "--disable-renderer-backgrounding", "--disable-backgrounding-occluded-windows"] });
const errors: string[] = [];
try {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  await context.addInitScript({ content: fixture });
  const page = await context.newPage();
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(`http://127.0.0.1:${server.port}/?replies=20&older=0&seed=7`);
  await page.locator('[data-thread-key="local/thread-long"] .row-hit').click();
  await page.locator('button.tasks-tool:visible').first().click();
  await page.locator(".issue-row").first().waitFor({ timeout: 60_000 });
  await page.waitForFunction("window.__noliIssueSamples.length >= 1", undefined, { timeout: 60_000 });
  if (regressions) {
    const passed: string[] = [];
    const settle = () => page.evaluate(() => { const {promise,resolve}=Promise.withResolvers<void>();requestAnimationFrame(() => requestAnimationFrame(() => resolve()));return promise; });
    const heading = page.locator(".issue-pane h1");
    const waitTitle = (title: string) => page.waitForFunction(value => document.querySelector(".issue-pane h1")?.textContent?.replace(/ #\d+$/, "") === value, title);
    const checkProviderLinks = async () => {
      const before = await page.evaluate("window.__noliIssueActions.length");
      for (const label of ["README.md", "Local file", "Provider context", "Provider resource"]) {
        const anchor = page.locator(".issue-pane .body a").filter({ hasText: label });
        assert.equal(await anchor.getAttribute("href"), null, `${label} must remain inert`);
        await anchor.click();
      }
      assert.equal(await page.locator('.timeline a[href^="noli-"]').count(), 0);
      await settle();
      assert.equal(await page.evaluate("window.__noliIssueActions.length"), before, "provider text dispatched a thread or file action");
      await page.locator(".issue-pane .body a").filter({hasText:"Upstream web"}).click();
      await settle();
      assert.equal(await page.evaluate(index => Reflect.get(window,"__noliIssueActions").slice(index).filter((value:{name:string}) => value.name === "links_open").length,before as number),1,"absolute web link positive control");
    };
    await checkProviderLinks(); passed.push("provider policy through the dock task entry");
    await page.locator('.page-header button').first().click();
    await page.locator('[data-thread-key="local/thread-long"] .row-hit').click();
    await page.locator('.thread .composer-slot .prompt-input').waitFor();
    await page.locator('button.tasks-tool:visible').first().click();
    await heading.waitFor(); await settle(); await checkProviderLinks();
    passed.push("provider policy with unrelated retained conversation");
    const beforeReview = await page.evaluate("window.__noliIssueActions.length");
    await page.getByRole("button", { name: "Open linked review #1", exact: false }).first().click();
    await settle();
    assert.equal(await page.locator("details.ci").getAttribute("open"), null, "foreign review must not enter current-repository CI");
    assert.equal(await page.evaluate(index => Reflect.get(window, "__noliIssueActions").slice(index).filter((value: {name:string}) => value.name === "links_open").length, beforeReview as number), 1);
    passed.push("foreign review opens upstream");
    for (const action of ["row", "search", "page"]) for (const failure of [false, true]) {
      const listPages = page.getByRole("navigation", { name: "Issue pages", exact: true });
      if (!(await listPages.getByRole("button", { name: "Previous" }).isDisabled())) await listPages.getByRole("button", { name: "Previous" }).click();
      await page.waitForFunction(() => document.querySelector(".issue-row .number")?.textContent === "#1");
      await page.locator(".issue-row").first().click(); await waitTitle("Private idle issue 1");
      await page.evaluate("window.__noliIssueControl.arm({action:'detail',number:'51'})");
      await page.getByRole("button", { name: /Deferred child/ }).click();
      await page.waitForFunction("window.__noliIssueControl.held()");
      if (action === "row") await page.locator(".issue-row").nth(1).click();
      else if (action === "search") await page.getByRole("button", { name: "Search issues", exact: true }).click();
      else await listPages.getByRole("button", { name: "Next" }).click();
      const title = action === "row" ? "Private idle issue 2" : action === "page" ? "Private idle issue 51" : "Private idle issue 1";
      await waitTitle(title);
      await page.evaluate(fail => Reflect.get(window, "__noliIssueControl").release(fail), failure);
      await settle(); assert.equal((await heading.textContent())?.replace(/ #\d+$/, ""), title);
      assert.equal(await page.getByRole("alert").filter({ hasText: "Delayed fixture failure" }).count(), 0);
      passed.push(`delayed navigation ${failure ? "error" : "success"} after ${action}`);
    }
    const discussion = page.getByRole("navigation", { name: "Discussion pages", exact: true });
    const next = discussion.getByRole("button", { name: "Next" });
    await page.evaluate("window.__noliIssueControl.arm({action:'timeline',page:2})");
    await next.focus(); await next.press("Enter"); await page.waitForFunction("window.__noliIssueControl.held()");
    assert.equal(await next.evaluate(node => node === document.activeElement), true);
    await page.evaluate("window.__noliIssueControl.release(true)");
    await page.getByRole("button", { name: "Retry discussion" }).waitFor();
    assert.equal(await next.evaluate(node => node === document.activeElement), true);
    await page.getByRole("button", { name: "Retry discussion" }).click();
    await page.waitForFunction(() => document.querySelector('[aria-label="Discussion pages"]')?.textContent?.includes("Page 2"));
    const previous = discussion.getByRole("button", { name: "Previous" });
    await previous.focus(); await previous.press("Space");
    await page.waitForFunction(() => document.querySelector('[aria-label="Discussion pages"]')?.textContent?.includes("Page 1"));
    assert.equal(await previous.evaluate(node => node === document.activeElement), true);
    await previous.press("Tab"); assert.equal(await next.evaluate(node => node === document.activeElement), true);
    passed.push("discussion paging retains focus through delay, error, retry and boundary");
    for (const viewport of [{width:620,height:420},{width:420,height:320}]) {
      await page.setViewportSize(viewport);
      const toggle = page.locator(".sidebar-toggle");
      if (await toggle.count()) await toggle.click();
      const filters = page.locator(".filters details");
      if ((await filters.getAttribute("open")) === null) await filters.locator("summary").click();
      await page.addStyleTag({content:".tasks input,.tasks button,.tasks label,.tasks summary {font-size:18px !important}"});
      for (const input of await page.locator('.filter-options input, .filter-options [role="combobox"]').all()) {
        await input.scrollIntoViewIfNeeded();
        const box = await input.boundingBox();assert.ok(box);
        assert.ok(box.x >= 0 && box.x + box.width <= viewport.width + 1 && box.y >= 0 && box.y + box.height <= viewport.height + 1,"filter field is unreachable");
      }
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1),"horizontal document overflow");
      const screenshot=join(directory,`filters-${viewport.width}.png`);await page.screenshot({path:screenshot});chmodSync(screenshot,0o600);
    }
    passed.push("narrow and short filters remain scroll reachable at enlarged text size");
    const outage = await context.newPage();
    outage.on("pageerror",error => errors.push(error.message));
    await outage.goto(`http://127.0.0.1:${server.port}/?replies=20&older=0&seed=7&issueOffline=1`);
    await outage.locator('[data-thread-key="local/thread-long"] .row-hit').click();
    await outage.locator('button.tasks-tool:visible').first().click();
    await outage.getByRole("alert").filter({hasText:"Private fixture provider unavailable"}).waitFor();
    await outage.getByLabel("More issue views").click();
    await outage.getByRole("button",{name:"Cached / offline view",exact:true}).click();
    await outage.locator(".issue-pane h1").waitFor();
    assert.match(await outage.locator(".tasks .updated").getAttribute("title") ?? "",/Stale.*offline/);
    assert.equal(await outage.evaluate(() => Reflect.get(window,"__noliIssueActions").filter((value:{command?:{request?:{op?:string}}}) => value.command?.request?.op === "diagnostics").length),0,"cold-open actor lookup must not require provider diagnostics");
    assert.equal((await outage.evaluate("window.__noliPerf.unhandled") as string[]).length,0);
    await outage.close();passed.push("cold-open local actor lookup enables stale Cached after online outage");
    const unhandledIpc = await page.evaluate("window.__noliPerf.unhandled") as string[];
    await Bun.write(output,JSON.stringify({mode:"renderer-regressions",build,passed,errors,unhandledIpc,nativeQualification:false},null,2));
    chmodSync(output,0o600);assert.equal(errors.length,0);assert.equal(unhandledIpc.length,0);console.log(JSON.stringify({output,passed}));
  } else {
  const durations: number[] = [];
  for (let index = 0; index < samples + 5; index++) {
    const before = await page.evaluate("window.__noliIssueSamples.length") as number;
    await page.locator(".issue-row").nth((index % 49) + 1).click();
    await page.waitForFunction(count => Reflect.get(window, "__noliIssueSamples").length > count, before, { timeout: 60_000 });
    const sample = await page.evaluate("window.__noliIssueSamples.at(-1)") as { durationMs: number };
    if (!Number.isFinite(sample.durationMs) || sample.durationMs <= 0) throw new Error("No honest issue-pane duration was recorded.");
    if (index >= 5) durations.push(sample.durationMs);
  }
  const sorted = [...durations].sort((a, b) => a - b);
  const report = {
    measuredAt: new Date().toISOString(), build, privateFixtureDirectory: directory, chromium: browser.version(), platform: process.platform, architecture: process.arch,
    mode: "renderer-idle", viewport: { width: 1440, height: 900 }, warmupSelections: 5,
    issuePaneLatencyMs: { samples: durations.length, p50: sorted[Math.ceil(sorted.length * .5) - 1], p95: sorted[Math.ceil(sorted.length * .95) - 1], max: sorted.at(-1), values: durations },
    fixture: await page.evaluate("window.__noliIssueFixtureReport()"), errors, unhandledIpc: await page.evaluate("window.__noliPerf.unhandled"),
    exclusions: ["Native Tauri shell and WKWebView", "Real provider, authentication, server and cache latency", "CI explorer and supported relation payloads", "Watch or fleet background load"],
    measurement: "Production IssuePane effect start through detail, timeline and capability results, sanitized Markdown installation, Svelte tick and two animation frames",
  };
  await Bun.write(output, JSON.stringify(report, null, 2));
  chmodSync(output, 0o600);
  if (errors.length || (report.unhandledIpc as string[]).length) throw new Error(`Renderer fixture errors. Inspect ${output}`);
  console.log(JSON.stringify({ output, issuePaneLatencyMs: report.issuePaneLatencyMs }));
  }
} finally { await browser.close(); server.stop(); }
