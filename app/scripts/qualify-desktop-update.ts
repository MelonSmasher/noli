#!/usr/bin/env bun
// From app/: bun scripts/qualify-desktop-update.ts --old <older qualification AppImage>
//   --new <unmodified production AppImage> --version <X.Y.Z>
//   --target <linux-x86_64-appimage|linux-aarch64-appimage> --report <report.json>
// Needs the app's Tauri CLI, Cargo, Xvfb/xauth, xdotool, xclip, dbus-run-session,
// and git. In a container without FUSE, run with APPIMAGE_EXTRACT_AND_RUN=1.
// Runs an isolated X11 desktop under a private XDG/HOME and dynamically generates a test key.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import { copyFile, chmod, mkdir, mkdtemp, open, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import { connect } from "node:net";
import { basename, join, resolve } from "node:path";
import { parseArgs } from "node:util";

const usage = `Usage: bun scripts/qualify-desktop-update.ts --old <qualification.AppImage> --new <production.AppImage>\n  --version <X.Y.Z> --target <linux-x86_64-appimage|linux-aarch64-appimage> --report <report.json>`;
const { values } = parseArgs({ options: { old: { type: "string" }, new: { type: "string" }, version: { type: "string" }, target: { type: "string" }, report: { type: "string" }, help: { type: "boolean", short: "h" } } });
if (values.help) { console.log(usage); process.exit(0); }
const { old, new: candidate, version, target, report } = values;
assert(old && candidate && version && target && report, usage);
assert(process.platform === "linux" && /^\d+\.\d+\.\d+$/.test(version), "Linux qualification requires a stable release version");
const suffix = target === "linux-x86_64-appimage" ? "amd64" : target === "linux-aarch64-appimage" ? "aarch64" : null;
assert(suffix && (suffix === "amd64" ? process.arch === "x64" : process.arch === "arm64"), "Qualification must run natively on the target architecture");
if (process.env.NOLI_UPDATE_QUALIFICATION_XVFB !== "1") {
  const nested = Bun.spawn(["xvfb-run", "-a", "-s", "-screen 0 1440x1000x24", "dbus-run-session", "--", process.execPath, ...process.argv.slice(1)], {
    env: { ...process.env, NOLI_UPDATE_QUALIFICATION_XVFB: "1" }, stdout: "inherit", stderr: "inherit", stdin: "inherit",
  });
  process.exit(await nested.exited);
}

const root = await mkdtemp("/tmp/noli-up-"); // Keep the server's Unix socket path short.
const appimage = join(root, "Noli.AppImage"), data = join(root, "data"), log = join(root, "app.log");
const journal = join(root, `.${basename(appimage)}.noli-update`);
const assets = join(root, "assets"), asset = `Noli_${version}_${suffix}.AppImage`, payload = join(assets, asset);
const scratchEnv: Record<string, string | undefined> = {
  ...process.env,
  HOME: join(root, "home"), XDG_DATA_HOME: join(root, "xdg-data"), XDG_CACHE_HOME: join(root, "xdg-cache"),
  XDG_CONFIG_HOME: join(root, "xdg-config"), XDG_RUNTIME_DIR: join(root, "xdg-runtime"), XDG_SESSION_TYPE: "x11", GDK_BACKEND: "x11",
  NOLI_QUALIFICATION_DIR: root, NOLI_DATA_DIR: data, NOLI_SERVER_DIR: join(root, "server"),
  NOLI_SECRET_STORE: "file",
  NOLI_SERVER_BUNDLE_DIR: undefined, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null", GIT_TERMINAL_PROMPT: "0",
  RUST_LOG: "info,reqwest=off", APPDIR: undefined, APPIMAGE: undefined,
};
for (const key of Object.keys(scratchEnv)) if (key.startsWith("TAURI_SIGNING_") || key.startsWith("TAURI_PRIVATE_KEY")) delete scratchEnv[key];

async function command(args: string[], options: { cwd?: string; env?: typeof scratchEnv } = {}): Promise<string> {
  const child = Bun.spawn(args, { ...options, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const timer = setTimeout(() => child.kill("SIGKILL"), 600_000);
  try {
    const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    assert.equal(code, 0, `${args[0]} ${args[1] ?? ""}: ${err}\n${out}`);
    return out.trim();
  } finally { clearTimeout(timer); }
}
async function until<T>(name: string, check: () => Promise<T | undefined>, ms = 90_000): Promise<T> {
  let last: unknown;
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    try { const value = await check(); if (value !== undefined) return value; } catch (error) { last = error; }
    await Bun.sleep(200);
  }
  throw new Error(`${name} deadline: ${String(last ?? "condition not met")}`);
}
function evaluate<T>(script: string): Promise<T> {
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
}
const invoke = <T>(name: string, args = {}) => evaluate<T>(`return window.__TAURI_INTERNALS__.invoke(${JSON.stringify(name)},${JSON.stringify(args)})`);
async function digest(path: string): Promise<string> {
  const sha = createHash("sha256");
  for await (const chunk of createReadStream(path)) sha.update(chunk);
  return sha.digest("hex");
}
const repo = "MelonSmasher/noli", tag = `v${version}`, manifestName = "noli-updater.json";
const manifest = join(assets, manifestName), published = new Date().toISOString();
const tagPath = `/web/${repo}/releases/download/${tag}`;
let apiRequests = 0, payloadRequests = 0, release: object | undefined;
const feed = Bun.serve({ hostname: "127.0.0.1", port: 0, idleTimeout: 0, fetch(request) {
  assert(!request.headers.has("authorization"), "Updater leaked an authorization header");
  assert(/^Noli\//.test(request.headers.get("user-agent") ?? ""), "Missing anonymous product user-agent");
  const path = new URL(request.url).pathname;
  if (path === `/api/repos/${repo}/releases/latest` && release) { apiRequests++; return Response.json(release); }
  if (path === `${tagPath}/${manifestName}`) return new Response(Bun.file(manifest));
  if (path === `${tagPath}/${asset}`) { payloadRequests++; return new Response(null, { status: 302, headers: { Location: "/asset" } }); }
  if (path === "/asset") return new Response(Bun.file(payload).stream(), { headers: { "content-type": "application/octet-stream" } });
  return new Response("Not found", { status: 404 });
} });
const origin = `http://127.0.0.1:${feed.port}`;
const owned = async (): Promise<number[]> => {
  const pids = await readdir("/proc");
  return (await Promise.all(pids.filter(pid => /^\d+$/.test(pid)).map(async pid => {
    try { if ((await readFile(`/proc/${pid}/environ`, "utf8")).split("\0").includes(`NOLI_DATA_DIR=${data}`)) return Number(pid); }
    catch { /* Process exited or belongs to another user. */ }
  }))).filter((pid): pid is number => pid !== undefined);
};
const xdo = (...args: string[]) => command(["xdotool", ...args], { env: scratchEnv });
const mainWindow = async (excluded?: number) => {
  const pids = await owned();
  const ids = (await xdo("search", "--onlyvisible", "--name", "^Noli$")).split(/\s+/);
  for (const id of ids) {
    const pid = Number(await xdo("getwindowpid", id));
    if (pid !== excluded && pids.includes(pid)) return { id, pid };
  }
};
interface View { current_version: string; install: { kind: string }; checking: boolean; offer: null | { id: string; version: string; self_install: boolean }; operation: null | { phase: string }; check_error: null | { message: string } }

try {
  for (const path of [scratchEnv.HOME!, scratchEnv.XDG_DATA_HOME!, scratchEnv.XDG_CACHE_HOME!, scratchEnv.XDG_CONFIG_HOME!, scratchEnv.XDG_RUNTIME_DIR!, assets, data]) await mkdir(path, { mode: 0o700 });
  await writeFile(join(root, "disposable"), "noli-qualification-v1\n", { mode: 0o600 });
  assert.equal(basename(candidate), asset, "Production AppImage must have its canonical release asset name");
  await copyFile(old, appimage); await chmod(appimage, 0o700);
  await copyFile(candidate, payload);
  const sha = await digest(candidate);
  assert.notEqual(await digest(appimage), sha, "Baseline must be a distinct older package");
  const key = join(root, "test.key");
  const signingEnv = { ...process.env };
  for (const key of Object.keys(signingEnv)) if (key.startsWith("TAURI_SIGNING_") || key.startsWith("TAURI_PRIVATE_KEY")) delete signingEnv[key];
  await command(["bun", "run", "tauri", "signer", "generate", "--ci", "--write-keys", key], { env: signingEnv });
  await command(["bun", "run", "tauri", "signer", "sign", "--private-key-path", key, "--password", "", "--app-version", version, payload], { env: signingEnv });
  const publicKey = (await readFile(`${key}.pub`, "utf8")).trim();
  await command(["cargo", "run", "--quiet", "-p", "noli-update-manifest", "--", "build", "--version", version, "--tag", tag, "--assets", assets,
    "--public-key", publicKey, "--qualification-target", target, "--qualification-web", `${origin}/web`, "--published-at", published, "--out", manifest]);
  const manifestData = await Bun.file(manifest).json();
  assert.equal(manifestData.platforms[target].sha256, sha, "Manifest and production payload bytes differ");
  release = { tag_name: tag, draft: false, prerelease: false, published_at: published, html_url: `${origin}/web/${repo}/releases/tag/${tag}`, assets:
    await Promise.all([manifestName, asset].map(async name => ({ name, size: (await stat(join(assets, name))).size, state: "uploaded", browser_download_url: `${origin}${tagPath}/${name}` }))), };
  const logFile = await open(log, "a", 0o600);
  const child = (() => {
    try {
      return Bun.spawn([appimage], { env: { ...scratchEnv, NOLI_UPDATE_QUALIFICATION_API: `${origin}/api`,
        NOLI_UPDATE_QUALIFICATION_WEB: `${origin}/web`, NOLI_UPDATE_QUALIFICATION_PUBKEY: publicKey }, stdout: logFile.fd, stderr: logFile.fd, stdin: "ignore" });
    } finally { void logFile.close(); }
  })();
  const baselineWindow = await until("baseline AppImage window", () => mainWindow());
  await until("baseline local bundle connection", async () => {
    const machines = await invoke<{ machine: { id: string }; state: { state: string } }[]>("client_machines");
    return machines.some(m => m.machine.id === "local" && m.state.state === "connected") ? true : undefined;
  }, 180_000);
  const checked = await invoke<View>("desktop_update_check");
  assert(checked.checking);
  const state = await until("anonymous discovery of writable AppImage target", async () => {
    const state = await invoke<View>("desktop_update_state");
    if (state.check_error) throw new Error(state.check_error.message);
    return !state.checking && state.offer?.self_install ? state : undefined;
  });
  assert.notEqual(state.current_version, version);
  assert.equal(state.install.kind, "self"); assert.equal(state.offer?.version, version);
  assert(apiRequests > 0); assert.equal(payloadRequests, 0, "Discovery must not fetch the image");
  await assert.rejects(stat(journal), { code: "ENOENT" }, "Discovery must not create an update journal");

  const project = join(root, "qualification-project");
  await mkdir(project);
  for (const args of [["init", "--initial-branch=main"], ["-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false", "-c", "user.name=Qualification", "-c", "user.email=qualification@example.invalid", "commit", "--allow-empty", "-m", "Qualification"]]) {
    await command(["git", ...args], { cwd: project, env: scratchEnv });
  }
  const created = await invoke<{ result: { thread: { id: string } } }>("client_call", { machineId: "local", call: { command: {
    command: "projects.add", source: { kind: "local_folder", path: project, create: false },
    settings: { approval: "never", model: null, thinking: "off", profile: null, prewalk: { enabled: false } },
  }, expected: null } });
  const row = `[data-thread-key="local/${created.result.thread.id}"] .row-hit`;
  const prompt = '.thread .composer-slot .prompt-input[contenteditable="true"]';
  const location = await until("local thread row", () => evaluate<[number, number] | undefined>(`
    const setup=document.querySelector('dialog.omp-setup[open]'); if(setup){setup.querySelector('footer button')?.click();return;}
    const picker=document.querySelector('dialog[aria-label="Choose a project"][open]'); if(picker){picker.querySelector('button[aria-label="Close project picker"]')?.click();return;}
    const row=document.querySelector(${JSON.stringify(row)}); if(!row)return;
    const b=row.getBoundingClientRect(); row.click(); return [Math.round(b.x+b.width/2),Math.round(b.y+b.height/2)];`));
  // No spaces: WebKit stores typed spaces in the contenteditable composer as NBSP.
  const marker = `draft-survived-desktop-update-${crypto.randomUUID()}`;
  const composer = await until("real composer ready", () => evaluate<[number, number] | undefined>(`
    const prompt=document.querySelector(${JSON.stringify(prompt)}); if (!prompt || prompt.textContent.trim()) return;
    const b=prompt.getBoundingClientRect(); prompt.focus(); return [Math.round(b.x+b.width/2),Math.round(b.y+b.height/2)];`));
  await xdo("windowfocus", "--sync", baselineWindow.id, "mousemove", "--window", baselineWindow.id, ...composer.map(String), "click", "1");
  await xdo("type", "--clearmodifiers", "--delay", "1", marker);
  await until("unsent draft typed into WebView", async () => await evaluate(`return document.querySelector(${JSON.stringify(prompt)})?.textContent.trim()`) === marker ? true : undefined);
  const accepted = await invoke<View>("desktop_update_install", { offerId: state.offer!.id });
  assert.equal(accepted.operation?.phase, "downloading");
  assert.equal(await until("old AppImage exited", async () => child.exitCode ?? undefined, 240_000), 0);
  assert.equal(payloadRequests, 1, "An update must fetch the AppImage exactly once");
  assert.equal(await digest(appimage), sha, "Installed bytes differ from exact production payload");
  assert.equal(await digest(candidate), sha, "Qualification modified the production payload");
  const relaunched = await until("re-executed outer production AppImage window", () => mainWindow(baselineWindow.pid), 180_000);
  await until("application and bundled local server reported the production version", async () => {
    const confirmed = (await readFile(log, "utf8")).replaceAll(/\x1b\[[0-9;]*m/g, "").split("\n").find(line => line.includes("Desktop update confirmed") && line.includes(`version=${version} `) && line.includes(`server_version=${version}`));
    return confirmed || undefined;
  }, 200_000);
  await assert.rejects(stat(journal), { code: "ENOENT" }, "Successful confirmation must remove the empty update journal");
  // The production image intentionally has no qualification socket. Use real
  // X11 user input and the clipboard to observe its restored composer text.
  await xdo("windowfocus", "--sync", relaunched.id);
  await until("production renderer restored the unsent draft", async () => {
    await xdo("key", "Escape", "mousemove", "--window", relaunched.id, ...location.map(String), "click", "1");
    await Bun.sleep(300);
    await xdo("mousemove", "--window", relaunched.id, ...composer.map(String), "click", "1", "key", "ctrl+a", "ctrl+c");
    const clip = await command(["timeout", "2", "xclip", "-selection", "clipboard", "-out"], { env: scratchEnv });
    return clip === marker ? true : undefined;
  });
  await writeFile(resolve(report), JSON.stringify({ target, asset, sha256: sha, result: "passed" }) + "\n", { flag: "wx" });
  console.log(`Qualified ${asset} (${sha})`);
} catch (error) {
  console.error((await readFile(log, "utf8").catch(() => "")).slice(-12_000));
  throw error;
} finally {
  feed.stop(true);
  for (const pid of await owned()) { try { process.kill(pid, "SIGTERM"); } catch { /* already exited */ } }
  for (let i = 0; i < 20 && (await owned()).length; i++) await Bun.sleep(100);
  for (const pid of await owned()) { try { process.kill(pid, "SIGKILL"); } catch { /* already exited */ } }
  await rm(root, { recursive: true, force: true });
}
