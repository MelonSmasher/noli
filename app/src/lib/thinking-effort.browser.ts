// Real renderer with synthetic IPC only. No installed Noli or native processes.
// #312: thinking rows show the brain for the effort their turn used.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
await server.listen();
const address = server.httpServer!.address();
if (!address || typeof address === "string") throw new Error("Missing browser fixture address");
const origin = `http://127.0.0.1:${address.port}`;
let view: Bun.WebView | null = null;
try {
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0 ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 1000 });
} catch (error) {
  if (required) { await server.close(); throw error; }
  console.warn(`Skipping thinking effort browser tests: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server.close(); });
const browserTest = test.skipIf(!view);

const LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
const item = (id: string, body: unknown, created_ms: number, effort?: string) => ({ id, body, created_ms, binding_id: "binding-effort", on_path: true, entry_id: id, turn_id: "turn-effort", ...(effort ? { effort } : {}) });
// A long thread opened at its newest page: the session's only thinking change
// is on an older page, so the server records each assistant entry's level on
// the item itself. The fixture's live session reports "medium" throughout.
const recorded = [
  item("prompt-effort", { kind: "prompt", text: "Think at every level", state: "sent", delivery: "prompt" }, 1),
  ...LEVELS.map((level, index) => item(`work-${level}`, { kind: "assistant", aborted: false, model: null, blocks: [{ type: "thinking", text: `Reasoning at ${level}` }, { type: "text", text: `Progress at ${level}` }] }, index + 2, level)),
];
const unknown = [
  item("prompt-unknown", { kind: "prompt", text: "No recorded level", state: "sent", delivery: "prompt" }, 1),
  item("work-unknown", { kind: "assistant", aborted: false, model: null, blocks: [{ type: "thinking", text: "Reasoning" }, { type: "text", text: "Answered" }] }, 2),
];
// An in-window change still governs the rows after it.
const marked = [
  item("prompt-marked", { kind: "prompt", text: "Marked", state: "sent", delivery: "prompt" }, 1),
  item("marker-marked", { kind: "marker", text: "Thinking: max" }, 2),
  item("work-marked", { kind: "assistant", aborted: false, model: null, blocks: [{ type: "thinking", text: "Reasoning" }, { type: "text", text: "Answered" }] }, 3, "max"),
];
const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
if (view) {
  await view.navigate("about:blank");
  await view.cdp("Page.addScriptToEvaluateOnNewDocument", { source: `window.__NOLI_FIXTURE__ = ${JSON.stringify({ threads: {
    "thread-effort": { title: "Recorded effort fixture", items: recorded },
    "thread-effort-unknown": { title: "Unknown effort fixture", items: unknown },
    "thread-effort-marked": { title: "Marked effort fixture", items: marked },
  } })};\n${fixture}` });
}

async function brains(thread: string, count: number): Promise<{ rank: string; label: string }[]> {
  await view!.navigate(`${origin}/?replies=4&older=0&backgroundThreads=0&seed=7`);
  return view!.evaluate(`(async () => {
    const frame = () => { const next = Promise.withResolvers(); requestAnimationFrame(next.resolve); return next.promise; };
    const row = '[data-thread-key="local/${thread}"] .row-hit';
    for (const until = performance.now() + 60000; !document.querySelector(row) && performance.now() < until;) await frame();
    document.querySelector(row).click();
    for (const until = performance.now() + 30000; document.querySelectorAll('.activity-stream .effort').length < ${count} && performance.now() < until;) await frame();
    return [...document.querySelectorAll('.activity-stream .effort')].map(el => ({ rank: el.dataset.rank, label: el.getAttribute('aria-label') }));
  })()`);
}

browserTest("thinking rows reloaded from history show each turn's recorded effort, not the live session's", async () => {
  expect(await brains("thread-effort", LEVELS.length)).toEqual([
    { rank: "0", label: "Thinking effort: off" },
    { rank: "1", label: "Thinking effort: minimal" },
    { rank: "2", label: "Thinking effort: low" },
    { rank: "3", label: "Thinking effort: medium" },
    { rank: "4", label: "Thinking effort: high" },
    { rank: "5", label: "Thinking effort: extra" },
    { rank: "6", label: "Thinking effort: max" },
  ]);
}, 120000);

browserTest("the generic brain appears only when the effort is genuinely unknown", async () => {
  expect(await brains("thread-effort-unknown", 1)).toEqual([{ rank: "0", label: "Thinking effort: unavailable" }]);
  expect(await brains("thread-effort-marked", 1)).toEqual([{ rank: "6", label: "Thinking effort: max" }]);
}, 120000);
