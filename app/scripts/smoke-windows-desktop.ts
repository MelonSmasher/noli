#!/usr/bin/env bun
// Exercise the installed production WebView, without injecting app state or IPC calls.
import { mkdir, rm, readdir } from "node:fs/promises";
import { join, resolve } from "node:path";
if (process.platform !== "win32") throw new Error("Windows only");
const root = resolve(import.meta.dir), install = join(root, "installed"), state = join(root, "state");
const installer = resolve(process.argv[2] ?? "");
const port = 19231;
async function run(args: string[]) {
  const child = Bun.spawn(args, { stdout: "inherit", stderr: "inherit" });
  const timer = setTimeout(() => child.kill(), 45000);
  try { if (await child.exited !== 0) throw new Error(`Command failed: ${args[0]}`); }
  finally { clearTimeout(timer); }
}
async function until<T>(label: string, probe: () => Promise<T | null>, ms = 60000): Promise<T> {
  const end = Date.now() + ms;
  while (Date.now() < end) { const result = await probe(); if (result) return result; await Bun.sleep(250); }
  throw new Error(`Timed out: ${label}`);
}
let app: Bun.Subprocess | undefined, ws: WebSocket | undefined;
let id = 0;
const pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void }>();
async function cdp(method: string, params: object = {}): Promise<unknown> {
  const key = ++id;
  const { promise, resolve, reject } = Promise.withResolvers<unknown>();
  const timer = setTimeout(() => { pending.delete(key); reject(new Error(`CDP timeout: ${method}`)); }, 10000);
  pending.set(key, { resolve: value => { clearTimeout(timer); resolve(value); }, reject: e => { clearTimeout(timer); reject(e); } });
  ws!.send(JSON.stringify({ id: key, method, params }));
  return promise;
}
async function evaluate(expression: string) {
  const result = await cdp("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
  if (!result || typeof result !== "object") throw new Error("Invalid CDP evaluation");
  if ("exceptionDetails" in result) throw new Error(JSON.stringify(result.exceptionDetails));
  if (!("result" in result) || !result.result || typeof result.result !== "object") throw new Error("Missing CDP result");
  return "value" in result.result ? result.result.value : undefined;
}
async function click(selector: string) {
  const point = await until(selector, async () => {
    const value = await evaluate(`(()=>{for(const e of document.querySelectorAll(${JSON.stringify(selector)})){if(e.disabled)continue;const r=e.getBoundingClientRect(),x=r.x+r.width/2,y=r.y+r.height/2;if(r.width && e.contains(document.elementFromPoint(x,y)))return {x,y};}return null})()`);
    return value && typeof value === "object" && "x" in value && "y" in value && typeof value.x === "number" && typeof value.y === "number" ? { x: value.x, y: value.y } : null;
  });
  await cdp("Input.dispatchMouseEvent", { type: "mousePressed", ...point, button: "left", clickCount: 1 });
  await cdp("Input.dispatchMouseEvent", { type: "mouseReleased", ...point, button: "left", clickCount: 1 });
}
try {
  await mkdir(state, { recursive: true });
  await run([installer, "/S", `/D=${install}`]);
  console.log("PASS: NSIS installed silently");
  app = Bun.spawn([join(install, "noli-app.exe")], { env: { ...process.env, NOLI_DATA_DIR: join(state, "app"), NOLI_SERVER_DIR: join(state, "server"), WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`, WEBVIEW2_USER_DATA_FOLDER: join(state, "webview") }, stdout: "inherit", stderr: "inherit" });
  const target = await until("WebView2 CDP target", async () => {
    try {
      const targets: unknown = await (await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(2000) })).json();
      if (!Array.isArray(targets)) return null;
      for (const t of targets) if (t && typeof t === "object" && "type" in t && t.type === "page" && "webSocketDebuggerUrl" in t && typeof t.webSocketDebuggerUrl === "string") return t.webSocketDebuggerUrl;
      return null;
    } catch { return null; }
  });
  ws = new WebSocket(target);
  const opened = Promise.withResolvers<void>();
  ws.onopen = () => opened.resolve();
  ws.onerror = () => opened.reject(new Error("CDP connection failed"));
  const connectTimer = setTimeout(() => opened.reject(new Error("CDP connect timeout")), 10000);
  try { await opened.promise; } finally { clearTimeout(connectTimer); }
  ws.onmessage = event => {
    const data: unknown = JSON.parse(String(event.data));
    if (!data || typeof data !== "object" || !("id" in data) || typeof data.id !== "number") return;
    const job = pending.get(data.id);
    if (!job) return;
    pending.delete(data.id);
    if ("error" in data) job.reject(new Error(JSON.stringify(data.error)));
    else if ("result" in data) job.resolve(data.result);
  };
  await until("inbox", async () => evaluate('!!document.querySelector(\'nav[aria-label="Inbox"]\')'));
  console.log("PASS: installed app launched and rendered inbox");
  await click('dialog[aria-labelledby="omp-setup-title"] footer button');
  await cdp("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  await cdp("Input.dispatchKeyEvent", { type: "keyUp", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  await click('button[aria-label="New project"]');
  await until("connected local server", async () => evaluate('!![...document.querySelectorAll(\'dialog[aria-label="New project"] [role="option"]\')].find(e=>e.getAttribute("aria-disabled")!=="true" && /connected/i.test(e.textContent))'));
  console.log("PASS: bundled local server connected in real project picker");
  await click('dialog[aria-label="New project"] [role="option"][aria-disabled="false"] .row-main');
  await click('dialog[aria-label="New project"] .row-main');
  await mkdir(join(state, "smoke-project"), { recursive: true });
  await click('dialog[aria-label="New project"] input');
  await cdp("Input.dispatchKeyEvent", { type: "keyDown", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65 });
  await cdp("Input.dispatchKeyEvent", { type: "keyUp", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65 });
  await cdp("Input.insertText", { text: join(state, "smoke-project").replaceAll("\\", "/") + "/" });
  await click('dialog[aria-label="New project"] button.primary');
  await until("project added", async () => evaluate('!document.querySelector(\'dialog[aria-label="New project"]\') && document.body.innerText.includes("smoke-project")'));
  await click('button[aria-label="New thread"]');
  await until("thread workspace", async () => evaluate('!!document.querySelector(\'[aria-label="New thread workspace"]\') || !!document.querySelector(\'dialog[aria-label="Choose a project"]\')'));
  if (await evaluate('!!document.querySelector(\'dialog[aria-label="Choose a project"]\')')) await click('dialog[aria-label="Choose a project"] [role="option"]');
  await until("thread view", async () => evaluate('!!document.querySelector(\'[aria-label="New thread workspace"]\')'));
  console.log("PASS: temporary project added and new thread view opened through real UI");
  await cdp("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  await cdp("Input.dispatchKeyEvent", { type: "keyUp", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  await click('button[aria-label="Settings"]');
  await until("settings view", async () => evaluate('!!document.querySelector(\'button[aria-label="Settings"][aria-pressed="true"]\') && /Settings/.test(document.body.innerText)'));
  console.log("PASS: settings opened through real UI");
} catch (error) {
  if (ws?.readyState === WebSocket.OPEN) console.error("UI at failure:", await evaluate("document.body.innerText").catch(String));
  throw error;
} finally {
  ws?.close();
  if (app) await run(["taskkill.exe", "/PID", String(app.pid), "/T", "/F"]).catch(console.error);
  const uninstall = (await readdir(install).catch(() => [])).find(name => /uninstall.*\.exe/i.test(name));
  if (uninstall) await run([join(install, uninstall), "/S"]);
  await rm(state, { recursive: true, force: true });
  console.log("Cleanup: processes stopped, app uninstalled, isolated state removed");
}
