// Turn folding in the real app against the synthetic IPC backend. The
// steers thread (#337) also runs in WebKit: Playwright's, from
// app/scripts/qualification, when installed (`bun install --cwd
// app/scripts/qualification && bunx --cwd app/scripts/qualification
// playwright install webkit`). NOLI_BROWSER_WEBKIT=1 makes that run required.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import { mkdir } from "node:fs/promises";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
const webkitRequired = process.env.NOLI_BROWSER_WEBKIT === "1";
const app = resolve(process.env.NOLI_TURN_APP ?? resolve(import.meta.dir, "../.."));
if (process.env.NOLI_TURN_APP) process.chdir(app);
let fixture = await Bun.file(resolve(app, "scripts/background-profile/ipc.js")).text();
const items: unknown[] = [];
let sequence = 0;
function add(turn: number, body: unknown, seconds: number) {
  items.push({ id: `turn-fixture-${++sequence}`, binding_id: "binding-long", on_path: true, turn_id: `turn-${turn}`, entry_id: `entry-${sequence}`, created_ms: 1700000000000 + turn * 100000 + seconds * 1000, body });
}
const assistant = (text: string) => ({ kind: "assistant", model: "fixture/model", aborted: false, error: null, blocks: [{ type: "text", text }] });
for (let turn = 1; turn <= 12; turn++) {
  add(turn, { kind: "user_message", text: turn === 12 ? "Long prompt line.\n\n".repeat(40) + "prompt-hidden-needle" : `Prompt ${turn}` }, 0);
  add(turn, assistant(`Intermediate investigation ${turn}. fold-hidden-needle-${turn}`), 1);
  add(turn, { kind: "assistant", model: null, aborted: false, blocks: [{ type: "tool_call", name: "edit", call_id: `edit-${turn}`, intent: "Editing fixture files", arguments: { perFileDiffPreview: [{ path: `src/file-${turn}.ts`, diff: "@@ -1 +1 @@\n-old value\n+new value" }, { path: `src/second-${turn}.ts`, diff: "@@ -1 +1 @@\n-before\n+after" }] }, result: { is_error: false, text: "Applied" } }] }, 4);
  if (turn === 10) add(turn, { ...assistant("Cut-off reply text"), aborted: true }, 8);
  if (turn === 11) add(turn, { kind: "input", request_id: "outstanding", title: "Outstanding input remains visible", state: "live", answer: null, prompt: { kind: "confirm", message: "A decision belongs in the dock" } }, 9);
  // An agent-heavy finished turn (#330): a failed tool, an advisory, coordination with its delivery receipt and an internal note all fold.
  if (turn === 12) {
    add(turn, { kind: "assistant", model: null, aborted: false, error: null, blocks: [{ type: "tool_call", name: "read", call_id: "read-12", arguments: { path: "src/agent-heavy-missing.ts" }, result: { is_error: true, text: "ENOENT" } }] }, 5);
    add(turn, { kind: "marker", text: '<advisory severity="warning">agent-heavy-advisory</advisory>' }, 6);
    add(turn, { kind: "assistant", model: null, aborted: false, error: null, blocks: [{ type: "tool_call", name: "write", call_id: "send-12", arguments: { path: "agent://Reviewer", content: "agent-heavy-outgoing" }, result: { is_error: false, text: "Failed: Reviewer is not running." } }] }, 7);
    add(turn, { kind: "user_message", text: "<irc>\nIncoming IRC message from agent `Reviewer`:\n\nagent-heavy-incoming\n\nIf response expected, reply via `write` (`path: \"agent://Reviewer\"`, `content: \"…\"`); may finish current step first. No one replies on your behalf.\n</irc>" }, 8);
    add(turn, { kind: "assistant", model: null, aborted: false, error: null, blocks: [{ type: "tool_call", name: "context_notes", call_id: "note-12", arguments: { text: "agent-heavy-note" }, result: { is_error: false, text: "Context notes saved." } }] }, 9);
  }
  add(turn, assistant(`Final answer ${turn} stays visible.`), 22);
  add(turn, { kind: "turn_ended", end: turn === 11 ? "failed" : "completed", error: turn === 11 ? "Visible provider failure" : null, retryable: false }, turn === 9 ? 1853 : 23);
}
fixture = fixture.replace("for (let i = 1; i <= totalPairs; i++) allItems.push(...replyPair(i));", `allItems.push(...${JSON.stringify(items)});`);
// One run with a steer, a steer sent from Noli and a follow-up taken mid-run (#337): each ends a turn, whose reply stays visible.
const steers: unknown[] = [];
function said(seconds: number, body: unknown, turn = "turn-steers") {
  steers.push({ id: `steers-${steers.length + 1}`, binding_id: "binding-steers", on_path: true, turn_id: turn, entry_id: `steers-entry-${steers.length + 1}`, created_ms: 1700005000000 + seconds * 1000, body });
}
const working = (text: string, call: string) => ({ kind: "assistant", model: null, aborted: false, error: null, blocks: [{ type: "text", text }, { type: "tool_call", name: "read", call_id: call, arguments: { path: `src/${call}.ts` }, result: { is_error: false, text: "contents" } }] });
const sent = (text: string, delivery: "steer" | "follow_up") => ({ kind: "prompt", text, images: [], delivery, state: "sent", error: null });
said(0, { kind: "user_message", text: "Fix the parser" });
said(1, working("Looking around. steers-hidden-1", "s1"));
said(5, assistant("Reply one: the bug is in parser.ts."));
said(6, { kind: "user_message", text: "Also add a test" });
// A steer's reply comes before its first tool call, so it stays visible (#191).
said(8, working("Writing it. steer-reply-2", "s2"));
said(10, assistant("Reply two: the test is added."));
said(11, sent("Run the suite too", "steer"), "turn-steer-3");
said(12, working("Running it. steer-reply-3", "s3"));
said(20, assistant("Reply three: the suite is green."));
said(21, sent("Update the docs", "follow_up"), "turn-follow-4");
said(22, working("Editing. steers-hidden-4", "s4"));
said(25, assistant("Reply four: the docs are updated."));
said(26, { kind: "turn_ended", end: "completed", error: null, retryable: false });
// Mid-turn answers (#191): each steer's reply is followed by more work; a steer ends the first run with no final answer,
// a final answer ends the second and the third is still running. Every reply stays visible under its steer.
const midTurn: unknown[] = [];
function mid(seconds: number, body: unknown) {
  midTurn.push({ id: `mid-${midTurn.length + 1}`, binding_id: "binding-mid", on_path: true, turn_id: "turn-mid", entry_id: `mid-entry-${midTurn.length + 1}`, created_ms: 1700006000000 + seconds * 1000, body });
}
const tool = (call: string) => ({ kind: "assistant", model: null, aborted: false, error: null, blocks: [{ type: "tool_call", name: "read", call_id: call, arguments: { path: `src/${call}.ts` }, result: { is_error: false, text: "contents" } }] });
mid(0, { kind: "user_message", text: "Fix the lexer" });
mid(1, working("Looking. mid-hidden-1", "m1"));
mid(2, { kind: "user_message", text: "Which file is it in?" });
mid(3, working("mid-reply-1: it is in lexer.ts.", "m2"));
mid(4, working("Reading on. mid-hidden-2", "m3"));
mid(5, sent("Is the parser affected?", "steer"));
mid(6, working("mid-reply-2: the parser is fine.", "m4"));
mid(7, tool("m5"));
mid(9, assistant("mid-final-2: the lexer is fixed."));
mid(10, { kind: "user_message", text: "Docs too?" });
mid(11, working("mid-reply-3: checking the docs.", "m6"));
mid(12, tool("m7"));
fixture = `window.__NOLI_FIXTURE__ = ${JSON.stringify({ threads: { "thread-steers": { title: "Steers fixture", items: steers }, "thread-mid-turn": { title: "Mid-turn fixture", items: midTurn } } })};\n${fixture}`;
const probe = String.raw`(() => {
  window.__turnFrames = 0;
  const frame = requestAnimationFrame.bind(window);
  window.requestAnimationFrame = cb => { if (new Error().stack.includes('ThreadView.svelte') || new Error().stack.includes('ConversationRows.svelte')) window.__turnFrames++; return frame(cb); };
  window.__turnWait = async (selector) => { for (let i = 0; i < 400; i++) { if (document.querySelector(selector)) return; const next = Promise.withResolvers(); setTimeout(next.resolve, 20); await next.promise; } throw new Error('Missing fixture selector ' + selector); };
  window.__turnSettle = () => { const next = Promise.withResolvers(); setTimeout(next.resolve, 350); return next.promise; };
  window.__copiedPrompt = null;
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async text => { window.__copiedPrompt = text; } } });
})();`;
const server = await createServer({ configFile: resolve(app, "vite.config.ts"), server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
await server.listen();
const address = server.httpServer!.address();
if (!address || typeof address === "string") throw new Error("Missing browser fixture address");
const origin = `http://127.0.0.1:${address.port}`;
let view: Bun.WebView | null = null;
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1000 });
}
catch (error) { if (required) { await server.close(); throw error; } }
// Playwright is the qualification package's dependency, not the app's, and may
// not be installed: it is resolved there at run time, so its types are local.
interface PlaywrightPage { goto(url: string): Promise<unknown>; evaluate<T>(expression: string): Promise<T> }
interface PlaywrightBrowser { newContext(options: { viewport: { width: number; height: number } }): Promise<{ addInitScript(script: { content: string }): Promise<void>; newPage(): Promise<PlaywrightPage> }>; close(): Promise<void> }
let webkit: PlaywrightBrowser | null = null;
try {
  const playwright = createRequire(resolve(app, "scripts/qualification/package.json"))("playwright") as { webkit: { launch(): Promise<PlaywrightBrowser> } };
  webkit = await playwright.webkit.launch();
} catch (error) {
  if (webkitRequired) { view?.close(); await server.close(); throw error; }
  console.warn(`Skipping the WebKit turn folding test (install app/scripts/qualification and its WebKit): ${String(error)}`);
}
const context = await webkit?.newContext({ viewport: { width: 1440, height: 1000 } });
await context?.addInitScript({ content: fixture + probe });
const page = await context?.newPage();
afterAll(async () => { view?.close(); await webkit?.close(); await server.close(); });
const browserTest = test.skipIf(!view);
if (view) { await view.navigate("about:blank"); await view.cdp("Page.addScriptToEvaluateOnNewDocument", { source: fixture + probe }); }
const evaluate = <T>(source: string) => view!.evaluate<T>(`(async () => { ${source} })()`);
async function open() {
  await view!.navigate(`${origin}/?replies=12&older=0&backgroundThreads=1&seed=7`);
  await evaluate(`await __turnWait('[data-thread-key="local/thread-long"] .row-hit'); document.querySelector('[data-thread-key="local/thread-long"] .row-hit').click(); await __turnWait('.thread .row-slot'); await __turnSettle();`);
}
async function screenshot(name: string) {
  const directory = process.env.NOLI_BROWSER_SCREENSHOT_DIR;
  if (!directory) return;
  await mkdir(directory, { recursive: true });
  const image = await view!.cdp("Page.captureScreenshot", { format: "png" }) as { data: string };
  await Bun.write(resolve(directory, `${name}.png`), Buffer.from(image.data, "base64"));
}
browserTest("completed turns fold, unfold, preserve virtualization state, and show turn-local read-only diffs", async () => {
  await open();
  if (process.env.NOLI_TURN_BASELINE === "1") { await screenshot("before"); return; }
  expect(await evaluate<string>(`return [...document.querySelectorAll('.turn-fold')].at(-1).textContent;`)).toContain("Worked for 23s");
  expect(await evaluate<boolean>(`return document.querySelector('.thread .timeline').textContent.includes('Final answer 12 stays visible.');`)).toBe(true);
  expect(await evaluate<boolean>(`return document.querySelector('.thread .timeline').textContent.includes('fold-hidden-needle-12');`)).toBe(false);
  await screenshot("after-folded");
  await evaluate(`document.querySelectorAll('.turn-fold')[document.querySelectorAll('.turn-fold').length - 1].click(); await __turnSettle();`);
  expect(await evaluate<boolean>(`return document.querySelector('.thread .timeline').textContent.includes('fold-hidden-needle-12');`)).toBe(true);
  // A reader scroll: upward input detaches the timeline, so the row really unmounts.
  await evaluate(`const el = document.querySelector('.thread .scroll'); el.dispatchEvent(new WheelEvent('wheel', { deltaY: -el.scrollTop, bubbles: true })); el.scrollTop = 0; el.dispatchEvent(new Event('scroll')); await __turnSettle(); el.scrollTop = el.scrollHeight; el.dispatchEvent(new Event('scroll')); await __turnSettle();`);
  expect(await evaluate<string>(`return [...document.querySelectorAll('.turn-fold')].at(-1).getAttribute('aria-expanded');`)).toBe("true");
  // Folders start closed, as in T3: open them all, then the first file's patch.
  await evaluate(`const card = [...document.querySelectorAll('.turn-files')].at(-1); card.querySelector('[aria-label="Expand all folders"]').click(); await __turnSettle(); [...document.querySelectorAll('.turn-files')].at(-1).querySelector('summary').click(); await __turnSettle();`);
  expect(await evaluate<string>(`return [...document.querySelectorAll('.turn-files')].at(-1).textContent;`)).toContain("new value");
  // Read-only: no inputs; its buttons only disclose folders or open the Changes view.
  expect(await evaluate<string[]>(`return [...document.querySelectorAll('.turn-files input, .turn-files button')].filter(control => control.tagName === 'INPUT' || !(control.hasAttribute('aria-expanded') || /all folders$/.test(control.getAttribute('aria-label') ?? '') || control.textContent.trim() === 'Open diff')).map(control => control.outerHTML);`)).toEqual([]);
  await screenshot("after-expanded-diff");
}, 120000);
browserTest("a finished agent-heavy turn shows only its final answer until its work history opens (#330)", async () => {
  if (process.env.NOLI_TURN_BASELINE === "1") return;
  await open();
  const timeline = () => evaluate<string>(`return document.querySelector('.thread .timeline').textContent;`);
  // The exchange shows its newest message and the failed delivery's receipt; the outgoing text stays inside it.
  const needles = ["agent-heavy-missing", "agent-heavy-advisory", "Parent ↔ Reviewer", "agent-heavy-incoming", "Couldn't deliver 1 message", "agent-heavy-note"];
  const folded = await timeline();
  expect(folded).toContain("Final answer 12 stays visible.");
  for (const needle of [...needles, "agent-heavy-outgoing"]) expect(folded).not.toContain(needle);
  // T3's label has no counts (MessagesTimeline.logic.ts:1184-1190).
  expect(await evaluate<string>(`return [...document.querySelectorAll('.turn-fold')].at(-1).textContent.trim();`)).toBe("Worked for 23s");
  await screenshot("agent-heavy-folded");
  // Opened, the fold shows its work groups' summaries (noli#338); open them, then their entries, to read each one.
  await evaluate(`[...document.querySelectorAll('.turn-fold')].at(-1).click(); await __turnSettle(); for (const head of document.querySelectorAll('[data-work-group] > .work-row:not(.open) > .activity-head')) head.click(); await __turnSettle(); for (const head of document.querySelectorAll('.thread [data-category] .work-row:not(.open) > button.activity-head')) head.click(); await __turnSettle();`);
  const expanded = await timeline();
  for (const needle of needles) expect(expanded).toContain(needle);
  expect(expanded.indexOf("agent-heavy-missing")).toBeLessThan(expanded.indexOf("Final answer 12 stays visible."));
  await screenshot("agent-heavy-expanded");
}, 120000);
browserTest("find reveals folded prose and long prompts; copy includes the full prompt", async () => {
  if (process.env.NOLI_TURN_BASELINE === "1") return;
  await open();
  expect(await evaluate<number>(`return document.querySelectorAll('.prompt-folded').length;`)).toBeGreaterThan(0);
  await evaluate(`const prompt = document.querySelector('.prompt-folded').closest('.user-message'); prompt.querySelector('[aria-label="Copy full message"]').click(); await __turnSettle();`);
  expect(await evaluate<string>(`return window.__copiedPrompt;`)).toContain("prompt-hidden-needle");
  await evaluate(`window.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', metaKey: true, bubbles: true })); await __turnSettle(); const input = document.querySelector('.find-bar input'); input.value = 'fold-hidden-needle-12'; input.dispatchEvent(new Event('input', { bubbles: true })); await __turnSettle();`);
  expect(await evaluate<boolean>(`return document.querySelector('.thread .timeline').textContent.includes('fold-hidden-needle-12');`)).toBe(true);
  await evaluate(`const input = document.querySelector('.find-bar input'); input.value = 'prompt-hidden-needle'; input.dispatchEvent(new Event('input', { bubbles: true })); await __turnSettle();`);
  expect(await evaluate<number>(`return document.querySelectorAll('.prompt-folded').length;`)).toBe(0);
  await screenshot("find-revealed-prompt");
}, 120000);
browserTest("failures remain visible, live turns stay open and idle timelines schedule no frames", async () => {
  if (process.env.NOLI_TURN_BASELINE === "1") return;
  await open();
  expect(await evaluate<boolean>(`return document.querySelector('.thread .timeline').textContent.includes('Outstanding input remains visible');`)).toBe(true);
  expect(await evaluate<boolean>(`return document.querySelector('.thread .timeline').textContent.includes('Visible provider failure');`)).toBe(true);
  await evaluate(`const id = __noliPerf.startReply('live-unfolded'); __noliPerf.delta(id, 'Live work must stay visible'); await __turnSettle();`);
  expect(await evaluate<boolean>(`return document.querySelector('.thread .timeline').textContent.includes('Live work must stay visible');`)).toBe(true);
  await evaluate(`__noliPerf.endReply('live-unfolded'); await __turnSettle(); window.__turnFrames = 0; const idle = Promise.withResolvers(); setTimeout(idle.resolve, 500); await idle.promise;`);
  expect(await evaluate<number>(`return window.__turnFrames;`)).toBe(0);
}, 120000);
browserTest("a reply cut off mid-stream folds with its turn's work and find opens it", async () => {
  if (process.env.NOLI_TURN_BASELINE === "1") return;
  await open();
  expect(await evaluate<boolean>(`return document.querySelector('.thread .timeline').textContent.includes('Cut-off reply text');`)).toBe(false);
  await evaluate(`window.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', metaKey: true, bubbles: true })); await __turnSettle(); const input = document.querySelector('.find-bar input'); input.value = 'Cut-off reply text'; input.dispatchEvent(new Event('input', { bubbles: true })); await __turnSettle();`);
  expect(await evaluate<boolean>(`return document.querySelector('.thread .timeline').textContent.includes('Cut-off reply text');`)).toBe(true);
  expect(await evaluate<boolean>(`return [...document.querySelectorAll('.turn-fold')].some(button => button.textContent.includes('Worked for') && button.getAttribute('aria-expanded') === 'true');`)).toBe(true);
  expect(await evaluate<boolean>(`return document.querySelector('.thread .timeline').textContent.includes('Final answer 10 stays visible.');`)).toBe(true);
}, 120000);
browserTest("find reveals a prompt once and Show less survives an actual windowed remount", async () => {
  if (process.env.NOLI_TURN_BASELINE === "1") return;
  await open();
  await evaluate(`window.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', metaKey: true, bubbles: true })); await __turnSettle(); const input = document.querySelector('.find-bar input'); input.value = 'prompt-hidden-needle'; input.dispatchEvent(new Event('input', { bubbles: true })); await __turnSettle();`);
  expect(await evaluate<number>(`return document.querySelectorAll('.prompt-folded').length;`)).toBe(0);
  await evaluate(`document.querySelector('[aria-label="Close find"]').click(); [...document.querySelectorAll('.prompt-disclosure')].find(button => button.textContent === 'Show less').click(); await __turnSettle(); const el = document.querySelector('.thread .scroll'); el.dispatchEvent(new WheelEvent('wheel', { deltaY: -el.scrollTop, bubbles: true })); el.scrollTop = 0; el.dispatchEvent(new Event('scroll')); await __turnSettle();`);
  expect(await evaluate<number>(`return document.querySelectorAll('.prompt-disclosure').length;`)).toBe(0);
  await evaluate(`const el = document.querySelector('.thread .scroll'); el.scrollTop = el.scrollHeight; el.dispatchEvent(new Event('scroll')); await __turnSettle();`);
  expect(await evaluate<number>(`return document.querySelectorAll('.prompt-folded').length;`)).toBe(1);
}, 120000);
browserTest("completed turn durations use the app's minute and hour formatter", async () => {
  if (process.env.NOLI_TURN_BASELINE === "1") return;
  await open();
  await evaluate(`window.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', metaKey: true, bubbles: true })); await __turnSettle(); const input = document.querySelector('.find-bar input'); input.value = 'fold-hidden-needle-9'; input.dispatchEvent(new Event('input', { bubbles: true })); await __turnSettle();`);
  expect(await evaluate<boolean>(`return [...document.querySelectorAll('.turn-fold')].some(button => button.textContent.includes('Worked for 30m 53s'));`)).toBe(true);
}, 120000);
// Each steer and follow-up ends a turn: every reply shows, under its own fold (#337).
for (const [name, run] of [
  ["Chromium", view && (async <T>(source: string) => { await view!.navigate(`${origin}/?replies=12&older=0&backgroundThreads=1&seed=7`); return evaluate<T>(source); })],
  ["WebKit", page && (async <T>(source: string) => { await page.goto(`${origin}/?replies=12&older=0&backgroundThreads=1&seed=7`); return page.evaluate<T>(`(async () => { ${source} })()`); })],
] as const) test.skipIf(!run)(`replies between steers and follow-ups each stay visible under their own Worked for… or Continued for… in ${name} (#337)`, async () => {
  type Seen = { text: string; folds: string[]; opened: string };
  const seen = await run!<Seen>(`
    await __turnWait('[data-thread-key="local/thread-steers"] .row-hit');
    document.querySelector('[data-thread-key="local/thread-steers"] .row-hit').click();
    await __turnWait('.thread .turn-fold'); await __turnSettle();
    const timeline = document.querySelector('.thread .timeline');
    const folds = [...timeline.querySelectorAll('.turn-fold')];
    const seen = { text: timeline.textContent, folds: folds.map(fold => fold.textContent.trim()) };
    for (const fold of folds) fold.click();
    await __turnSettle();
    return { ...seen, opened: timeline.textContent };`);
  const order = ["Fix the parser", "Reply one: the bug is in parser.ts.", "Also add a test", "Reply two: the test is added.", "Run the suite too", "Reply three: the suite is green.", "Update the docs", "Reply four: the docs are updated."];
  for (const text of order) expect(seen.text).toContain(text);
  expect(order.map(text => seen.text.indexOf(text))).toEqual(order.map(text => seen.text.indexOf(text)).sort((a, b) => a - b));
  // T3's labels: the work after a steer is "Continued for…" (apps/web/src/components/chat/MessagesTimeline.logic.ts:1206-1222), a follow-up's "Worked for…".
  expect(seen.folds).toEqual(["Worked for 5.0s", "Continued for 4.0s", "Continued for 9.0s", "Worked for 5.0s"]);
  expect(seen.text).not.toContain("Replaced attempt");
  expect(seen.text).not.toContain("steers-hidden");
  for (const turn of [1, 4]) expect(seen.opened).toContain(`steers-hidden-${turn}`);
  // A steer's reply before its first tool call is the user's answer, outside the fold (#191).
  for (const turn of [2, 3]) expect(seen.text).toContain(`steer-reply-${turn}`);
}, 120000);
browserTest("a steer's reply stays visible above its fold whether a steer ends the run, an answer does, or it still runs (#191)", async () => {
  if (process.env.NOLI_TURN_BASELINE === "1") return;
  await view!.navigate(`${origin}/?replies=12&older=0&backgroundThreads=1&seed=7`);
  const seen = await evaluate<{ text: string; folds: string[] }>(`
    await __turnWait('[data-thread-key="local/thread-mid-turn"] .row-hit');
    document.querySelector('[data-thread-key="local/thread-mid-turn"] .row-hit').click();
    await __turnWait('.thread .turn-fold'); await __turnSettle();
    const timeline = document.querySelector('.thread .timeline');
    return { text: timeline.textContent, folds: [...timeline.querySelectorAll('.turn-fold')].map(fold => fold.textContent.trim()) };`);
  await screenshot("mid-turn-replies");
  const order = ["Fix the lexer", "Worked for 1.0s", "Which file is it in?", "mid-reply-1", "Continued for 2.0s", "Is the parser affected?", "mid-reply-2", "Continued for 4.0s", "mid-final-2", "Docs too?", "mid-reply-3"];
  for (const text of order) expect(seen.text).toContain(text);
  expect(order.map(text => seen.text.indexOf(text))).toEqual(order.map(text => seen.text.indexOf(text)).sort((a, b) => a - b));
  expect(seen.folds).toEqual(["Worked for 1.0s", "Continued for 2.0s", "Continued for 4.0s"]);
  expect(seen.text).not.toContain("mid-hidden");
}, 120000);
