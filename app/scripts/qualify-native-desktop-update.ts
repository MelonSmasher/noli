#!/usr/bin/env bun
// From app/: qualify an older packaged build against the exact production payload.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import { copyFile, mkdir, mkdtemp, open, readFile, readdir, realpath, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import { connect } from "node:net";
import { parseArgs } from "node:util";

const repo = "MelonSmasher/noli", manifestName = "noli-updater.json";
const prompt = '.thread .composer-slot .prompt-input[contenteditable="true"]';
const setup = 'dialog.omp-setup[open] footer button';
const picker = 'dialog[aria-label="Choose a project"][open] button[aria-label="Close project picker"]';
type Evaluate = <T>(body: string) => Promise<T>;
type Point = [number, number];
interface View {
  current_version: string;
  install: { kind: string };
  checking: boolean;
  offer: null | { id: string; version: string; self_install: boolean };
  operation: null | { phase: string };
  check_error: null | { message: string };
  completed: null | { from_version: string; version: string };
}
interface Machine { machine: { id: string }; state: { state: string; server?: { server_version: string } } }
interface WindowsInputs { old: string; origin: string; publicKey: string; version: string; git: string }
interface FeedCounts { apiRequests: number; payloadRequests: number; downloads: number }

async function command(args: string[], options: { cwd?: string; env?: typeof process.env; input?: string; timeout?: number } = {}) {
  const child = Bun.spawn(args, { cwd: options.cwd, env: options.env, stdin: options.input === undefined ? "ignore" : new Blob([options.input]), stdout: "pipe", stderr: "pipe" });
  const limit = options.timeout ?? 600_000;
  // A grandchild can keep the pipes open after the child is killed: stop waiting at the deadline.
  const deadline = Promise.withResolvers<never>();
  const timer = setTimeout(() => {
    child.kill("SIGKILL");
    deadline.reject(new Error(`${args[0]} ${args[1] ?? ""} exceeded ${limit} ms`));
  }, limit);
  try {
    const [out, err, code] = await Promise.race([Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]), deadline.promise]);
    assert.equal(code, 0, `${args[0]} ${args[1] ?? ""}: ${err}\n${out}`);
    return out.trim();
  } finally { clearTimeout(timer); }
}
async function until<T>(label: string, check: () => Promise<T | undefined>, ms = 90_000): Promise<T> {
  let last: unknown;
  const end = Date.now() + ms;
  while (Date.now() < end) {
    try { const value = await check(); if (value !== undefined) return value; } catch (error) { last = error; }
    await Bun.sleep(250);
  }
  throw new Error(`${label} deadline: ${String(last ?? "condition not met")}`);
}
async function digest(path: string) {
  const sha = createHash("sha256");
  for await (const chunk of createReadStream(path)) sha.update(chunk);
  return sha.digest("hex");
}
function cleanEnv() {
  const env = { ...process.env };
  for (const key of Object.keys(env)) if (/^TAURI_(SIGNING_|PRIVATE_KEY)/i.test(key)) delete env[key];
  return env;
}
async function appEnv(root: string, origin: string, publicKey: string) {
  const home = join(root, "home"), data = join(root, "data");
  await mkdir(home, { mode: 0o700 });
  await mkdir(data, { mode: 0o700 });
  await writeFile(join(root, "disposable"), "noli-qualification-v1\n", { mode: 0o600 });
  return {
    ...cleanEnv(), ...(process.platform === "darwin" ? { HOME: home } : {}),
    NOLI_QUALIFICATION_DIR: root, NOLI_DATA_DIR: data, NOLI_SERVER_DIR: join(root, "server"),
    NOLI_SECRET_STORE: "file", NOLI_SERVER_BUNDLE_DIR: undefined,
    NOLI_UPDATE_QUALIFICATION_API: `${origin}/api`, NOLI_UPDATE_QUALIFICATION_WEB: `${origin}/web`,
    NOLI_UPDATE_QUALIFICATION_PUBKEY: publicKey, RUST_LOG: "info,reqwest=off",
    GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: process.platform === "win32" ? "NUL" : "/dev/null", GIT_TERMINAL_PROMPT: "0",
  };
}
const invoke = (evaluate: Evaluate) => <T>(name: string, args = {}) => evaluate<T>(`return window.__TAURI_INTERNALS__.invoke(${JSON.stringify(name)},${JSON.stringify(args)})`);
async function localConnection(evaluate: Evaluate, version?: string) {
  const machines = await invoke(evaluate)<Machine[]>("client_machines");
  return machines.some(m => m.machine.id === "local" && m.state.state === "connected" && (!version || m.state.server?.server_version === version)) ? true : undefined;
}
async function feedCounts(origin: string): Promise<FeedCounts> {
  const response = await fetch(`${origin}/qualification/status`, { signal: AbortSignal.timeout(5000) });
  assert(response.ok, "Could not observe feed requests");
  return await response.json() as FeedCounts;
}
function assertDownloaded(counts: FeedCounts) {
  assert.equal(counts.payloadRequests, 1, "Install must request the production asset once");
  assert.equal(counts.downloads, 1, "Install must follow the production asset redirect once");
}
async function discover(evaluate: Evaluate, version: string, journal: string, origin: string) {
  const call = invoke(evaluate);
  assert((await call<View>("desktop_update_check")).checking);
  const state = await until("writable installation update offer", async () => {
    const view = await call<View>("desktop_update_state");
    if (view.check_error) throw new Error(view.check_error.message);
    return !view.checking && view.offer ? view : undefined;
  });
  assert(state.offer);
  assert.notEqual(state.current_version, version);
  assert.equal(state.install.kind, "self");
  assert.equal(state.offer.self_install, true);
  assert.equal(state.offer.version, version);
  await assert.rejects(stat(journal), { code: "ENOENT" }, "Discovery must not create desktop-updates");
  const counts = await feedCounts(origin);
  assert(counts.apiRequests > 0);
  assert.equal(counts.payloadRequests, 0, "Discovery must not fetch the production payload");
  assert.equal(counts.downloads, 0, "Discovery must not follow the payload redirect");
  return state.offer.id;
}
async function makeThread(evaluate: Evaluate, root: string, env: typeof process.env, git = "git") {
  const project = join(root, "qualification-project");
  await mkdir(project);
  await command([git, "init", "--initial-branch=main"], { cwd: project, env });
  await command([git, "-c", "commit.gpgsign=false", "-c", "user.name=Qualification", "-c", "user.email=qualification@example.invalid", "commit", "--allow-empty", "-m", "Qualification"], { cwd: project, env });
  const created = await invoke(evaluate)<{ result: { thread: { id: string } } }>("client_call", { machineId: "local", call: { command: {
    command: "projects.add", source: { kind: "local_folder", path: project, create: false },
    settings: { approval: "never", model: null, thinking: "off", profile: null, prewalk: { enabled: false } },
  }, expected: null } });
  return `[data-thread-key="local/${created.result.thread.id}"] .row-hit`;
}
function point(evaluate: Evaluate, selector: string) {
  return evaluate<Point | undefined>(`
    const e=document.querySelector(${JSON.stringify(selector)}); if (!e) return;
    const b=e.getBoundingClientRect(), x=Math.round(b.x+b.width/2), y=Math.round(b.y+b.height/2);
    if (e.contains(document.elementFromPoint(x,y))) return [x,y];`);
}
const draftText = (evaluate: Evaluate) => evaluate<string | undefined>(`return document.querySelector(${JSON.stringify(prompt)})?.textContent.trim()`);
async function selectThread(evaluate: Evaluate, row: string, click: (point: Point) => Promise<unknown>) {
  return until("thread row ready", async () => {
    for (const selector of [setup, picker, row]) {
      const location = await point(evaluate, selector);
      if (!location) continue;
      await click(location);
      if (selector === row) return location;
      break;
    }
  });
}
async function install(evaluate: Evaluate, offerId: string) {
  assert.equal((await invoke(evaluate)<View>("desktop_update_install", { offerId })).operation?.phase, "downloading");
}
async function noAttempt(journal: string) {
  async function scan(dir: string) {
    const entries = await readdir(dir, { withFileTypes: true }).catch(error => { if (error.code !== "ENOENT") throw error; return []; });
    for (const entry of entries) {
      const path = join(dir, entry.name);
      assert.notEqual(entry.name, "attempt.json", `Successful update left ${path}`);
      if (entry.isDirectory()) await scan(path);
    }
  }
  await scan(journal);
}

function socketEvaluator(root: string): Evaluate {
  return <T>(script: string) => {
    const { promise, resolve, reject } = Promise.withResolvers<T>();
    const socket = connect(join(root, "webview.sock"));
    socket.setTimeout(16_000, () => socket.destroy(new Error("WebView request deadline")));
    socket.on("connect", () => socket.write(JSON.stringify({ script }) + "\n"));
    let bytes = "";
    socket.on("data", chunk => {
      bytes += chunk.toString();
      if (bytes.length > 4 * 1024 * 1024) { socket.destroy(new Error("Oversized WebView response")); return; }
      if (!bytes.endsWith("\n")) return;
      socket.end();
      try { const result = JSON.parse(bytes); if (result.ok !== true) throw new Error(result.error); resolve(result.value); }
      catch (error) { reject(error); }
    });
    socket.on("end", () => { if (!bytes.endsWith("\n")) reject(new Error("Incomplete WebView response")); });
    socket.on("error", reject);
    return promise;
  };
}
const macClick = `function run(argv) {
  const system = Application('System Events');
  const app = system.applicationProcesses.whose({ unixId: Number(argv[0]) })()[0];
  if (!app) throw Error('Noli process has no application window');
  app.frontmost = true;
  delay(0.2);
  const [x, y] = app.windows[0].position();
  ObjC.import('CoreGraphics');
  const point = $.CGPointMake(x + Number(argv[1]), y + Number(argv[2]));
  for (const kind of [1, 2]) $.CGEventPost(0, $.CGEventCreateMouseEvent(null, kind, point, 0));
}`;
const clickMac = (pid: number, point: Point) => command(["osascript", "-l", "JavaScript", "-e", macClick, String(pid), ...point.map(String)], { timeout: 10_000 });
const macKeys = (lines: string[]) => command(["osascript", "-e", `tell application "System Events"\n${lines.join("\n")}\nend tell`], { timeout: 10_000 });

async function runMac(root: string, old: string, payload: string, version: string, origin: string, publicKey: string) {
  const env = await appEnv(root, origin, publicKey);
  const bundle = join(root, "Applications", "Noli.app"), executable = join(bundle, "Contents", "MacOS", "noli-app");
  const journal = join(env.HOME!, "Library", "Application Support", "codes.noli", "desktop-updates");
  const log = join(root, "app.log"), evaluate = socketEvaluator(root);
  const owned = async () => (await command(["ps", "eww", "-axo", "pid=,command="]))
    .split("\n").filter(line => `${line} `.includes(` NOLI_DATA_DIR=${env.NOLI_DATA_DIR} `))
    .map(line => Number(line.trim().split(/\s+/, 1)[0]));
  const signalOwned = async (signal: NodeJS.Signals) => {
    const pids = await owned();
    for (const pid of pids) try { process.kill(pid, signal); } catch (error) { if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error; }
    return pids.length;
  };
  await mkdir(join(root, "Applications"));
  await command(["ditto", old, bundle]);
  try {
    const appLog = await open(log, "a", 0o600);
    const child = (() => {
      try { return Bun.spawn([executable], { env, stdout: appLog.fd, stderr: appLog.fd, stdin: "ignore" }); }
      finally { void appLog.close(); }
    })();
    await until("baseline local bundle connection", () => localConnection(evaluate), 180_000);
    const offerId = await discover(evaluate, version, journal, origin);
    const row = await makeThread(evaluate, root, env);
    const location = await selectThread(evaluate, row, p => clickMac(child.pid, p));
    const composer = await until("composer ready", () => point(evaluate, prompt));
    const marker = `draft-survived-desktop-update-${crypto.randomUUID()}`;
    await clickMac(child.pid, composer);
    await macKeys([`keystroke "${marker}"`]);
    await until("unsent draft typed into WebView", async () => await draftText(evaluate) === marker ? true : undefined);
    await install(evaluate, offerId);
    assert.equal(await until("old macOS process exited", async () => child.exitCode ?? undefined, 240_000), 0);
    assertDownloaded(await feedCounts(origin));
    const extracted = join(root, "extracted");
    await mkdir(extracted);
    await command(["tar", "-xzf", payload, "-C", extracted]);
    await command(["diff", "-r", join(extracted, "Noli.app"), bundle]);
    const relaunched = await until("re-executed production app bundle", async () => {
      for (const pid of await owned()) {
        if (pid === child.pid) continue;
        if (await command(["ps", "-ww", "-p", String(pid), "-o", "command="]).catch(() => "") === executable) return pid;
      }
    }, 180_000);
    await until("production application and local server confirmed the update", async () =>
      (await readFile(log, "utf8")).replaceAll(/\x1b\[[0-9;]*m/g, "").split("\n").find(line =>
        line.includes("Desktop update confirmed") && line.includes(`version=${version} `) && line.includes(`server_version=${version}`)), 200_000);
    await noAttempt(journal);
    // The production bundle has no qualification socket. Observe its composer through native input.
    await until("production renderer restored the unsent draft", async () => {
      await clickMac(relaunched, location);
      await macKeys(["key code 53"]); // Dismiss any startup picker before selecting the row.
      await clickMac(relaunched, location);
      await clickMac(relaunched, composer);
      await command(["pbcopy"], { input: "qualification-clipboard-empty" });
      await macKeys(['keystroke "a" using command down', 'keystroke "c" using command down']);
      await Bun.sleep(100);
      return await command(["pbpaste"]) === marker ? true : undefined;
    });
  } catch (error) {
    console.error((await readFile(log, "utf8").catch(() => "")).slice(-12_000));
    throw error;
  } finally {
    if (await signalOwned("SIGTERM")) await Bun.sleep(1500);
    await signalOwned("SIGKILL");
  }
}

class Cdp {
  private id = 0;
  private pending = new Map<number, (response: { result: unknown; error?: object }) => void>();
  private constructor(private ws: WebSocket) {
    ws.onmessage = event => {
      const data = JSON.parse(String(event.data));
      this.pending.get(data.id)?.(data);
    };
  }
  static async connect(url: string) {
    const ws = new WebSocket(url);
    const opened = Promise.withResolvers<void>();
    ws.onopen = () => opened.resolve();
    ws.onerror = () => opened.reject(new Error("CDP connection failed"));
    const timeout = setTimeout(() => opened.reject(new Error("CDP connect deadline")), 5000);
    try { await opened.promise; return new Cdp(ws); }
    catch (error) { ws.close(); throw error; }
    finally { clearTimeout(timeout); }
  }
  async call<T = unknown>(method: string, params: object) {
    const key = ++this.id;
    const { promise, resolve, reject } = Promise.withResolvers<T>();
    assert.equal(this.ws.readyState, WebSocket.OPEN, `CDP closed before ${method}`);
    this.pending.set(key, response => response.error ? reject(new Error(JSON.stringify(response.error))) : resolve(response.result as T));
    const timeout = setTimeout(() => reject(new Error(`CDP deadline: ${method}`)), 15_000);
    try { this.ws.send(JSON.stringify({ id: key, method, params })); return await promise; }
    finally { clearTimeout(timeout); this.pending.delete(key); }
  }
  evaluate: Evaluate = async <T>(body: string) => {
    const value = await this.call<{ result: { value: T }; exceptionDetails?: object }>("Runtime.evaluate", {
      expression: `(async()=>{${body}})()`, returnByValue: true, awaitPromise: true,
    });
    if (value.exceptionDetails) throw new Error(JSON.stringify(value.exceptionDetails));
    return value.result.value;
  };
  click = async ([x, y]: Point) => {
    for (const type of ["mousePressed", "mouseReleased"]) await this.call("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
  };
  close() { this.ws.close(); }
}
async function windowsPort() {
  const listener = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response(null, { status: 404 }) });
  const port = listener.port;
  await listener.stop(true);
  assert(port);
  return port;
}
async function connectWindows(port: number, excluded?: string) {
  return until("WebView2 CDP target", async () => {
    const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(2000) })).json() as { type: string; webSocketDebuggerUrl?: string }[];
    const url = targets.find(t => t.type === "page" && t.webSocketDebuggerUrl && t.webSocketDebuggerUrl !== excluded)?.webSocketDebuggerUrl;
    if (url) return { url, cdp: await Cdp.connect(url) };
  }, 180_000);
}
async function runWindows({ old, origin, publicKey, version, git }: WindowsInputs) {
  const local = process.env.LOCALAPPDATA;
  assert(local, "Qualification requires a loaded, disposable Windows user profile");
  const installDir = join(local, "Noli"), executable = join(installDir, "noli-app.exe");
  const journal = join(local, "codes.noli", "desktop-updates");
  await assert.rejects(stat(installDir), { code: "ENOENT" }, "Windows qualification requires a clean per-user install");
  await assert.rejects(stat(journal), { code: "ENOENT" }, "Windows qualification requires a clean update journal");
  const root = await mkdtemp(join(process.cwd(), "up-"));
  let cdp: Cdp | undefined;
  try {
    const port = await windowsPort(), webview = join(root, "webview");
    const env = { ...await appEnv(root, origin, publicKey), WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`, WEBVIEW2_USER_DATA_FOLDER: webview };
    await command([old, "/S"], { timeout: 120_000 });
    await stat(executable);
    const child = Bun.spawn([executable], { cwd: installDir, env, stdout: "inherit", stderr: "inherit", stdin: "ignore" });
    const baseline = await connectWindows(port);
    cdp = baseline.cdp;
    await until("baseline local bundle connection", () => localConnection(baseline.cdp.evaluate), 180_000);
    const offerId = await discover(cdp.evaluate, version, journal, origin);
    const row = await makeThread(cdp.evaluate, root, env, git);
    await selectThread(cdp.evaluate, row, cdp.click);
    const composer = await until("composer ready", () => point(baseline.cdp.evaluate, prompt));
    await cdp.click(composer);
    const marker = `draft-survived-desktop-update-${crypto.randomUUID()}`;
    await cdp.call("Input.insertText", { text: marker });
    await until("unsent draft typed into WebView", async () => await draftText(baseline.cdp.evaluate) === marker ? true : undefined);
    await install(cdp.evaluate, offerId);
    assert.equal(await until("old Windows process exited", async () => child.exitCode ?? undefined, 240_000), 0);
    assertDownloaded(await feedCounts(origin));
    cdp.close();
    const relaunched = await connectWindows(port, baseline.url);
    cdp = relaunched.cdp;
    await until("production installer relaunched app and bundled server", async () => {
      const state = await invoke(relaunched.cdp.evaluate)<View>("desktop_update_state");
      if (state.current_version !== version || state.completed?.version !== version) return;
      return localConnection(relaunched.cdp.evaluate, version);
    }, 200_000);
    await noAttempt(journal);
    await selectThread(cdp.evaluate, row, cdp.click);
    await until("production renderer restored the unsent draft", async () => await draftText(relaunched.cdp.evaluate) === marker ? true : undefined);
  } catch (error) {
    console.error("UI at failure:", await cdp?.evaluate("return document.body.innerText").catch(String));
    throw error;
  } finally {
    cdp?.close();
    const uninstall = join(installDir, "uninstall.exe");
    try {
      // The relaunched app isn't a child of Bun. Match this installation and its
      // isolated WebView profile, including the app-owned bundled server. Each
      // cleanup step runs independently and never masks the qualification error.
      await command(["powershell.exe", "-NoProfile", "-Command", `
        Get-CimInstance Win32_Process | Where-Object {
          $_.ProcessId -ne $PID -and (
            $_.ExecutablePath -like ($env:NOLI_QUALIFICATION_INSTALL + '\\*') -or
            $_.ExecutablePath -like ($env:NOLI_QUALIFICATION_DIR + '\\*') -or
            $_.ExecutablePath -like ($env:NOLI_QUALIFICATION_JOURNAL + '\\*') -or
            ($_.Name -eq 'msedgewebview2.exe' -and $_.CommandLine -like ('*' + $env:NOLI_QUALIFICATION_DIR + '*'))
          )
        } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }`], { env: {
          ...process.env, NOLI_QUALIFICATION_INSTALL: installDir, NOLI_QUALIFICATION_DIR: root, NOLI_QUALIFICATION_JOURNAL: journal,
        }, timeout: 30_000 }).catch(error => console.error("Process cleanup failed:", error));
      if (await Bun.file(uninstall).exists()) await command([uninstall, "/S"], { timeout: 120_000 }).catch(error => console.error("Uninstall failed:", error));
    } finally {
      await rm(journal, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
      await rm(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    }
  }
}

async function qualify(old: string, candidate: string, version: string, target: string, report: string) {
  assert(/^\d+\.\d+\.\d+$/.test(version), "Qualification requires a stable release version");
  const mac = process.platform === "darwin";
  const suffix = target === "darwin-aarch64-app" && mac && process.arch === "arm64" ? "aarch64.app.tar.gz"
    : target === "darwin-x86_64-app" && mac && process.arch === "x64" ? "x86_64.app.tar.gz"
    : target === "windows-x86_64-nsis" && process.platform === "win32" && process.arch === "x64" ? "x64-setup.exe" : null;
  assert(suffix, "Qualification must run natively on the target architecture");
  const asset = `Noli_${version}_${suffix}`, tag = `v${version}`, tagPath = `/web/${repo}/releases/download/${tag}`;
  assert.equal(basename(candidate), asset, "Expected the canonical release asset name");
  const root = await realpath(await mkdtemp(mac ? "/tmp/noli-up-" : join(tmpdir(), "noli-up-")));
  const assets = join(root, "assets"), payload = join(assets, asset), manifest = join(assets, manifestName);
  const counts: FeedCounts = { apiRequests: 0, payloadRequests: 0, downloads: 0 };
  let release: object | undefined;
  let feedError: unknown;
  const feed = Bun.serve({ hostname: "127.0.0.1", port: 0, idleTimeout: 0, fetch(request) {
    try {
      const path = new URL(request.url).pathname;
      // Harness-only observation; the updater never calls this route.
      if (path === "/qualification/status") return Response.json(counts);
      assert(!request.headers.has("authorization"), "Updater leaked an authorization header");
      assert(/^Noli\//.test(request.headers.get("user-agent") ?? ""), "Missing anonymous product user-agent");
      if (path === `/api/repos/${repo}/releases/latest` && release) { counts.apiRequests++; return Response.json(release); }
      if (path === `${tagPath}/${manifestName}`) return new Response(Bun.file(manifest));
      if (path === `${tagPath}/${asset}`) { counts.payloadRequests++; return new Response(null, { status: 302, headers: { Location: "/asset" } }); }
      if (path === "/asset") { counts.downloads++; return new Response(Bun.file(payload).stream(), { headers: { "content-type": "application/octet-stream" } }); }
      return new Response("Not found", { status: 404 });
    } catch (error) { feedError ??= error; return new Response(String(error), { status: 500 }); }
  } });
  try {
    const origin = `http://127.0.0.1:${feed.port}`, published = new Date().toISOString();
    await mkdir(assets);
    const sha = await digest(candidate);
    if (!mac) assert.notEqual(await digest(old), sha, "Baseline and candidate installers are identical");
    await copyFile(candidate, payload);
    const key = join(root, "test.key"), env = cleanEnv();
    await command(["bun", "run", "tauri", "signer", "generate", "--ci", "--write-keys", key], { env });
    await command(["bun", "run", "tauri", "signer", "sign", "--private-key-path", key, "--password", "", "--app-version", version, payload], { env });
    const publicKey = (await readFile(`${key}.pub`, "utf8")).trim();
    await command(["cargo", "run", "--quiet", "-p", "noli-update-manifest", "--", "build", "--version", version, "--tag", tag, "--assets", assets,
      "--public-key", publicKey, "--qualification-target", target, "--qualification-web", `${origin}/web`, "--published-at", published, "--out", manifest], { env });
    assert.equal((await Bun.file(manifest).json()).platforms[target].sha256, sha, "Manifest and production payload bytes differ");
    release = { tag_name: tag, draft: false, prerelease: false, published_at: published, html_url: `${origin}/web/${repo}/releases/tag/${tag}`, assets:
      await Promise.all([manifestName, asset].map(async name => ({ name, size: (await stat(join(assets, name))).size, state: "uploaded", browser_download_url: `${origin}${tagPath}/${name}` }))), };
    if (mac) {
      await runMac(root, old, payload, version, origin, publicKey);
    } else {
      const config = join(root, "windows.json");
      await writeFile(config, JSON.stringify({ old, origin, publicKey, version }));
      console.log(await command(["pwsh", "-NoProfile", "-File", resolve("../.github/workflows/qualify-windows-release-user.ps1"), "-Config", config], { timeout: 960_000 }));
    }
    if (feedError) throw feedError;
    assertDownloaded(counts);
    assert.equal(await digest(candidate), sha, "Qualification modified the production payload");
    await writeFile(report, JSON.stringify({ target, asset, sha256: sha, result: "passed" }) + "\n", { flag: "wx" });
    console.log(`Qualified ${asset} (${sha})`);
  } catch (error) {
    throw feedError ?? error;
  } finally {
    feed.stop(true);
    await rm(root, { recursive: true, force: true });
  }
}

const { values } = parseArgs({ options: { old: { type: "string" }, new: { type: "string" }, version: { type: "string" }, target: { type: "string" }, report: { type: "string" }, "windows-user-config": { type: "string" } } });
if (process.platform === "win32" && values["windows-user-config"]) {
  await runWindows(await Bun.file(values["windows-user-config"]).json());
} else {
  const { old, new: candidate, version, target, report } = values;
  assert(old && candidate && version && target && report, "Expected --old <qualification package> --new <production payload> --version <X.Y.Z> --target <platform> --report <file>");
  if (process.platform === "win32") assert(process.env.NOLI_SMOKE_ROOT, "Create the disposable standard smoke account first");
  await qualify(resolve(old), resolve(candidate), version, target, resolve(report));
}
