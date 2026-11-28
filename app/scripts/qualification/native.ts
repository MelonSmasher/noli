// Packaged-app responsiveness qualification: cold start + long idle of a
// packaged Noli (Linux AppImage or macOS Noli.app) in a scratch HOME, sampling
// per-role CPU/RSS of the whole process tree every second.
//
// bun app/scripts/qualification/native.ts --app <AppImage | Noli.app> --out <report.json>
//   [--idle-ms 600000] [--startup-timeout-ms 120000] [--label name]
//   [--pipeline-url URL] [--git-sha SHA] [--artifact <distributable to hash>]
//
// Safety: application data is redirected to a disposable scratch directory.
// macOS malloc stack logging may also create OS-managed files in /private/tmp;
// no unsupported environment variable is treated as log isolation. On Linux the
// app gets a private D-Bus session so uniqueness cannot activate an
// already-running Noli. Only PIDs this script started (and their descendants)
// are ever signalled.
//
// Not measurable here: in-webview frame timing, input latency, long tasks.
// Those need instrumentation inside the WebView (devtools/inspector), which a
// packaged release build does not expose non-invasively.

import { createHash } from "node:crypto";
import { createReadStream, existsSync, lstatSync, readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { copyFile, mkdtemp, mkdir, open, rm, writeFile } from "node:fs/promises";
import { request } from "node:http";
import os from "node:os";
import { basename, join, resolve } from "node:path";
import type { Subprocess } from "bun";
import { dlopen, ptr } from "bun:ffi";
import { nativeFailures, type NativeSampling } from "./checks";
import { insideDirectory, linuxScratchEnvironment, macScratchSandbox, privateBusConfig } from "./native-isolation";
import { startLinuxAudio } from "./native-audio";
import { allocationCommand, ALLOCATION_MAX_BYTES } from "./native-allocation";

type Role = "shell" | "webview" | "gpu" | "network" | "server" | "other";
const ROLES: Role[] = ["shell", "webview", "gpu", "network", "server", "other"];
const BUSY_PERCENT = 50;

function parseArgs() {
  const args = new Map<string, string>();
  const argv = process.argv.slice(2);
  for (let i = 0; i < argv.length; i += 2) {
    const key = argv[i];
    const value = argv[i + 1];
    if (!key?.startsWith("--") || value === undefined) throw new Error(`Bad argument near ${key ?? "<end>"}`);
    args.set(key.slice(2), value);
  }
  const app = args.get("app");
  const out = args.get("out");
  if (!app || !out) throw new Error("Usage: native.ts --app <AppImage|Noli.app> --out <report.json> [--idle-ms N] [--startup-timeout-ms N] [--label s] [--pipeline-url URL] [--git-sha SHA] [--artifact path] [--campaign-script path] [--shell-profile native|none] [--allocation-preload Linux-library.so] [--allocation-profiler leaks]");
  const number = (key: string, fallback: number) => {
    const raw = args.get(key);
    if (raw === undefined) return fallback;
    const n = Number(raw);
    if (!Number.isFinite(n) || n < 0) throw new Error(`--${key} must be a non-negative number`);
    return n;
  };
  const shellProfile = args.get("shell-profile") ?? "native";
  if (shellProfile !== "native" && shellProfile !== "none") throw new Error("--shell-profile must be native or none");
  return {
    app: realpathSync(resolve(app)),
    out: resolve(out),
    idleMs: number("idle-ms", 600_000),
    startupTimeoutMs: number("startup-timeout-ms", 120_000),
    label: args.get("label") ?? os.hostname().split(".")[0]!,
    pipelineUrl: args.get("pipeline-url") ?? null,
    gitSha: args.get("git-sha") ?? null,
    artifact: args.get("artifact") ? realpathSync(resolve(args.get("artifact")!)) : null,
    campaignScript: args.get("campaign-script") ? realpathSync(resolve(args.get("campaign-script")!)) : null,
    shellProfile,
    allocationPreload: args.get("allocation-preload") ? realpathSync(resolve(args.get("allocation-preload")!)) : null,
    dictationFixture: args.get("dictation-fixture") ? realpathSync(resolve(args.get("dictation-fixture")!)) : resolve(import.meta.dir, "../../src-tauri/tests/fixtures/qualification-speech.wav"),
    allocationInterpreter: args.get("allocation-interpreter") ? realpathSync(resolve(args.get("allocation-interpreter")!)) : null,
    allocationProfiler: args.get("allocation-profiler") ?? null,
  };
}

const sleep = (ms: number) => Bun.sleep(ms);
function run(cmd: string[], env?: Record<string, string>): string {
  const r = Bun.spawnSync(cmd, { stdout: "pipe", stderr: "pipe", env });
  return r.exitCode === 0 ? r.stdout.toString().trim() : "";
}
async function sha256(path: string): Promise<string> {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(path)) hash.update(chunk as Buffer);
  return hash.digest("hex");
}
function duBytes(path: string): number | null {
  if (!existsSync(path)) return null;
  let total = 0;
  const walk = (p: string) => {
    const s = lstatSync(p, { throwIfNoEntry: false });
    if (!s) return;
    if (s.isDirectory()) for (const e of readdirSync(p)) walk(join(p, e));
    else total += s.size;
  };
  walk(path);
  return total;
}
function percentile(values: number[], p: number): number {
  if (values.length === 0) return 0;
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(p * sorted.length) - 1))]!;
}
const round = (n: number, d = 1) => Math.round(n * 10 ** d) / 10 ** d;

// ---------- process sampling ----------
interface OwnedProc { key: string; pid: number; start: string; name: string; role: Role }
interface Proc extends OwnedProc { ppid: number; cpuMs: number; rssBytes: number }

function roleOf(name: string, shellPid: number, pid: number): Role {
  if (pid === shellPid) return "shell";
  if (/WebKitWebProces|WebKit\.WebContent/.test(name)) return "webview";
  if (/WebKitGPUProces|WebKit\.GPU/.test(name)) return "gpu";
  if (/WebKitNetworkPr|WebKit\.Networking/.test(name)) return "network";
  if (/noli-server/.test(name)) return "server";
  return "other";
}

const LINUX_TICK_MS = 1000 / Number(run(["getconf", "CLK_TCK"]) || "100");
const LINUX_PAGE = Number(run(["getconf", "PAGESIZE"]) || "4096");

function linuxTable(metrics = false): Map<number, { ppid: number; name: string; cpuMs: number; rss: number; start: string }> {
  const table = new Map<number, { ppid: number; name: string; cpuMs: number; rss: number; start: string }>();
  for (const entry of readdirSync("/proc")) {
    if (!/^\d+$/.test(entry)) continue;
    let stat: string;
    try { stat = readFileSync(`/proc/${entry}/stat`, "utf8"); } catch { continue; }
    const close = stat.lastIndexOf(")");
    const name = stat.slice(stat.indexOf("(") + 1, close);
    const f = stat.slice(close + 2).split(" ");
    table.set(Number(entry), {
      ppid: Number(f[1]), name,
      cpuMs: metrics ? (Number(f[11]) + Number(f[12])) * LINUX_TICK_MS : 0,
      rss: metrics ? Number(f[21]) * LINUX_PAGE : 0, start: f[19]!,
    });
  }
  return table;
}

function macPsTime(text: string): number {
  // [[dd-]hh:]mm:ss.ss
  let days = 0, rest = text;
  if (rest.includes("-")) { const [d, r] = rest.split("-"); days = Number(d); rest = r!; }
  const parts = rest.split(":").map(Number);
  let seconds = 0;
  for (const p of parts) seconds = seconds * 60 + p;
  return (days * 86400 + seconds) * 1000;
}
// Darwin proc_bsdinfo is 136 bytes: PID/PPID/UID at 12/16/20,
// and 64-bit start seconds/microseconds at 120/128. PROC_PIDTBSDINFO=3.
// These fields are defined by sys/proc_info.h, not ps's second-rounded lstart.
const macProc = process.platform === "darwin" ? dlopen("/usr/lib/libproc.dylib", {
  proc_pidinfo: { args: ["i32", "i32", "u64", "ptr", "i32"], returns: "i32" },
}) : null;
const macBirthBytes = macProc ? new Uint8Array(136) : null;
const macBirthView = macBirthBytes ? new DataView(macBirthBytes.buffer) : null;
function macBirth(pid: number) {
  if (!macProc || !macBirthBytes || !macBirthView || macProc.symbols.proc_pidinfo(pid, 3, 0, ptr(macBirthBytes), 136) !== 136) return null;
  if (macBirthView.getUint32(12, true) !== pid || macBirthView.getUint32(20, true) !== process.getuid?.()) return null;
  return { ppid: macBirthView.getUint32(16, true), start: `${macBirthView.getBigUint64(120, true)}:${macBirthView.getBigUint64(128, true)}` };
}

function macTable(metrics = false): Map<number, { ppid: number; name: string; cpuMs: number; rss: number; start: string }> {
  const table = new Map<number, { ppid: number; name: string; cpuMs: number; rss: number; start: string }>();
  const out = run(["ps", "-axo", metrics ? "pid=,ppid=,time=,rss=,comm=" : "pid=,ppid=,comm="], { LC_ALL: "C", PATH: "/usr/bin:/bin" });
  for (const line of out.split("\n")) {
    const m = metrics
      ? /^\s*(\d+)\s+(\d+)\s+(\S+)\s+(\d+)\s+(.*)$/.exec(line)
      : /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line);
    if (!m) continue;
    const identity = macBirth(Number(m[1]));
    if (!identity) continue;
    table.set(Number(m[1]), { ppid: identity.ppid, name: m[metrics ? 5 : 3]!, cpuMs: metrics ? macPsTime(m[3]!) : 0, rss: metrics ? Number(m[4]) * 1024 : 0, start: identity.start });
  }
  return table;
}
/** WebKit XPC services are launchd children (ppid 1); launchd's per-PID
 * domain for the app lists exactly the service instances it spawned. */
function macXpcPids(pid: number): Map<number, string> {
  const out = run(["launchctl", "print", `pid/${pid}`]);
  const pids = new Map<number, string>();
  for (const m of out.matchAll(/^\s+(\d+)\s+-\s+(com\.apple\.WebKit\.[A-Za-z]+)\.[0-9A-F-]{36}\s*$/gm)) {
    const n = Number(m[1]);
    if (n > 0) pids.set(n, m[2]!);
  }
  return pids;
}

function snapshot(shellPid: number, mac: boolean, ownedRoots?: OwnedProc[], metrics = false): Proc[] {
  const table = mac ? macTable(metrics) : linuxTable(metrics);
  const children = new Map<number, number[]>();
  for (const [pid, p] of table) {
    const list = children.get(p.ppid);
    if (list) list.push(pid); else children.set(p.ppid, [pid]);
  }
  const procs: Proc[] = [];
  const seen = new Set<number>();
  const add = (pid: number, nameOverride?: string) => {
    const p = table.get(pid);
    if (!p || seen.has(pid)) return;
    seen.add(pid);
    const name = nameOverride ?? p.name;
    procs.push({ key: `${pid}:${p.start}`, pid, start: p.start, ppid: p.ppid, name, cpuMs: p.cpuMs, rssBytes: p.rss, role: roleOf(name, shellPid, pid) });
  };
  const stack = ownedRoots ? ownedRoots.filter(p => !(mac && p.name.startsWith("com.apple.WebKit")) && table.get(p.pid)?.start === p.start).map(p => p.pid) : [shellPid];
  while (stack.length) {
    const pid = stack.pop()!;
    add(pid);
    for (const c of children.get(pid) ?? []) stack.push(c);
  }
  if (mac && (!ownedRoots || ownedRoots.some(p => p.pid === shellPid && table.get(shellPid)?.start === p.start))) for (const [pid, service] of macXpcPids(shellPid)) add(pid, service);
  return procs;
}

// ---------- platform launch ----------
// The same bounded descriptor GET used by noli-client's connection preparation.
function serverDescriptor(socket: string, timeout: number): Promise<Record<string, unknown> | null> {
  const { promise, resolve: resolveDescriptor } = Promise.withResolvers<Record<string, unknown> | null>();
  const req = request({ socketPath: socket, path: "/.well-known/noli/server", method: "GET", headers: { Host: "noli" } }, response => {
    const chunks: Buffer[] = [];
    let bytes = 0;
    response.on("data", (chunk: Buffer) => {
      bytes += chunk.length;
      if (bytes > 64 * 1024) { req.destroy(); resolveDescriptor(null); return; }
      chunks.push(chunk);
    });
    response.on("error", () => resolveDescriptor(null));
    response.on("end", () => {
      if (response.statusCode !== 200) { resolveDescriptor(null); return; }
      try {
        const value = JSON.parse(Buffer.concat(chunks).toString("utf8"));
        resolveDescriptor(value && typeof value === "object" && !Array.isArray(value) ? value : null);
      } catch { resolveDescriptor(null); }
    });
  });
  const timer = setTimeout(() => { req.destroy(); resolveDescriptor(null); }, timeout);
  req.on("error", () => resolveDescriptor(null));
  req.end();
  return promise.finally(() => clearTimeout(timer));
}

interface Launch {
  child: Subprocess;
  shell: OwnedProc;
  serverExecutable: string;
  serverEnv: Record<string, string>;
  windowVisible: () => boolean;
  startupSignal: string;
  display: string;
  cleanup: () => Promise<void>;
  webview: Record<string, string | null>;
  packageVersion: string | null;
  notes: string[];
}

function servingArgs(pid: number, mac: boolean): boolean {
  try {
    const args = mac ? run(["ps", "-p", String(pid), "-o", "args="], { LC_ALL: "C", PATH: "/usr/bin:/bin" }) : readFileSync(`/proc/${pid}/cmdline`, "utf8").replace(/\0/g, " ");
    return /(?:^|\s)serve(?:\s|$)/.test(args) && /(?:^|\s)--owner-stdin(?:\s|$)/.test(args);
  } catch { return false; }
}

async function freeXDisplay(): Promise<number> {
  for (let n = 99; n < 200; n++) if (!existsSync(`/tmp/.X11-unix/X${n}`) && !existsSync(`/tmp/.X${n}-lock`)) return n;
  throw new Error("No free X display number");
}
async function waitFor(check: () => boolean, ms: number, what: string) {
  const end = Date.now() + ms;
  while (!check()) { if (Date.now() > end) throw new Error(`Timed out waiting for ${what}`); await sleep(50); }
}

async function launchLinux(appImage: string, scratch: string, qualification = false, allocationPreload: string | null = null): Promise<Launch> {
  const notes: string[] = [];
  const extract = Bun.spawnSync([appImage, "--appimage-extract"], { cwd: scratch, stdout: "ignore", stderr: "pipe" });
  if (extract.exitCode !== 0) throw new Error(`AppImage extraction failed: ${extract.stderr.toString().trim()}`);
  const appdir = join(scratch, "squashfs-root");
  notes.push("AppImage extracted into scratch (--appimage-extract); startup timing excludes extraction and includes packaged AppRun hooks. See startup.signal for the exact executed launch path.");
  const helpers: { child: Subprocess; start: string }[] = [];
  const scratchEnv = linuxScratchEnvironment(scratch);
  if (qualification) scratchEnv.NOLI_QUALIFICATION_DIR = scratch;
  for (const key of ["HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "TMPDIR"]) await mkdir(scratchEnv[key]!, { recursive: true, mode: 0o700 });
  const audio = await startLinuxAudio(scratch);
  const cleanup = async () => {
    await audio.stop();
    let forced = false;
    for (const { child: h, start } of helpers.reverse()) {
      if (h.exitCode !== null || h.signalCode !== null) continue;
      if (!start || linuxTable().get(h.pid)?.start !== start) { forced = true; continue; }
      h.kill("SIGTERM");
      await Promise.race([h.exited, sleep(5000)]);
      if (h.exitCode === null && h.signalCode === null) {
        forced = true;
        if (linuxTable().get(h.pid)?.start === start) h.kill("SIGKILL");
      }
    }
    if (forced) throw new Error("Owned desktop infrastructure did not finish normal shutdown");
  };
  try {
  let display = process.env.DISPLAY ?? "";
  let displayKind: string;
  if (display) displayKind = `existing X display (${display})`;
  else {
    const n = await freeXDisplay();
    const xvfb = Bun.spawn(["Xvfb", `:${n}`, "-screen", "0", "1440x900x24", "-nolisten", "tcp"], { env: scratchEnv, stdout: "ignore", stderr: "ignore" });
    helpers.push({ child: xvfb, start: linuxTable().get(xvfb.pid)?.start ?? "" });
    await waitFor(() => existsSync(`/tmp/.X11-unix/X${n}`), 10_000, "Xvfb");
    display = `:${n}`;
    displayKind = "Xvfb 1440x900x24";
  }
  // Private session bus: the GtkApplication id must not resolve to a live Noli.
  const busPath = join(scratch, "dbus.sock");
  const busConfig = join(scratch, "dbus.conf");
  await writeFile(busConfig, privateBusConfig(busPath));
  const bus = Bun.spawn(["dbus-daemon", `--config-file=${busConfig}`, "--nofork", "--nopidfile"], { env: scratchEnv, stdout: "ignore", stderr: "ignore" });
  notes.push("Private D-Bus has no service directories or autoactivation; HOME/XDG/runtime and audio endpoints are scratch-only. ALSA default is a null sink.");
  helpers.push({ child: bus, start: linuxTable().get(bus.pid)?.start ?? "" });
  await waitFor(() => existsSync(busPath), 10_000, "private dbus-daemon");

  const libDir = join(appdir, "usr/lib");
  const webkitLib = readdirSync(libDir).find(n => n.startsWith("libwebkit2gtk-4.1.so")) ?? null;
  let webkitVersion: string | null = null;
  if (webkitLib) {
    // webkit_get_*_version() of the bundled library, read in a child so a
    // failed dlopen can't take down the harness.
    const probe = `import {dlopen} from "bun:ffi"; const s={returns:"u32",args:[]}; const l=dlopen(process.env.NOLI_Q_WEBKIT_LIB,{webkit_get_major_version:s,webkit_get_minor_version:s,webkit_get_micro_version:s}); console.log([l.symbols.webkit_get_major_version(),l.symbols.webkit_get_minor_version(),l.symbols.webkit_get_micro_version()].join("."))`;
    webkitVersion = run([process.execPath, "-e", probe], {
      PATH: process.env.PATH ?? "/usr/bin:/bin",
      // process.execPath may be a bun-based single binary that only acts as bun with this set.
      BUN_BE_BUN: "1",
      NOLI_Q_WEBKIT_LIB: join(libDir, webkitLib),
      LD_LIBRARY_PATH: `${libDir}:${join(libDir, "x86_64-linux-gnu")}`,
    }) || null;
  }
  const server = readdirSync(join(libDir, "Noli/servers")).find(n => n.startsWith("noli-server-"));
  const serverVersion = server ? run([join(libDir, "Noli/servers", server), "--version"]).replace(/^noli-server\s+/, "") || null : null;
  const fromName = /_(\d+\.\d+\.\d+[^_]*)_/.exec(basename(appImage))?.[1] ?? null;

  const env: Record<string, string> = {
    ...scratchEnv,
    DBUS_SESSION_BUS_ADDRESS: `unix:path=${busPath}`,
    DISPLAY: display,
    GDK_BACKEND: "x11",
    APPDIR: appdir,
  };
  // Never inherit the logged-in user's runtime directory or audio sockets.
  if (process.env.XAUTHORITY && displayKind.startsWith("existing")) env.XAUTHORITY = process.env.XAUTHORITY;

  Object.assign(env, audio.environment);
  notes.push("Linux media uses a private authenticated PulseAudio Unix socket and null sink, with no hardware modules or user audio connection.");
  let executable = [join(appdir, "AppRun")];
  if (allocationPreload) {
    env.NOLI_ALLOCATION_PRELOAD = allocationPreload;
    env.DUMP_HEAPTRACK_OUTPUT = join(scratch, "shell.heaptrack.raw");
    // AppRun's intermediate executables would consume/unset heaptrack's preload.
    // Source the packaged hooks, then preload only the actual packaged shell.
    executable = ["bash", "-c", 'set -e; source "$APPDIR/apprun-hooks/linuxdeploy-plugin-gstreamer.sh"; source "$APPDIR/apprun-hooks/linuxdeploy-plugin-gtk.sh"; export LD_LIBRARY_PATH="$APPDIR/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"; export LD_PRELOAD="$NOLI_ALLOCATION_PRELOAD"; exec "$APPDIR/usr/bin/noli-app"'];
    notes.push("Separate allocation-only launch: packaged AppRun hooks plus direct packaged shell with heaptrack preload. Intermediate AppRun.wrapped is bypassed; do not compare its startup/timing with ordinary runs. Heaptrack unsets preload before child processes.");
  }
  const child = Bun.spawn(executable, { cwd: allocationPreload ? join(appdir, "usr") : scratch, env, stdin: "ignore", stdout: Bun.file(join(scratch, "app.log")), stderr: Bun.file(join(scratch, "app.err.log")) });
  const pid = child.pid;
  const shellStart = linuxTable().get(pid)?.start ?? "";
  const xenv = { PATH: env.PATH!, DISPLAY: display, ...(env.XAUTHORITY ? { XAUTHORITY: env.XAUTHORITY } : {}) };
  return {
    child,
    shell: { key: `${pid}:${shellStart}`, pid, start: shellStart, name: join(appdir, "usr/bin/noli-app"), role: "shell" },
    serverExecutable: server ? join(libDir, "Noli/servers", server) : "",
    serverEnv: env,
    windowVisible: () => run(["xdotool", "search", "--onlyvisible", "--all", "--pid", String(pid), "--name", "^Noli$"], xenv) !== "",
    startupSignal: `xdotool: visible X window named 'Noli' with _NET_WM_PID == launched PID (${allocationPreload ? "allocation launcher sources packaged hooks and execs noli-app" : "AppRun execs AppRun.wrapped which execs noli-app"})`,
    display: displayKind,
    packageVersion: fromName ?? serverVersion,
    webview: { engine: "WebKitGTK (bundled in AppImage)", version: webkitVersion, library: webkitLib },
    notes,
    cleanup,
  };
  } catch (error) {
    await cleanup();
    throw error;
  }
}

async function launchMac(app: string, scratch: string, qualification = false, allocations = false): Promise<Launch> {
  const plist = join(app, "Contents/Info.plist");
  const key = (k: string) => run(["/usr/libexec/PlistBuddy", "-c", `Print :${k}`, plist]) || null;
  const executable = key("CFBundleExecutable");
  if (!executable) throw new Error("CFBundleExecutable missing from Info.plist");
  const env: Record<string, string> = {
    PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
    LANG: process.env.LANG ?? "en_US.UTF-8",
    USER: process.env.USER ?? "", LOGNAME: process.env.LOGNAME ?? "",
    HOME: scratch, CFFIXED_USER_HOME: scratch,
    TMPDIR: join(scratch, "tmp") + "/",
    NOLI_DATA_DIR: join(scratch, "data"),
    NOLI_SERVER_DIR: join(scratch, "srv"),
    // The scratch HOME has no login keychain; the default keychain store would
    // make noli-server refuse to start. File store keeps secrets in scratch.
    NOLI_SECRET_STORE: "file",
  };
  if (qualification) env.NOLI_QUALIFICATION_DIR = scratch;
  if (allocations) {
    env.MallocStackLogging = "full";
    env.MallocStackLoggingNoCompact = "1";
    // MallocStackLoggingDirectory is not supported on the qualified host:
    // logging still uses /private/tmp. Do not claim scratch isolation for it.
  }
  await mkdir(env.TMPDIR!, { recursive: true });
  const serversDir = join(app, "Contents/Resources/servers");
  const servers = readdirSync(serversDir).filter(n => n.startsWith("noli-server-"));
  if (servers.length !== 1) throw new Error("Bundle requires exactly one packaged server");
  const home = os.userInfo().homedir;
  if (insideDirectory(realpathSync(app), realpathSync(home))) throw new Error(`Copy the app outside ${home}: the isolation sandbox denies the real home, including a bundle stored there`);
  const sandbox = join(scratch, "isolation.sb");
  await writeFile(sandbox, macScratchSandbox(home));
  const child = Bun.spawn(["/usr/bin/sandbox-exec", "-f", sandbox, join(app, "Contents/MacOS", executable)], { cwd: scratch, env, stdin: "ignore", stdout: Bun.file(join(scratch, "app.log")), stderr: Bun.file(join(scratch, "app.err.log")) });
  const pid = child.pid;
  const shellStart = macBirth(pid)?.start ?? "";
  const jxa = join(scratch, "windows.js");
  await writeFile(jxa, `ObjC.import("CoreGraphics");
function run(a) {
  const l = ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly, $.kCGNullWindowID))) || [];
  return String(l.filter(function (w) { return w.kCGWindowOwnerPID === Number(a[0]) && w.kCGWindowLayer === 0; }).length);
}`);
  const windowCount = () => Number(run(["osascript", "-l", "JavaScript", jxa, String(pid)]) || "-1");
  const permitted = Number(run(["osascript", "-l", "JavaScript", jxa, "1"]) || "-1") >= 0;
  const notes = [
    "Launched the bundle executable directly (no LaunchServices/open) with HOME=CFFIXED_USER_HOME=scratch.",
    "NOLI_SECRET_STORE=file because the scratch HOME has no default keychain (keychain store aborts noli-server start).",
    "WebKit GPU/Networking/WebContent XPC services are children of launchd (ppid 1); attributed via `launchctl print pid/<app pid>` which lists the XPC service instances (com.apple.WebKit.<Service>.<UUID>) with live PIDs in the app's per-PID launchd domain.",
    ...(allocations ? ["Separate allocation-only launch uses MallocStackLogging=full and MallocStackLoggingNoCompact=1 for native shell history, not WebKit/server counts. OS malloc stack logs may live in /private/tmp; no unproven files are deleted."] : []),
  ];
  let startupSignal = "CGWindowListCopyWindowInfo (osascript JXA): on-screen layer-0 window owned by launched PID";
  let visible = () => windowCount() > 0;
  if (!permitted) {
    startupSignal = "first WebKit WebContent XPC instance listed for the app PID (window list not readable)";
    visible = () => [...macXpcPids(pid).values()].includes("com.apple.WebKit.WebContent");
  }
  return {
    child,
    shell: { key: `${pid}:${shellStart}`, pid, start: shellStart, name: join(app, "Contents/MacOS", executable), role: "shell" },
    serverExecutable: join(serversDir, servers[0]!),
    serverEnv: env,
    windowVisible: visible,
    startupSignal,
    display: "macOS WindowServer (logged-in GUI session)",
    packageVersion: key("CFBundleShortVersionString"),
    webview: {
      engine: "WKWebView (system WebKit)",
      version: run(["defaults", "read", "/System/Library/Frameworks/WebKit.framework/Resources/Info.plist", "CFBundleVersion"]) || null,
      safariVersion: run(["defaults", "read", "/Applications/Safari.app/Contents/Info.plist", "CFBundleShortVersionString"]) || null,
    },
    notes,
    cleanup: async () => {},
  };
}

// ---------- main ----------
async function main() {
  const opts = parseArgs();
  const mac = process.platform === "darwin";
  if (!mac && process.platform !== "linux") throw new Error(`Unsupported platform ${process.platform}`);
  if (mac && opts.allocationPreload) throw new Error("--allocation-preload is Linux-only");
  if (opts.allocationPreload && !opts.allocationInterpreter) throw new Error("--allocation-preload requires --allocation-interpreter so packaged symbols are read before scratch cleanup");
  if (opts.allocationProfiler !== null && (opts.allocationProfiler !== "leaks" || !mac)) throw new Error("--allocation-profiler supports leaks on macOS only");
  if (opts.allocationProfiler && opts.campaignScript) throw new Error("Allocation stack logging is a separate profiling launch; do not combine it with timing campaigns");
  const scratch = realpathSync(await mkdtemp(join(realpathSync(os.tmpdir()), "noli-native-q-")));
  const report: Record<string, unknown> & NativeSampling = { schemaVersion: 1, kind: "native-packaged", label: opts.label, generatedAt: new Date().toISOString() };
  let launch: Launch | null = null;
  const everSeen = new Map<string, OwnedProc>();
  const ownership: { initialServer: OwnedProc | null } = { initialServer: null };
  let ownershipTimer: NodeJS.Timeout | undefined;
  const remember = (p: OwnedProc) => everSeen.set(p.key, { key: p.key, pid: p.pid, start: p.start, name: p.name, role: p.role });
  const observeOwned = (metrics = false) => {
    if (!launch) return [];
    const procs = snapshot(launch.child.pid, mac, [...everSeen.values()], metrics);
    for (const p of procs) {
      remember(p);
      if (!ownership.initialServer && p.role === "server" && servingArgs(p.pid, mac)) ownership.initialServer = p;
    }
    return procs;
  };
  const readyServer = async (deadline: number): Promise<Record<string, unknown> | null> => {
    const currentLaunch = launch!;
    const serverDir = currentLaunch.serverEnv.NOLI_SERVER_DIR!;
    const dataDir = currentLaunch.serverEnv.NOLI_DATA_DIR!;
    const pidfile = join(serverDir, "server.pid");
    const socket = join(serverDir, "server.sock");
    let pid: number;
    try {
      if (realpathSync(serverDir) !== join(scratch, "srv") || realpathSync(dataDir) !== join(scratch, "data") || !lstatSync(pidfile).isFile() || lstatSync(pidfile).isSymbolicLink() || !lstatSync(socket).isSocket() || lstatSync(socket).isSymbolicLink()) return null;
      pid = Number(readFileSync(pidfile, "utf8").trim());
    } catch { return null; }
    const candidate = observeOwned().find(p => p.pid === pid && p.role === "server" && servingArgs(p.pid, mac));
    if (!candidate) return null;
    if (ownership.initialServer && ownership.initialServer.key !== candidate.key) throw new Error("Initial serving server changed before readiness");
    ownership.initialServer = candidate;
    let executablePath: string;
    let executableSha256: string;
    try {
      executablePath = realpathSync(mac ? candidate.name : `/proc/${pid}/exe`);
      executableSha256 = await sha256(mac ? executablePath : `/proc/${pid}/exe`);
    } catch { return null; }
    if (executablePath !== realpathSync(currentLaunch.serverExecutable) || executableSha256 !== await sha256(currentLaunch.serverExecutable)) throw new Error("Current serving executable differs from packaged server");
    const probe = Bun.spawn([currentLaunch.serverExecutable, "status"], { env: currentLaunch.serverEnv, stdin: "ignore", stdout: "pipe", stderr: "ignore" });
    const probeStart = (mac ? macTable() : linuxTable()).get(probe.pid)?.start;
    const output = new Response(probe.stdout).text();
    const end = Math.min(deadline, performance.now() + 5000);
    while (probe.exitCode === null && probe.signalCode === null && performance.now() < end) { observeOwned(); await sleep(100); }
    if (probe.exitCode === null && probe.signalCode === null) {
      const current = mac ? macBirth(probe.pid) : linuxTable().get(probe.pid);
      if (probeStart && current?.start === probeStart) probe.kill("SIGKILL");
      void output.catch(() => {});
      report.error ??= "Functional server-status probe exceeded its deadline";
      return null;
    }
    if (probe.exitCode !== 0) return null;
    const status = JSON.parse(await output);
    const current = observeOwned().find(p => p.key === candidate.key && servingArgs(p.pid, mac));
    if (!current || readFileSync(pidfile, "utf8").trim() !== String(pid)) return null;
    if (status.running !== true || status.accepting !== true || status.pid !== pid || status.socket !== socket || status.server_dir !== serverDir || status.data_dir !== dataDir) return null;
    const descriptor = await serverDescriptor(socket, Math.max(1, Math.min(5000, deadline - performance.now())));
    if (!descriptor || descriptor.server_id !== status.server_id || descriptor.server_version !== status.version || !Array.isArray(descriptor.wire_versions) || !descriptor.wire_versions.includes(1)) return null;
    const confirmed = observeOwned().find(p => p.key === candidate.key && p.role === "server" && servingArgs(p.pid, mac));
    if (!confirmed || readFileSync(pidfile, "utf8").trim() !== String(pid)) return null;
    const currentExecutable = realpathSync(mac ? confirmed.name : `/proc/${pid}/exe`);
    const currentHash = await sha256(mac ? currentExecutable : `/proc/${pid}/exe`);
    if ((mac ? macBirth(pid) : linuxTable().get(pid))?.start !== candidate.start || currentExecutable !== executablePath || currentHash !== executableSha256) return null;
    return { pid, birth: candidate.start, key: candidate.key, executablePath, sha256: currentHash, serverDir, dataDir, socket, accepting: true, ownerStdin: true, serverId: status.server_id, descriptorHandshake: true, wireVersion: 1 };
  };
  try {
    const harnessInputsSha256: Record<string, string> = {};
    for (const name of ["native.ts", "native-isolation.ts", "native-audio.ts", "native-allocation.ts", "checks.ts", "budgets.json"]) harnessInputsSha256[name] = await sha256(join(import.meta.dir, name));
    if (opts.campaignScript) harnessInputsSha256[`campaign:${basename(opts.campaignScript)}`] = await sha256(opts.campaignScript);
    report.harness = { bunVersion: process.versions.bun, inputsSha256: harnessInputsSha256 };
    const artifactPath = opts.artifact ?? (statSync(opts.app).isFile() ? opts.app : null);
    const osDesc = mac
      ? `macOS ${run(["sw_vers", "-productVersion"])} (${run(["sw_vers", "-buildVersion"])}) ${run(["uname", "-m"])}`
      : run(["uname", "-srm"]);
    const cpuModel = mac ? run(["sysctl", "-n", "machdep.cpu.brand_string"]) : (/model name\s*:\s*(.*)/.exec(readFileSync("/proc/cpuinfo", "utf8"))?.[1] ?? null);

    const spawnedAt = performance.now();
    if (opts.campaignScript) {
      await mkdir(join(scratch, "data"), { recursive: true });
      await writeFile(join(scratch, "disposable"), "noli-qualification-v1\n", { mode: 0o600 });
      await copyFile(opts.dictationFixture, join(scratch, "dictation-fixture.wav"));
      report.dictationFixture = { bytes: statSync(opts.dictationFixture).size, sha256: await sha256(opts.dictationFixture), source: "synthetic speech, no microphone or user recording" };
    }
    launch = mac ? await launchMac(opts.app, scratch, !!opts.campaignScript, !!opts.allocationProfiler) : await launchLinux(opts.app, scratch, !!opts.campaignScript, opts.allocationPreload);
    remember(launch.shell);
    if (!launch.shell.start) throw new Error("Launched shell birth identity unavailable");
    observeOwned();
    ownershipTimer = setInterval(() => {
      try { observeOwned(); } catch (error) { report.error ??= error instanceof Error ? error.message : String(error); }
    }, 100);
    const launchSpawnAt = performance.now();
    const shellPid = launch.child.pid;
    report.provenance = {
      artifactPath: basename(artifactPath ?? opts.app),
      artifactSha256: artifactPath ? await sha256(artifactPath) : null,
      artifactBytes: artifactPath ? statSync(artifactPath).size : null,
      launchedBundle: basename(opts.app),
      pipelineUrl: opts.pipelineUrl,
      packageVersion: launch.packageVersion,
      gitSha: opts.gitSha,
      os: osDesc,
      cpuModel,
      cores: os.cpus().length,
      memoryBytes: os.totalmem(),
      webview: launch.webview,
      display: launch.display,
    };

    // Functional startup requires a visible window and its actual owned serving server.
    let startupMs: number | null = null;
    let startupError: string | null = null;
    const startupDeadline = launchSpawnAt + opts.startupTimeoutMs;
    while (performance.now() < startupDeadline) {
      if (launch.child.exitCode !== null || launch.child.signalCode !== null) { startupError = `app exited during startup with code ${launch.child.exitCode}, signal ${launch.child.signalCode}`; break; }
      observeOwned();
      const readiness = await readyServer(startupDeadline);
      if (readiness && launch.child.exitCode === null && launch.child.signalCode === null && launch.windowVisible()) {
        report.serverReadiness = readiness;
        startupMs = round(performance.now() - launchSpawnAt, 0);
        break;
      }
      await sleep(100);
    }
    if (startupMs === null && !startupError) startupError = `no visible window with ready owned packaged server within ${opts.startupTimeoutMs} ms`;
    report.startupMs = startupMs;
    report.startup = { signal: launch.startupSignal, pollIntervalMs: 100, setupMsBeforeSpawn: round(launchSpawnAt - spawnedAt, 0), error: startupError };
    if (startupError === null && opts.campaignScript) {
      const campaignSha256 = await sha256(opts.campaignScript);
      const campaignStartedAt = Date.now();
      const campaignOut = opts.out.replace(/\.json$/, "") + ".campaign.json";
      const campaign = Bun.spawn([process.execPath, opts.campaignScript, "--socket", join(scratch, "webview.sock"), "--out", campaignOut, "--pid", String(shellPid), "--shell-profile", opts.shellProfile], { stdout: "inherit", stderr: "inherit" });
      const campaignSamples: { atMs: number; processes: { key: string; role: Role; cpuMs: number; rssBytes: number }[] }[] = [];
      const campaignStart = performance.now();
      const captureCampaign = () => campaignSamples.push({ atMs: round(performance.now() - campaignStart, 1), processes: observeOwned(true).map(({ key, role, cpuMs, rssBytes }) => ({ key, role, cpuMs, rssBytes })) });
      captureCampaign();
      const campaignTimer = setInterval(captureCampaign, 1000);
      let campaignTimedOut = false;
      const campaignDeadline = setTimeout(() => { campaignTimedOut = true; if (campaign.exitCode === null) campaign.kill("SIGTERM"); }, 900_000);
      let code: number;
      try { code = await campaign.exited; }
      finally { clearInterval(campaignTimer); clearTimeout(campaignDeadline); captureCampaign(); }
      report.campaign = { script: basename(opts.campaignScript), sha256: campaignSha256, shellProfile: opts.shellProfile, startedAtUnixMs: campaignStartedAt, report: basename(campaignOut), exitCode: code, timedOut: campaignTimedOut, resourceSamples: campaignSamples };
      if (code !== 0) report.error = campaignTimedOut ? "Native WebView campaign exceeded 900 seconds; completed phase checkpoints retained" : "Native WebView campaign failed; see the retained campaign report";
    }

    // Idle phase.
    const sampleIntervalMs = 1000;
    const expectedSamples = Math.ceil(opts.idleMs / sampleIntervalMs);
    let completedSamples = 0;
    const perRole = new Map<Role, { cpuSamples: number[]; rssMax: number; procMax: number; cpuMs: number }>();
    for (const r of ROLES) perRole.set(r, { cpuSamples: [], rssMax: 0, procMax: 0, cpuMs: 0 });
    let busyShellOrWebview = 0;
    let idleActualMs = 0;
    if (startupError === null) {
      let prev = new Map<string, number>();
      for (const p of observeOwned(expectedSamples > 0)) prev.set(p.key, p.cpuMs);
      const idleStart = performance.now();
      let last = idleStart;
      let next = idleStart + sampleIntervalMs;
      while (completedSamples < expectedSamples) {
        next = Math.min(next, idleStart + opts.idleMs);
        await sleep(Math.max(0, next - performance.now()));
        next += sampleIntervalMs;
        if (launch.child.exitCode !== null) { report.idleError = `app exited during idle with code ${launch.child.exitCode}`; break; }
        const now = performance.now();
        const procs = observeOwned(true);
        const dt = now - last;
        last = now;
        const roleCpu = new Map<Role, number>(); const roleRss = new Map<Role, number>(); const roleCount = new Map<Role, number>();
        const current = new Map<string, number>();
        for (const p of procs) {
          remember(p);
          current.set(p.key, p.cpuMs);
          // Processes born during the window contribute all their CPU.
          const delta = Math.max(0, p.cpuMs - (prev.get(p.key) ?? 0));
          roleCpu.set(p.role, (roleCpu.get(p.role) ?? 0) + delta);
          roleRss.set(p.role, (roleRss.get(p.role) ?? 0) + p.rssBytes);
          roleCount.set(p.role, (roleCount.get(p.role) ?? 0) + 1);
        }
        prev = current;
        let busy = false;
        for (const r of ROLES) {
          const s = perRole.get(r)!;
          const ms = roleCpu.get(r) ?? 0;
          const pct = (ms / dt) * 100;
          s.cpuMs += ms; s.cpuSamples.push(pct);
          s.rssMax = Math.max(s.rssMax, roleRss.get(r) ?? 0);
          s.procMax = Math.max(s.procMax, roleCount.get(r) ?? 0);
          if ((r === "shell" || r === "webview") && pct > BUSY_PERCENT) busy = true;
        }
        completedSamples++;
        if (busy) busyShellOrWebview++;
      }
      idleActualMs = round(last - idleStart, 0);
    }
    report.sampling = { expected: expectedSamples, completed: completedSamples };
    report.workload = {
      scenario: "cold-start + long idle, no selected thread, empty scratch data, no OMP credentials",
      idleMs: opts.idleMs, idleActualMs, sampleIntervalMs,
      busyThresholdPercentOfOneCore: BUSY_PERCENT,
    };
    const results: Record<string, unknown> = {};
    for (const r of ROLES) {
      const s = perRole.get(r)!;
      results[r] = {
        cpuMs: round(s.cpuMs, 0),
        meanCpuPercent: idleActualMs > 0 ? round((s.cpuMs / idleActualMs) * 100, 2) : null,
        p95CpuPercent: round(percentile(s.cpuSamples, 0.95), 2),
        maxCpuPercent: round(s.cpuSamples.reduce((a, b) => Math.max(a, b), 0), 2),
        maxRssMiB: round(s.rssMax / 1048576, 1),
        maxProcesses: s.procMax,
        busySeconds: s.cpuSamples.filter(p => p > BUSY_PERCENT).length,
        samples: s.cpuSamples.length,
      };
    }
    results.busySecondsShellOrWebview = busyShellOrWebview;
    report.results = results;
    report.processesObserved = [...new Map([...everSeen.values()].map(p => [`${p.role}:${basename(p.name)}`, { role: p.role, name: basename(p.name) }])).values()];
    if (opts.allocationProfiler) {
      await mkdir(resolve(opts.out, ".."), { recursive: true });
      // A fresh directory prevents leaks from reusing an earlier graph and
      // leaves the real graph available even if interpretation fails.
      const profiles = await mkdtemp(opts.out.replace(/\.json$/, "") + ".allocations-");
      const graph = join(profiles, "shell.memgraph");
      const history = join(profiles, "shell.history.txt.gz");
      if (!launch.shell.start || macBirth(shellPid)?.start !== launch.shell.start) throw new Error("Shell birth identity unavailable or changed before allocation attach");
      const capture = await allocationCommand(["/usr/bin/leaks", "--noContent", "--fullStackHistory", `--outputGraph=${graph}`, String(shellPid)], { graph });
      const interpreted = await allocationCommand(["/usr/bin/malloc_history", graph, "-allBySize", "-fullStacks", "-noContent"], { history });
      report.allocations = { tool: "macOS malloc stack logging + leaks", graph: join(basename(profiles), basename(graph)), graphBytes: statSync(graph).size, graphSha256: await sha256(graph), history: join(basename(profiles), basename(history)), historyBytes: statSync(history).size, historySha256: await sha256(history), historyUncompressedBytes: interpreted.plainBytes, allocationRecords: interpreted.records, maxArtifactInputBytes: ALLOCATION_MAX_BYTES, exitCode: capture.exitCode, interpretationExitCode: interpreted.exitCode, scope: "owned native shell malloc/free history from launch; no WebKit/server allocation counts; separate profiling launch excluded from ordinary latency and CPU comparisons" };
    }
  } catch (error) {
    report.error = error instanceof Error ? error.message : String(error);
  } finally {
    // Shutdown: SIGTERM the launched PID only, wait up to 40 s, then SIGKILL its tree.
    const exit: Record<string, unknown> = {};
    if (launch) {
      const child = launch.child;
      const shellPid = child.pid;
      observeOwned();
      if (report.serverReadiness) {
        try {
          const readiness = await readyServer(performance.now() + 5000);
          if (!readiness) report.error ??= "Initial serving server lost readiness before shell shutdown";
          else report.serverReadyBeforeShutdown = readiness;
        } catch (error) { report.error ??= error instanceof Error ? error.message : String(error); }
      }
      const termAt = performance.now();
      if (child.exitCode === null && child.signalCode === null) {
        const current = mac ? macBirth(shellPid) : linuxTable().get(shellPid);
        if (launch.shell.start && current?.start === launch.shell.start) child.kill("SIGTERM");
        else report.error ??= "Shell birth identity unavailable or changed before shutdown";
        const deadline = Date.now() + 40_000;
        while (child.exitCode === null && child.signalCode === null && Date.now() < deadline) { observeOwned(); await sleep(100); }
      }
      exit.how = "SIGTERM to launched PID";
      exit.exitedWithinMs = child.exitCode !== null || child.signalCode !== null ? round(performance.now() - termAt, 0) : null;
      exit.exitCode = child.exitCode;
      exit.signal = child.signalCode;
      // SIGTERM has no app-level handler: the default action ends the shell
      // and the bundled server then exits on owner-stdin EOF.
      exit.graceful = child.exitCode === 0 || child.signalCode === "SIGTERM";
      exit.cleanExitCode = child.exitCode === 0;
      // Wait for the tree (bundled server exits on owner-stdin EOF).
      const alive = () => {
        observeOwned();
        const table = mac ? macTable() : linuxTable();
        return [...everSeen.entries()].filter(([key, p]) => {
          const t = table.get(p.pid);
          if (!t) return false;
          return key === `${p.pid}:${t.start}`;
        }).map(([, p]) => p);
      };
      const end = Date.now() + 15_000;
      let left = alive();
      while (left.length && Date.now() < end) { await sleep(250); left = alive(); }
      exit.serverExited = ownership.initialServer !== null && !left.some(p => p.key === ownership.initialServer!.key || p.role === "server");
      exit.initialServerKey = ownership.initialServer?.key ?? null;
      exit.survivorsAfter15s = left.map(p => ({ role: p.role, name: basename(p.name) }));
      if (child.exitCode === null && child.signalCode === null) { exit.how = "SIGTERM deadline exceeded"; exit.graceful = false; }
      // Kill only our own non-XPC survivors; launchd owns XPC services.
      const killed: string[] = [];
      for (const p of left) {
        if (mac && p.name.startsWith("com.apple.WebKit")) continue;
        const current = mac ? macBirth(p.pid) : linuxTable().get(p.pid);
        if (!current || current.start !== p.start) continue;
        try { process.kill(p.pid, "SIGKILL"); killed.push(`${p.role}:${basename(p.name)}`); } catch {}
      }
      exit.sigkilledSurvivors = killed;
      if (!ownership.initialServer || exit.serverExited !== true || exit.graceful !== true || left.some(p => !(mac && p.name.startsWith("com.apple.WebKit")))) report.error ??= "Owned initial server or non-XPC process did not finish normal shutdown";
      if (mac) exit.xpcAttributionVerified = !left.some(p => p.name.startsWith("com.apple.WebKit")) ? "all attributed WebKit XPC instances exited with the app" : "some attributed XPC instances outlived the app (launchd may keep them warm)";
      try { await launch.cleanup(); } catch (error) { report.error ??= error instanceof Error ? error.message : String(error); }
      report.notes = launch.notes;
    }
    clearInterval(ownershipTimer);
    report.exit = exit;
    const managed = duBytes(join(scratch, "data/managed-omp"));
    report.setupNetwork = {
      managedOmpDirPresent: managed !== null,
      managedOmpBytes: managed,
      bridgeReleasesBytes: duBytes(join(scratch, "data/bridge-releases")),
      note: "Cold start may download managed OMP into the scratch data dir; non-null bytes indicate setup network activity occurred during the run.",
    };
    const errorsPath = join(scratch, "app.err.log");
    if (existsSync(errorsPath)) {
      const errors = await open(errorsPath, "r");
      try {
        const bytes = (await errors.stat()).size, buffer = Buffer.alloc(Math.min(bytes, 4096));
        const { bytesRead } = await errors.read(buffer, 0, buffer.length, Math.max(0, bytes - buffer.length));
        report.appErrors = { bytes, tail: buffer.subarray(0, bytesRead).toString("utf8") };
      } finally { await errors.close(); }
    }
    if (opts.allocationPreload) {
      const trace = join(scratch, "shell.heaptrack.raw"), saved = opts.out.replace(/\.json$/, "") + ".heaptrack.raw";
      await mkdir(resolve(opts.out, ".."), { recursive: true });
      if (existsSync(trace) && statSync(trace).size > 0) {
        await copyFile(trace, saved);
        report.allocations = { tool: "heaptrack-preload", library: basename(opts.allocationPreload), librarySha256: await sha256(opts.allocationPreload), trace: basename(saved), traceBytes: statSync(saved).size, traceSha256: await sha256(saved), scope: "native shell malloc/free only, separate launch-time profiling run; not a WebKit/server allocation count or ordinary timing qualification" };
        const interpreted = opts.out.replace(/\.json$/, "") + ".heaptrack.interpreted", errors = opts.out.replace(/\.json$/, "") + ".heaptrack-symbol-errors.txt";
        const interpreter = Bun.spawn([opts.allocationInterpreter!], { stdin: Bun.file(trace), stdout: Bun.file(interpreted), stderr: Bun.file(errors) });
        const deadline = setTimeout(() => { if (interpreter.exitCode === null) interpreter.kill("SIGTERM"); }, 60_000);
        let code: number;
        try { code = await interpreter.exited; } finally { clearTimeout(deadline); }
        Object.assign(report.allocations as object, { interpreted: basename(interpreted), interpretedSha256: await sha256(interpreted), interpreterSha256: await sha256(opts.allocationInterpreter!), interpretationExitCode: code, interpretationLog: basename(errors) });
        if (code !== 0) report.error ??= `Allocation symbolization failed with code ${code}`;
      } else report.error ??= "Launch-time heaptrack produced no allocation trace";
    }
    report.notMeasured = opts.campaignScript ? "See the separate campaign report for native WebView measurement semantics and unsupported metrics. Allocation recording requires a separate profiling launch." : opts.allocationPreload || opts.allocationProfiler ? "Allocation recording covers only the owned native shell. WebKit/server allocations and in-WebView frame/input/long-task timings are not measured; this profiling launch is excluded from ordinary timing and CPU comparisons." : "In-webview frame timing, input latency and long tasks: ordinary release packages expose no measurement hook. Only OS-level process CPU/RSS is sampled.";
    report.failures = nativeFailures(report);
    await mkdir(resolve(opts.out, ".."), { recursive: true });
    await writeFile(opts.out, JSON.stringify(report, null, 2) + "\n");
    await rm(scratch, { recursive: true, force: true });
  }
  const failures = nativeFailures(report);
  if (failures.length) { console.error(`native qualification failed: ${failures.join("; ")}`); process.exitCode = 1; }
  else console.log(`report written: ${opts.out}`);
}

await main();
