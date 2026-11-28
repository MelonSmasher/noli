// Real renderer with synthetic IPC only. No installed Noli or native processes.
// #311: every work-log row kind shares one icon column, one label start and one
// status slot; identity icons carry no state (#315). T3's rows (noli#338) mark
// only what needs attention: nothing done shows a ✓, and an open group's entries
// start at its label column.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import { mkdir } from "node:fs/promises";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
await server.listen();
const address = server.httpServer!.address();
if (!address || typeof address === "string") throw new Error("Missing browser fixture address");
const origin = `http://127.0.0.1:${address.port}`;
let view: Bun.WebView | null = null;
try {
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0 ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1600 });
} catch (error) {
  if (required) { await server.close(); throw error; }
  console.warn(`Skipping work log alignment browser tests: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server.close(); });
const browserTest = test.skipIf(!view);

const T = Date.UTC(2026, 9, 19, 14, 0);
let created = 0;
const item = (id: string, body: unknown, effort?: string) => ({ id, body, created_ms: T + ++created * 10_000, binding_id: "binding-align", on_path: true, entry_id: id, turn_id: "turn-align", ...(effort ? { effort } : {}) });
const work = (id: string, effort: string, blocks: unknown[]) => item(id, { kind: "assistant", aborted: false, model: null, blocks: [{ type: "thinking", text: `Reasoning at ${effort} effort before the next step` }, ...blocks] }, effort);
const tool = (call_id: string, name: string, args: unknown, intent: string, text: string, is_error = false) => ({ type: "tool_call", call_id, name, arguments: args, intent, result: { text, is_error } });

// One forge write per outcome the timeline distinguishes.
const account = "019a12a0-0000-7000-8000-000000000001";
const gitlab = "https://git.example.test";
const repository = { provider: "gitlab", project_id: "172" };
const subject = { kind: "thread", thread_id: "thread-align" };
const principal = { kind: "native", binding_id: "binding-align", native_session_id: "native", process_generation: 1 };
function forge(id: string, payload: unknown, kind: string, number: string, operation: Record<string, unknown>, approval: Record<string, unknown>, state: "live" | "answered") {
  const target = { origin: gitlab, account, repository, kind, resource: { type: "gitlab", id: `9${number}`, number }, web_url: `${gitlab}/group/repo/-/${kind === "review" ? "merge_requests" : "issues"}/${number}` };
  const operation_id = `operation-${id}`;
  return item(id, { kind: "input", request_id: `forge-approval:${operation_id}`, title: "Approve forge change", state, answer: null, prompt: { kind: "forge_approval", approval: {
    grant_class: null,
    operation: {
      identity: { operation_id, command_id: `command-${id}`, subject, owner: principal, actor: { origin: gitlab, account, user_id: "19", login: "MelonSmasher", authorization_generation: 1, binding_generation: 1 }, context: { repository: { origin: gitlab, id: repository }, account, authorization_generation: 1, binding_generation: 1, origin_revision: 1, ca_policy: null }, target, payload, payload_digest: `payload-${id}`, precondition: { kind: "create" } },
      state: "prepared", revision: 1, created_ms: T, updated_ms: T, evidence: null, detail: null, ...operation,
    },
    approval: { binding: { operation_id, digest: `digest-${id}`, owner: { server_id: "srv-perf", machine_id: "local", subject, controller: null, principal }, prepared_revision: 1, tier: "operation", created_ms: T, expires_ms: 9e15 }, state: "pending", receipt: null, consumed_ms: null, authorization: null, ...approval },
  } } });
}
const merge = { kind: "merge", action: { mode: "merge", method: "squash", head_sha: "a".repeat(40), target_ref: "main" } };
const comment = { kind: "issue", mutation: { action: "comment", body: "Fixed on staging." } };
const labels = { kind: "issue", mutation: { action: "add_labels", labels: ["bug"] } };
const consumed = { state: "consumed" };

const agent = (id: string, name: string, task: string, createdAt: number) => ({ id, agent: name, kind: "sub", status: "completed", task, description: task, cost: 0, tokens: 0, duration_ms: 84_000, tool_count: 12, created_at: createdAt });
const items = [
  item("align-prompt", { kind: "prompt", text: "Line up the work log", state: "sent", delivery: "prompt" }),
  work("align-low", "low", [tool("align-read", "read", { path: "app/src/lib/components/ActivityDrawer.svelte" }, "Reading the activity drawer", "file contents")]),
  work("align-medium", "medium", [tool("align-test", "bash", { command: "bun test src/lib/components" }, "Running the component tests", "1 fail\nexit code 1", true)]),
  work("align-high", "high", [
    tool("align-edit", "edit", { input: "[app/src/app.css#AB12]\nPUT 1.=1:\n+.activity-head {}" }, "Editing the shared row grid", "Applied"),
    tool("align-wait", "wait", { ids: ["pipeline"] }, "Waiting on the pipeline", "done"),
  ]),
  item("align-shell", { kind: "bash", command: "git status --short", output: " M app/src/app.css", exit_code: 0 }),
  forge("align-awaiting", merge, "review", "306", {}, {}, "live"),
  forge("align-sending", comment, "issue", "311", { state: "dispatched" }, consumed, "answered"),
  forge("align-confirmed", labels, "issue", "311", { state: "acknowledged", evidence: { kind: "labels", values: ["bug"] } }, consumed, "answered"),
  forge("align-failed", comment, "issue", "312", { state: "failed", detail: "The forge rejected the comment" }, consumed, "answered"),
  forge("align-denied", merge, "review", "305", {}, { state: "denied" }, "answered"),
  forge("align-unknown", labels, "issue", "313", { state: "unknown" }, consumed, "answered"),
  item("align-answered", { kind: "input", request_id: "align-question", title: "Use the current repository?", state: "answered", answer: "Yes", prompt: { kind: "confirm", message: "Use the current repository?" } }),
  item("align-dismissed", { kind: "input", request_id: "align-dismissed", title: "Open a draft MR?", state: "cancelled", answer: null, prompt: { kind: "confirm", message: "Open a draft MR?" } }),
  work("align-max", "max", [{ type: "text", text: "Handing the review to sub-agents." }]),
];
const scoutAt = T + ++created * 10_000;
items.push(item("align-gap", { kind: "assistant", aborted: false, model: null, blocks: [tool("align-grep", "grep", { pattern: "activity-head" }, "Searching for row headers", "8 matches")] }));
const pairAt = T + ++created * 10_000;
// The scout's task result becomes its wake row; a marker is a statusless note.
items.push(item("align-wake", { kind: "assistant", aborted: false, model: null, blocks: [tool("align-task", "task", { agent: "scout" }, "Measuring every row kind", `<task-result id="agent-scout" status="completed"><output>\nEvery row kind measured.\n</output></task-result>`)] }));
items.push(item("align-note", { kind: "marker", text: "Resumed after the server restarted" }));
items.push(item("align-live-input", { kind: "input", request_id: "align-live", title: "Push the branch now?", state: "live", answer: null, prompt: { kind: "confirm", message: "Push the branch now?" } }));
const agents = [agent("agent-scout", "scout", "Measure every row kind", scoutAt), agent("agent-a", "reviewer", "Review the grid", pairAt), agent("agent-b", "reviewer", "Review the wording", pairAt)];

const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
if (view) {
  await view.navigate("about:blank");
  await view.cdp("Page.addScriptToEvaluateOnNewDocument", { source: `window.__NOLI_FIXTURE__ = ${JSON.stringify({ agents, threads: { "thread-align": { title: "Work log alignment", items } } })};\n${fixture}` });
}
const evaluate = <T>(code: string) => view!.evaluate<T>(`(async () => {
  const frame = () => { const next = Promise.withResolvers(); requestAnimationFrame(next.resolve); return next.promise; };
  const frames = async n => { for (let i = 0; i < n; i++) await frame(); };
  const ready = async (selector, ms = 60000) => { for (const until = performance.now() + ms; performance.now() < until;) { if (document.querySelector(selector)) return; await frame(); } throw new Error('Missing ' + selector); };
  ${code}
})()`);

type Row = { kind: string; nested: boolean; iconWidth: number; iconCenter: number; iconLeft: number; labelX: number; glyphs: number; done: number; glyphCenter: number | null; caretCenter: number; identityState: number; groupLabelX: number | null };
async function open(width: number): Promise<Row[]> {
  await view!.cdp("Emulation.setDeviceMetricsOverride", { width, height: 1600, deviceScaleFactor: 1, mobile: false });
  await view!.navigate(`${origin}/?replies=0&older=0&backgroundThreads=0&seed=7`);
  await evaluate(`await ready('[data-thread-key="local/thread-align"] .row-hit'); document.querySelector('[data-thread-key="local/thread-align"] .row-hit').click(); await ready('.thread .scroll .group .activity-head'); await frames(12);`);
  if (width < 600) await evaluate(`document.querySelector('button[aria-label="Collapse sidebar"]')?.click(); await frames(12);`);
  // Every work group open, so its entries are measured too.
  await evaluate(`for (const head of document.querySelectorAll('[data-work-group] > .work-row:not(.open) > .activity-head')) head.click(); await ready('[data-work-group] [data-activity-id]'); await frames(12);`);
  const out = process.env.NOLI_TIMELINE_SCREENSHOT_DIR;
  if (out) {
    await mkdir(out, { recursive: true });
    const shot = await view!.cdp("Page.captureScreenshot", { format: "png" }) as { data: string };
    await Bun.write(`${out}/work-log-${width}.png`, Buffer.from(shot.data, "base64"));
  }
  return evaluate<Row[]>(`return [...document.querySelectorAll('.thread .scroll [data-row-id] .activity-head')].map(head => {
    const icon = head.querySelector(':scope > .activity-icon');
    const box = icon.getBoundingClientRect();
    const glyphs = [...head.querySelectorAll(':scope > .status-glyph')];
    const glyph = glyphs[0]?.getBoundingClientRect();
    const card = head.closest('.subagent-card');
    const group = head.closest('[data-work-group]');
    const header = group && head.parentElement.parentElement === group;
    const kind = header ? 'group' : head.closest('[data-category]')?.dataset.category
      ?? (head.closest('.input-line') ? 'input' : head.closest('.group') ? 'subagent-group' : card ? (card.querySelector('.when') ? 'wake' : 'subagent') : 'other');
    const caret = head.querySelector(':scope > .activity-caret').getBoundingClientRect();
    const groupLabel = group && !header ? group.querySelector(':scope > .work-row > .activity-head > .activity-label').getBoundingClientRect().x : null;
    return { kind, nested: !!group && !header, iconWidth: box.width, iconCenter: box.x + box.width / 2, iconLeft: box.x, labelX: head.querySelector(':scope > .activity-label').getBoundingClientRect().x, glyphs: glyphs.length, done: glyphs.filter(el => el.dataset.status === 'done').length, glyphCenter: glyph ? glyph.x + glyph.width / 2 : null, caretCenter: caret.x + caret.width / 2, identityState: icon.querySelectorAll('.badge, .status-glyph, .spinner, [data-status]').length, groupLabelX: groupLabel };
  });`);
}

function expectAligned(rows: Row[]) {
  const kinds = rows.map(row => row.kind);
  for (const kind of ["group", "thinking", "tools", "edits", "waiting", "forge", "input", "subagent", "wake", "subagent-group", "notes"]) expect(kinds).toContain(kind);
  expect(rows.filter(row => row.kind === "thinking").length).toBeGreaterThanOrEqual(4);
  expect(rows.filter(row => row.kind === "forge").length).toBe(6);
  // Attention only: the failed test, the waiting merge and its outcomes still carry marks; nothing done does.
  expect(rows.filter(row => row.glyphs).length).toBeGreaterThanOrEqual(4);
  const top = rows.filter(row => !row.nested), nested = rows.filter(row => row.nested);
  expect(nested.length).toBeGreaterThan(0);
  const [first] = top;
  const glyph = rows.find(row => row.glyphCenter !== null)!;
  for (const row of rows) {
    // Nothing done shows a mark (T3); a note records no operation, so it has none at all (#315).
    expect({ kind: row.kind, glyphs: Math.min(row.glyphs, 1), done: row.done, identityState: row.identityState }).toEqual({ kind: row.kind, glyphs: row.glyphs ? 1 : 0, done: 0, identityState: 0 });
    expect(Math.abs(row.iconWidth - first!.iconWidth)).toBeLessThanOrEqual(0.5);
    expect(Math.abs(row.caretCenter - first!.caretCenter)).toBeLessThanOrEqual(0.5);
    if (row.glyphCenter !== null) expect(Math.abs(row.glyphCenter - glyph.glyphCenter!)).toBeLessThanOrEqual(0.5);
  }
  for (const row of top) {
    expect(Math.abs(row.iconCenter - first!.iconCenter)).toBeLessThanOrEqual(0.5);
    expect(Math.abs(row.labelX - first!.labelX)).toBeLessThanOrEqual(0.5);
  }
  // An open group's entries start at its label column.
  for (const row of nested) expect(Math.abs(row.iconLeft - row.groupLabelX!)).toBeLessThanOrEqual(0.5);
}

browserTest("every work-log row kind shares the icon column, label start and status slot at 1440 px", async () => {
  expectAligned(await open(1440));
}, 180000);

browserTest("every work-log row kind shares the icon column, label start and status slot at 480 px", async () => {
  expectAligned(await open(480));
}, 180000);
