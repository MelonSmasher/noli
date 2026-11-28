// #355: the bottom bar's elapsed time belongs to the running turn, not to the
// view showing it. The real app against the synthetic IPC backend, in Chromium
// (Bun.WebView). Two running threads whose turns started at known times: A, B,
// then A again, and a reload, must show each turn's own time since its start.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import { resolve } from "node:path";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
const app = resolve(import.meta.dir, "../..");
const server = await createServer({ configFile: resolve(app, "vite.config.ts"), server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
await server.listen();
const address = server.httpServer!.address();
if (!address || typeof address === "string") throw new Error("Missing browser fixture address");
const origin = `http://127.0.0.1:${address.port}`;

// Turn A started ten minutes ago, after an earlier finished turn; turn B thirty seconds ago.
const now = Date.now();
const item = (id: string, turn: string, created_ms: number, body: unknown) => ({ id, binding_id: "binding-1", on_path: true, turn_id: turn, entry_id: `entry-${id}`, created_ms, body });
const prompt = (text: string) => ({ kind: "prompt", text, images: [], delivery: "prompt", state: "sent" });
const reply = (text: string) => ({ kind: "assistant", model: "fixture/model", aborted: false, error: null, blocks: [{ type: "text", text }] });
const threads = {
  "thread-a": { title: "Turn clock A", activity: "running", items: [
    item("a-old", "a-1", now - 3_600_000, prompt("Earlier work")), item("a-old-reply", "a-1", now - 3_590_000, reply("Done earlier.")),
    item("a-old-end", "a-1", now - 3_589_000, { kind: "turn_ended", end: "completed", error: null, retryable: false }),
    item("a", "a-2", now - 600_000, prompt("Long work")), item("a-reply", "a-2", now - 590_000, reply("Working on it.")),
  ] },
  "thread-b": { title: "Turn clock B", activity: "running", items: [item("b", "b-1", now - 30_000, prompt("Short work"))] },
};
const fixture = `window.__NOLI_FIXTURE__ = ${JSON.stringify({ repository: null, threads })};\n` + await Bun.file(resolve(app, "scripts/background-profile/ipc.js")).text();
const probe = String.raw`window.__clock355 = {
  async frames(count = 1) { for (let i = 0; i < count; i++) { const next = Promise.withResolvers(); requestAnimationFrame(next.resolve); await next.promise; } },
  async until(check, what) { for (const end = performance.now() + 60000; performance.now() < end;) { if (check()) return; await this.frames(1); } throw new Error("Fixture never showed " + what); },
  /** Opens a thread from the sidebar and returns its bottom-bar time in seconds, or null without one. */
  async open(key) {
    // The page's own store module instance, by its URL: this script runs inside the app, not as a module.
    const { store } = await import(new URL("/src/lib/store.svelte.ts", location.href).href);
    const row = () => document.querySelector('[data-thread-key="' + key + '"] .row-hit');
    // Running threads sit in the Working shelf, which is on by default and starts collapsed.
    const shelf = () => document.querySelector('section[aria-label="Working threads"] > [aria-expanded="false"]');
    await this.until(() => row() || shelf(), key);
    if (!row()) { shelf().click(); await this.until(row, key); }
    row().click();
    await this.until(() => store.open?.key === key && document.querySelector(".thread .row-slot") && document.querySelector(".status-bar .identity"), "the thread " + key);
    await this.frames(6);
    const text = document.querySelector(".status-bar .elapsed")?.textContent ?? null;
    if (text === null) return null;
    return text.split(":").map(Number).reduce((total, part) => total * 60 + part, 0);
  },
};`;

let chrome: Bun.WebView | null = null;
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  chrome = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 900 });
  await chrome.navigate("about:blank");
  await chrome.cdp("Page.addScriptToEvaluateOnNewDocument", { source: fixture + "\n" + probe });
} catch (error) {
  if (required) { await server.close(); throw error; }
  console.warn(`Skipping Chromium turn clock tests: ${String(error)}`);
  chrome = null;
}
afterAll(async () => { chrome?.close(); await server.close(); });
const open = (key: string) => chrome!.evaluate<number | null>(`window.__clock355.open(${JSON.stringify(key)})`);

test.skipIf(!chrome)("the bottom-bar clock follows each running turn across thread switches and reloads", async () => {
  await chrome!.navigate(`${origin}/?backgroundThreads=0&seed=7`);
  const first = await open("local/thread-a");
  const other = await open("local/thread-b");
  await Bun.sleep(2_000);
  const back = await open("local/thread-a");
  await chrome!.navigate(`${origin}/?backgroundThreads=0&seed=7`);
  const reloaded = await open("local/thread-a");
  const since = (started: number) => Math.floor((Date.now() - started) / 1000);
  // Each reading is the turn's age when read: A's from ten minutes ago, B's from thirty seconds ago.
  expect(first).toBeGreaterThanOrEqual(600);
  expect(other).toBeGreaterThanOrEqual(30);
  expect(other).toBeLessThan(600);
  expect(back).toBeGreaterThanOrEqual(first! + 2);
  expect(reloaded).toBeGreaterThanOrEqual(back!);
  expect(reloaded).toBeLessThanOrEqual(since(now - 600_000));
}, 120000);
