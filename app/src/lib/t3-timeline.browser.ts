// noli#338 (spec S4): the desktop work log, live rows and folds read like T3 Code's
// timeline. The real app against the synthetic IPC backend, never a native installation,
// in Chromium (Bun.WebView) and in WebKit (Playwright's, from app/scripts/qualification,
// when installed; NOLI_BROWSER_WEBKIT=1 makes it required). The fixture is the spec's
// (`/tmp/nm-wt/t3-spec-src/noli-shots.ts`), the same four turns T3's own timeline was
// captured with: a finished turn, steered work, a failed run and a live turn. With
// NOLI_TIMELINE_SCREENSHOT_DIR set, Chromium saves the views the spec compares with T3's
// `t3-web-*` captures, in light and dark.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import { createRequire } from "node:module";
import { mkdir } from "node:fs/promises";
import { resolve } from "node:path";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
const webkitRequired = process.env.NOLI_BROWSER_WEBKIT === "1";
const shots = process.env.NOLI_TIMELINE_SCREENSHOT_DIR;
const app = resolve(import.meta.dir, "../..");
const server = await createServer({ configFile: resolve(app, "vite.config.ts"), server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
await server.listen();
const address = server.httpServer!.address();
if (!address || typeof address === "string") throw new Error("Missing browser fixture address");
const origin = `http://127.0.0.1:${address.port}`;

const T = Date.UTC(2026, 9, 22, 9, 0);
const item = (id: string, turn: string, body: unknown, seconds: number, effort?: string) => ({ id, body, created_ms: T + seconds * 1000, binding_id: "binding-spec", on_path: true, entry_id: id, turn_id: turn, ...(effort ? { effort } : {}) });
const tool = (call_id: string, name: string, args: unknown, intent: string | null, text: string | null, is_error = false) => ({ type: "tool_call", call_id, name, arguments: args, ...(intent ? { intent } : {}), result: text === null ? null : { text, is_error } });
const assistant = (blocks: unknown[], model: string | null = null) => ({ kind: "assistant", aborted: false, error: null, model, blocks });
const prompt = (text: string, delivery = "prompt") => ({ kind: "prompt", text, state: "sent", delivery });
const final = "Fixed the flaky login test.\n\n- The test waited on a fixed `200ms` timer; it now awaits the session cookie.\n- `docs/testing.md` describes the new helper.\n\n```ts\nawait waitForCookie(page, \"session\");\n```";
const items = [
  // Turn A: a finished turn with reads, a search, a failed and two passing commands, an edit of two files and a final answer.
  item("a-prompt", "turn-a", prompt("Fix the flaky login test and update the testing docs."), 0),
  item("a-1", "turn-a", assistant([{ type: "thinking", text: "**Locating the test**\n\nThe login test is in e2e/login.spec.ts. I should read it and the helper first." }, { type: "text", text: "I'll read the test and its helpers first." }, tool("a-read1", "read", { path: "e2e/login.spec.ts" }, null, "…"), tool("a-read2", "read", { path: "e2e/helpers/session.ts" }, null, "…"), tool("a-read3", "read", { path: "docs/testing.md" }, null, "…")]), 4, "high"),
  item("a-2", "turn-a", assistant([tool("a-grep", "grep", { pattern: "setTimeout\\(", path: "e2e" }, "Searching for fixed timers", "e2e/login.spec.ts:42"), tool("a-bash1", "bash", { command: "bun test e2e/login.spec.ts --repeat 20" }, "Reproducing the flake", "3 fail / 20\nexit code 1", true)]), 30, "high"),
  item("a-3", "turn-a", assistant([{ type: "thinking", text: "The failure is a race on the cookie. Replace the timer with a wait." }, tool("a-edit", "edit", { perFileDiffPreview: [{ path: "e2e/login.spec.ts", diff: "@@ -40,3 +40,3 @@\n-  await page.waitForTimeout(200);\n+  await waitForCookie(page, \"session\");" }, { path: "docs/testing.md", diff: "@@ -12 +12,2 @@\n-Use fixed waits.\n+Use waitForCookie for session state.\n+Never use fixed timers." }] }, "Replacing the fixed timer", "Applied")]), 70, "high"),
  item("a-4", "turn-a", assistant([tool("a-bash2", "bash", { command: "bun test e2e/login.spec.ts --repeat 50" }, "Running the test 50 times", "50 pass"), tool("a-bash3", "bash", { command: "git diff --stat" }, null, " 2 files changed")]), 140, "high"),
  item("a-5", "turn-a", assistant([{ type: "text", text: final }], "anthropic/claude-sonnet-4"), 190),
  item("a-end", "turn-a", { kind: "turn_ended", end: "completed", error: null, retryable: false }, 191),
  // Turn B: messages sent while the agent works (native user_message records).
  item("b-prompt", "turn-b", { kind: "user_message", text: "Now run the whole suite." }, 300),
  item("b-1", "turn-b", assistant([tool("b-bash1", "bash", { command: "bun test" }, "Running the whole suite", null)]), 304),
  item("b-steer", "turn-b", { kind: "user_message", text: "Skip the e2e tests, they need a browser." }, 330),
  item("b-2", "turn-b", assistant([{ type: "thinking", text: "Rerun without e2e." }, tool("b-bash2", "bash", { command: "bun test --exclude e2e" }, "Running the unit tests", "412 pass")]), 334),
  item("b-3", "turn-b", assistant([{ type: "text", text: "All 412 unit tests pass with e2e excluded." }], "anthropic/claude-sonnet-4"), 380),
  item("b-end", "turn-b", { kind: "turn_ended", end: "completed", error: null, retryable: false }, 381),
  // Turn C: a failed run.
  item("c-prompt", "turn-c", prompt("Deploy the branch to staging."), 500),
  item("c-1", "turn-c", assistant([tool("c-bash", "bash", { command: "./deploy.sh staging" }, "Deploying to staging", "error: permission denied (publickey)\nexit code 255", true)]), 505),
  item("c-end", "turn-c", { kind: "turn_ended", end: "failed", error: "The provider returned 529: overloaded. Try again in a minute.", retryable: true }, 520),
  // Turn D: sub-agents, an answered approval, compaction, a pending approval and live thinking.
  item("d-prompt", "turn-d", prompt("Get two reviewers on the branch, then push it."), 600),
  item("d-1", "turn-d", assistant([{ type: "thinking", text: "Launch two reviewers in parallel." }, tool("d-task", "task", { agent: "reviewer", tasks: [{ id: "agent-a" }, { id: "agent-b" }] }, "Starting two reviewers", "Started 2 agents")]), 606, "medium"),
  item("d-answer", "turn-d", { kind: "input", request_id: "d-q1", title: "Allow running git push --force-with-lease?", state: "answered", answer: "Allow once", prompt: { kind: "confirm", message: "Allow running git push --force-with-lease?" } }, 700),
  item("d-compact", "turn-d", { kind: "compaction", tokens_before: 182000, summary: "Reviewed login flake fix; two reviewers launched." }, 720),
  item("d-live", "turn-d", { kind: "input", request_id: "d-q2", title: "Push the branch now?", state: "live", answer: null, prompt: { kind: "confirm", message: "Push the branch now?" } }, 760),
  item("d-2", "turn-d", assistant([{ type: "thinking", text: "Waiting for the push decision while the reviewers finish." }]), 770, "medium"),
];
const agent = (id: string, name: string, task: string, status: string, createdAt: number, duration: number) => ({ id, agent: name, kind: "sub", status, task, description: task, cost: 0, tokens: 0, duration_ms: duration, tool_count: 9, created_at: createdAt, parent_id: "main" });
const agents = [agent("agent-a", "reviewer", "Review the test change", "completed", T + 607_000, 84_000), agent("agent-b", "reviewer", "Review the docs change", "failed", T + 607_000, 51_000)];
// A finished turn whose work ends in a failed command: its one group carries T3's ✕.
const failing = [
  item("f-prompt", "turn-f", prompt("Ship it."), 0),
  item("f-1", "turn-f", assistant([tool("f-status", "bash", { command: "git status --short" }, null, ""), tool("f-push", "bash", { command: "git push" }, "Pushing the branch", "rejected\nexit code 1", true)]), 5),
  item("f-2", "turn-f", assistant([{ type: "text", text: "The push was rejected; the branch is behind its remote." }], "anthropic/claude-sonnet-4"), 9),
  item("f-end", "turn-f", { kind: "turn_ended", end: "completed", error: null, retryable: false }, 10),
];
const fixture = `window.__NOLI_FIXTURE__ = ${JSON.stringify({ agents, threads: { "thread-spec": { title: "Fix the flaky login test", items }, "thread-fail": { title: "Ship it", items: failing } } })};\n`
  + await Bun.file(resolve(app, "scripts/background-profile/ipc.js")).text();

/** Navigation, page scripts, pointer hover and screenshots, whichever browser runs them. */
interface Browser { load(query: string): Promise<void>; run<T>(body: string): Promise<T>; hover(x: number, y: number): Promise<void>; scheme(value: "light" | "dark"): Promise<void>; shot(path: string): Promise<void>; close(): void }
const helpers = `
  const frame = () => { const next = Promise.withResolvers(); requestAnimationFrame(next.resolve); return next.promise; };
  const frames = async n => { for (let i = 0; i < n; i++) await frame(); };
  const ready = async (selector, ms = 60000) => { for (const until = performance.now() + ms; performance.now() < until;) { if (document.querySelector(selector)) return; await frame(); } throw new Error('Missing ' + selector); };
`;

let chrome: Bun.WebView | null = null;
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  chrome = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1000 });
  await chrome.navigate("about:blank");
  await chrome.cdp("Page.addScriptToEvaluateOnNewDocument", { source: fixture });
} catch (error) {
  if (required) { await server.close(); throw error; }
  console.warn(`Skipping Chromium T3 timeline tests: ${String(error)}`);
  chrome = null;
}
const chromium: Browser | null = chrome && {
  async load(query) { await chrome!.navigate(`${origin}/?${query}`); },
  run: <T>(body: string) => chrome!.evaluate<T>(`(async () => { ${helpers} ${body} })()`),
  async hover(x, y) { await chrome!.cdp("Input.dispatchMouseEvent", { type: "mouseMoved", x, y }); },
  async scheme(value) { await chrome!.cdp("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value }] }); },
  async shot(path) { const png = await chrome!.cdp("Page.captureScreenshot", { format: "png" }) as { data: string }; await Bun.write(path, Buffer.from(png.data, "base64")); },
  close() { chrome!.close(); },
};

// Playwright is the qualification package's dependency, not the app's, and may
// not be installed: it is resolved there at run time, so its types are local.
interface PlaywrightPage { goto(url: string): Promise<unknown>; evaluate<T>(expression: string): Promise<T>; mouse: { move(x: number, y: number): Promise<void> }; emulateMedia(options: { colorScheme: "light" | "dark" }): Promise<void>; screenshot(options: { path: string }): Promise<unknown> }
interface PlaywrightBrowser { newContext(options: { viewport: { width: number; height: number } }): Promise<{ addInitScript(script: { content: string }): Promise<void>; newPage(): Promise<PlaywrightPage> }>; close(): Promise<void> }
let webkitBrowser: PlaywrightBrowser | null = null;
try {
  const playwright = createRequire(resolve(app, "scripts/qualification/package.json"))("playwright") as { webkit: { launch(): Promise<PlaywrightBrowser> } };
  webkitBrowser = await playwright.webkit.launch();
} catch (error) {
  if (webkitRequired) { chromium?.close(); await server.close(); throw error; }
  console.warn(`Skipping WebKit T3 timeline tests (install app/scripts/qualification and its WebKit): ${String(error)}`);
}
const context = await webkitBrowser?.newContext({ viewport: { width: 1440, height: 1000 } });
await context?.addInitScript({ content: fixture });
const page = await context?.newPage();
const webkit: Browser | null = page ? {
  async load(query) { await page.goto(`${origin}/?${query}`); },
  run: <T>(body: string) => page.evaluate<T>(`(async () => { ${helpers} ${body} })()`),
  async hover(x, y) { await page.mouse.move(x, y); },
  async scheme(value) { await page.emulateMedia({ colorScheme: value }); },
  async shot(path) { await page.screenshot({ path }); },
  close() { void webkitBrowser!.close(); },
} : null;
afterAll(async () => { chromium?.close(); webkit?.close(); await server.close(); });

async function open(browser: Browser, thread: string) {
  await browser.scheme("light");
  await browser.load("replies=0&older=0&backgroundThreads=0&seed=7");
  // Waits for this thread's own rows: the previous page's can still be on screen for a frame.
  const first = JSON.stringify(thread === "thread-fail" ? "Ship it." : "Fix the flaky login test and update");
  await browser.run(`await ready('[data-thread-key="local/${thread}"] .row-hit'); document.querySelector('[data-thread-key="local/${thread}"] .row-hit').click();
    for (const until = performance.now() + 60000; !document.querySelector('.thread .scroll')?.textContent.includes(${first}) || !document.querySelector('.thread .turn-fold');) { if (performance.now() > until) throw new Error('Thread ${thread} did not open'); await frame(); }
    await frames(30); document.querySelector('.thread .scroll').scrollTop = 0; await frames(10);`);
}
/** Saves a tall window in light and dark, Chromium only (the T3 references are Chromium's), scrolled to the top or, live, to the end. */
async function capture(browser: Browser, name: string, end = false) {
  if (!shots || browser !== chromium) return;
  await mkdir(shots, { recursive: true });
  await chrome!.cdp("Emulation.setDeviceMetricsOverride", { width: 1440, height: 2400, deviceScaleFactor: 1, mobile: false });
  for (const value of ["light", "dark"] as const) {
    await browser.scheme(value);
    await browser.run(`await frames(12); const s = document.querySelector('.thread .scroll'); s.scrollTop = ${end ? "s.scrollHeight" : "0"}; await frames(12);`);
    await browser.shot(`${shots}/noli-${name}-${value}.png`);
  }
  await chrome!.cdp("Emulation.clearDeviceMetricsOverride", {});
  await browser.scheme("light");
}
/** Plays the spec's live turn: the session runs, a thought streams, and optionally a command starts. */
const goLive = (withTool: boolean) => `
  const b = __noliPerf.backend; let id = null;
  for (const [key, s] of b.streams) if (s.request.stream === "thread" && s.request.thread_id === "thread-spec") id = key;
  const live = event => b.emitItems(id, [{ stream: "thread", item: { type: "live", event } }]);
  live({ event: "session", session: { activity: "running", model: { id: "anthropic/claude-sonnet-4", name: "Claude Sonnet 4" }, thinking: "medium", context: { percent: 40, tokens: 80000, window: 200000 } } });
  live({ event: "stream_started", message_id: "live-1", role: "assistant" });
  live({ event: "stream_delta", message_id: "live-1", block: 0, kind: "thinking", text: "**Checking the reviewers' findings**\\n\\nThe docs reviewer failed; I should rerun it." });
  await frames(10);
  ${withTool ? `live({ event: "tool_started", tool: { call_id: "live-tool", name: "bash", arguments: { command: "bun test e2e/login.spec.ts" }, intent: "Running the login test", output: "" } });` : ""}
  await frames(30);
  const s = document.querySelector('.thread .scroll'); s.scrollTop = s.scrollHeight; await frames(20);
`;

for (const [name, browser] of [["Chromium", chromium], ["WebKit", webkit]] as const) {
  test.skipIf(!browser)(`a closed fold is one T3 row over a rule, with its start time on hover, in ${name}`, async () => {
    await open(browser!, "thread-spec");
    await capture(browser!, "collapsed");
    const fold = await browser!.run<{ label: string; rule: string; ruleWidth: string; chevron: number; time: string; expected: string; opacity: string; box: { x: number; y: number } }>(`
      const row = document.querySelector('.fold-row'); const button = row.querySelector('.turn-fold'); const time = row.querySelector('.fold-time');
      const style = getComputedStyle(row); const box = button.getBoundingClientRect();
      return { label: button.querySelector('.fold-label').textContent, rule: style.borderBottomStyle, ruleWidth: style.borderBottomWidth, chevron: button.querySelectorAll('.fold-chevron svg').length, time: time.textContent, expected: new Date(${T}).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" }), opacity: getComputedStyle(time).opacity, box: { x: box.x + box.width / 2, y: box.y + box.height / 2 } };`);
    // T3's label, no counts; a full-width rule; the time hidden until the row is hovered.
    expect(fold.label).toMatch(/^Worked for (?:\d+m )?\d+s$/);
    expect(fold.label).not.toMatch(/tool|failed/);
    expect({ rule: fold.rule, width: fold.ruleWidth, chevron: fold.chevron, time: fold.time }).toEqual({ rule: "solid", width: "1px", chevron: 1, time: fold.expected });
    expect(fold.opacity).toBe("0");
    await browser!.hover(fold.box.x, fold.box.y);
    expect(await browser!.run<string>(`for (const until = performance.now() + 2000; performance.now() < until && getComputedStyle(document.querySelector('.fold-row .fold-time')).opacity !== '1';) await frame(); return getComputedStyle(document.querySelector('.fold-row .fold-time')).opacity;`)).toBe("1");
  }, 180000);

  test.skipIf(!browser)(`the first turn's work reads as T3's summary, one row per group while closed, in ${name}`, async () => {
    await open(browser!, "thread-spec");
    await browser!.run(`document.querySelector('.turn-fold[aria-expanded="false"]').click(); await ready('[data-work-group]'); await frames(10);`);
    const log = await browser!.run<{ headers: string[]; failedMarks: number; entryRows: number; groupRows: number[]; doneMarks: number; mono: number }>(`
      const groups = [...document.querySelectorAll('[data-work-group]')];
      return {
        headers: groups.map(group => group.querySelector(':scope .activity-head .text').textContent),
        failedMarks: groups.filter(group => group.textContent.includes('Ran 3 commands')).flatMap(group => [...group.querySelectorAll(':scope > .work-row > .activity-head [data-status="failed"]')]).length,
        entryRows: groups.reduce((sum, group) => sum + group.querySelectorAll('[data-activity-id]').length, 0),
        groupRows: groups.map(group => group.querySelectorAll('.activity-head').length),
        doneMarks: document.querySelectorAll('.thread .activity-head [data-status="done"]').length,
        mono: document.querySelectorAll('.thread .activity-head .mono, .thread .activity-head .summary').length,
      };`);
    // Commands and edits outrank reads and searches; the group's latest command passed, so no ✕.
    expect(log.headers).toContain("Ran 3 commands, changed 2 files, and performed 4 other actions");
    expect(log.failedMarks).toBe(0);
    // Closed, each group is its header alone; no row shows a done mark or a mono argument.
    expect(log.entryRows).toBe(0);
    expect(log.groupRows.every(count => count === 1)).toBe(true);
    expect(log.doneMarks).toBe(0);
    expect(log.mono).toBe(0);
    await capture(browser!, "worked-for-open");
    // Opened, the group lists its nine entries in order.
    await browser!.run(`[...document.querySelectorAll('[data-work-group]')].find(group => group.textContent.includes('Ran 3 commands')).querySelector('.activity-head').click(); await ready('[data-work-group] [data-activity-id]'); await frames(10);`);
    expect(await browser!.run<string[]>(`return [...[...document.querySelectorAll('[data-work-group]')].find(group => group.textContent.includes('Ran 3 commands')).querySelectorAll('[data-activity-id]')].map(el => el.dataset.activityId);`))
      .toEqual(["tool:a-read1", "tool:a-read2", "tool:a-read3", "tool:a-grep", "tool:a-bash1", "a-3:0", "tool:a-edit", "tool:a-bash2", "tool:a-bash3"]);
    // Strict T3 rows (owner decision): the row names the command; the agent's intent heads its open body.
    const failed = await browser!.run<{ label: string; name: string; intent: string; failed: number; time: string; expected: string; groupTime: string; groupExpected: string }>(`
      const clock = ms => new Date(ms).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
      const entry = document.querySelector('[data-activity-id="tool:a-bash1"]'); const head = entry.querySelector('.work-row > .activity-head');
      const group = entry.closest('[data-work-group]').querySelector(':scope > .work-row > .activity-head');
      const label = head.querySelector('.text').textContent, failed = head.querySelectorAll(':scope > [data-status="failed"]').length;
      const time = head.querySelector(':scope > time.activity-time')?.textContent ?? '', groupTime = group.querySelector(':scope > time.activity-time')?.textContent ?? '';
      head.click(); await frames(6);
      return { label, failed, name: head.getAttribute('aria-label'), time, expected: clock(${T} + 30000), groupTime, groupExpected: clock(${T} + 4000), intent: entry.querySelector('.tool-body .intent')?.textContent ?? '' };`);
    expect({ label: failed.label, failed: failed.failed }).toEqual({ label: "bun test e2e/login.spec.ts --repeat 20", failed: 1 });
    expect(failed.intent).toMatch(/reproduc\w* the flake/i);
    // The accessible name keeps the visible label and adds the attention state.
    expect(failed.name).toMatch(/^bun test e2e\/login\.spec\.ts --repeat 20\b.*\bfailed$/i);
    // Each work row carries its record's time, shown on hover.
    expect({ time: failed.time, group: failed.groupTime }).toEqual({ time: failed.expected, group: failed.groupExpected });
    await browser!.run(`document.querySelector('[data-activity-id="tool:a-bash1"] .work-row > .activity-head').click(); for (const b of document.querySelectorAll('.turn-fold[aria-expanded="false"]')) b.click(); await frames(10); for (const h of document.querySelectorAll('[data-work-group] > .work-row:not(.open) > .activity-head')) h.click(); await frames(20); document.querySelector('.thread .scroll').scrollTop = 0;`);
    await capture(browser!, "expanded");
  }, 180000);

  test.skipIf(!browser)(`find reaches a command inside a closed group of a folded turn and reveals its entry, in ${name}`, async () => {
    await open(browser!, "thread-spec");
    const found = await browser!.run<{ count: string; mounted: boolean; inList: boolean; inView: boolean }>(`
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', metaKey: true, ctrlKey: true, bubbles: true })); await ready('.find-bar input');
      const input = document.querySelector('.find-bar input'); input.value = 'git diff --stat'; input.dispatchEvent(new Event('input', { bubbles: true }));
      for (const until = performance.now() + 5000; performance.now() < until && !document.querySelector('[data-activity-id="tool:a-bash3"]');) await frame();
      await frames(20);
      const entry = document.querySelector('[data-activity-id="tool:a-bash3"]');
      const list = entry?.closest('.work-list'), scroll = document.querySelector('.thread .scroll');
      const box = entry?.getBoundingClientRect(), listBox = list?.getBoundingClientRect(), view = scroll.getBoundingClientRect();
      return { count: document.querySelector('.find-count').textContent, mounted: !!entry,
        inList: !!box && box.top >= listBox.top - 1 && box.bottom <= listBox.bottom + 1,
        inView: !!box && box.top >= view.top && box.bottom <= view.bottom };`);
    expect(found.count).not.toBe("No matches");
    expect({ mounted: found.mounted, inList: found.inList, inView: found.inView }).toEqual({ mounted: true, inList: true, inView: true });
  }, 180000);

  test.skipIf(!browser)(`a group whose latest tool failed carries the ✕ and says so, in ${name}`, async () => {
    await open(browser!, "thread-fail");
    await browser!.run(`document.querySelector('.turn-fold[aria-expanded="false"]').click(); await ready('[data-work-group]'); await frames(10);`);
    const group = await browser!.run<{ text: string; label: string; failed: number }>(`
      const head = document.querySelector('[data-work-group] > .work-row > .activity-head');
      return { text: head.querySelector('.text').textContent, label: head.getAttribute('aria-label'), failed: head.querySelectorAll(':scope > [data-status="failed"]').length };`);
    expect(group).toEqual({ text: "Ran 2 commands", label: "Ran 2 commands, a tool call failed", failed: 1 });
  }, 180000);

  test.skipIf(!browser)(`a live turn shows Working for after its prompt and one shimmering live row under its thought, in ${name}`, async () => {
    await open(browser!, "thread-spec");
    await browser!.run(goLive(true));
    const live = await browser!.run<{ working: string[]; afterPrompt: boolean; liveRows: number; label: string; thought: string; shimmer: number; boxed: number; spinner: number }>(`
      const working = [...document.querySelectorAll('.working-row')];
      const slot = working[0]?.closest('.row-slot');
      const liveRows = [...document.querySelectorAll('[data-work-kind="live"]')];
      return {
        working: working.map(row => row.textContent.trim()),
        afterPrompt: !!slot && slot.textContent.includes('Get two reviewers on the branch'),
        liveRows: liveRows.length,
        label: liveRows[0]?.querySelector('.work-row > .activity-head .text')?.textContent ?? '',
        thought: liveRows[0]?.querySelector('.thought-line .thought')?.textContent ?? '',
        shimmer: document.querySelectorAll('.thread .shimmer').length,
        boxed: document.querySelectorAll('.timeline-live.ongoing, .ongoing').length,
        spinner: liveRows[0]?.querySelectorAll('.work-row > .activity-head [data-status="running"] .spinner').length ?? 0,
      };`);
    expect(live.working.length).toBe(1);
    // The fixture's turn opened days ago, so the timer reads in hours, and
    // formatDuration omits zero parts: "136h 27m" when the seconds are 0.
    expect(live.working[0]).toMatch(/^Working for \d+[hms](?: \d+[ms])*$/);
    expect(live.afterPrompt).toBe(true);
    expect({ liveRows: live.liveRows, label: live.label, thought: live.thought, shimmer: live.shimmer, boxed: live.boxed, spinner: live.spinner })
      .toEqual({ liveRows: 1, label: "Running bun", thought: "Checking the reviewers' findings", shimmer: 1, boxed: 0, spinner: 1 });
    // The timer ticks from the shared clock.
    expect(await browser!.run<boolean>(`const first = document.querySelector('.working-row').textContent; for (const until = performance.now() + 3000; performance.now() < until && document.querySelector('.working-row').textContent === first;) await frame(); return document.querySelector('.working-row').textContent !== first;`)).toBe(true);
    await capture(browser!, "live-running", true);
  }, 180000);

  test.skipIf(!browser)(`with nothing running, the live turn ends in a shimmering Thinking row, in ${name}`, async () => {
    await open(browser!, "thread-spec");
    await browser!.run(goLive(false));
    const thinking = await browser!.run<{ rows: string[]; shimmer: number; working: number; live: number }>(`
      return { rows: [...document.querySelectorAll('.thinking-row .work-row .text')].map(el => el.textContent), shimmer: document.querySelectorAll('.thinking-row .shimmer').length, working: document.querySelectorAll('.working-row').length, live: document.querySelectorAll('[data-work-kind="live"]').length };`);
    expect(thinking).toEqual({ rows: ["Thinking"], shimmer: 1, working: 1, live: 0 });
    await capture(browser!, "live-thinking", true);
  }, 180000);
}
