#!/usr/bin/env node
// oxlint-disable effecttsgo/node-builtin-import, effecttsgo/global-console, effecttsgo/global-timers, effecttsgo/global-date, effecttsgo/global-fetch, effecttsgo/extends-native-error -- A release qualification script that drives the built app from Node.
// Qualifies a desktop release (port plan 8.1): an older package finds a signed offer on a loopback
// feed, a real click on "Update and relaunch" installs it, and the new build relaunches with the
// unsent draft intact. Linux needs xvfb-run, dbus-run-session, xdotool and ss; without FUSE,
// set APPIMAGE_EXTRACT_AND_RUN=1. macOS runs in a logged-in session and gives input over
// DevTools, so it needs no Accessibility permission. Each target runs on its own system and CPU.
import * as NodeAssert from "node:assert/strict";
import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeEvents from "node:events";
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";
import * as NodePath from "node:path";
import * as NodeTimersPromises from "node:timers/promises";
import * as NodeUtil from "node:util";

import type { DesktopUpdateView } from "@noli/contracts";
import {
  MANIFEST_ASSET,
  UPDATE_REPOSITORY,
  type UpdateTarget,
  feedUrls,
  targetAssetName,
} from "@noli/shared/updateManifest";

import { run as updateManifest } from "./update-manifest.ts";

const HOSTS: { readonly [target: string]: readonly [platform: "linux" | "darwin", arch: string] } =
  {
    "linux-x86_64-appimage": ["linux", "x64"],
    "linux-aarch64-appimage": ["linux", "arm64"],
    "darwin-aarch64-app": ["darwin", "arm64"],
    "darwin-x86_64-app": ["darwin", "x64"],
  };
const isLinuxTarget = (target: string) => HOSTS[target]?.[0] === "linux";
const USAGE = [
  "Usage: node scripts/qualify-desktop-update.ts --target <target> --old <older package> --new <release payload> --version <X.Y.Z> --report <report.json>",
  `  <target>: ${Object.keys(HOSTS).join(", ")}`,
  "  AppImage targets take an older AppImage; app targets an older Noli.app or .app.tar.gz.",
].join("\n");
const FIXTURE_DB = NodePath.join(import.meta.dirname, "fixtures/desktop-launch/statev2.sqlite");
const THREAD_TITLE = "Release launch check";
const THREAD_ROW = "li[data-thread-item]";
const COMPOSER = '[data-testid="composer-editor"]';
const COMPOSER_TEXT = `document.querySelector(${JSON.stringify(COMPOSER)})?.textContent.trim() ?? ""`;
/** The open thread as its sidebar key (`<environment>:<thread>`), or null off a thread route. */
const ACTIVE_THREAD = String.raw`(() => {
  const [, environment, thread] = /^#\/([^/?]+)\/([^/?]+)(?:\?.*)?$/.exec(location.hash) ?? [];
  return environment && environment !== "draft" ? environment + ":" + thread : null;
})()`;
/** The sidebar key of the first thread row titled THREAD_TITLE. */
const ROW_KEY = `[...document.querySelectorAll(${JSON.stringify(THREAD_ROW)})]
  .find((row) => row.textContent.includes(${JSON.stringify(THREAD_TITLE)}))?.dataset.threadItem ?? null`;
const SIDEBAR = `[...document.querySelectorAll(${JSON.stringify(THREAD_ROW)})]
  .map((row) => ({ key: row.dataset.threadItem, text: row.innerText.trim() }))`;
const RECOVERY_PHASES = ["interrupted", "relaunch_failed", "health_failed"];

const { values } = NodeUtil.parseArgs({
  options: {
    target: { type: "string" },
    old: { type: "string" },
    new: { type: "string" },
    version: { type: "string" },
    report: { type: "string" },
    help: { type: "boolean", short: "h" },
  },
});

const execFile = NodeUtil.promisify(NodeChildProcess.execFile);

/** Thrown to end a wait at once instead of retrying until its deadline. */
class Fatal extends Error {}

async function until<T>(
  name: string,
  check: () => Promise<T | undefined>,
  ms = 90_000,
  interval = 250,
): Promise<T> {
  let last: unknown;
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    try {
      const value = await check();
      if (value !== undefined) return value;
    } catch (error) {
      if (error instanceof Fatal) throw error;
      last = error;
    }
    await NodeTimersPromises.setTimeout(interval);
  }
  throw new Error(
    `${name} deadline: ${last instanceof Error ? last.message : String(last ?? "condition not met")}`,
  );
}

async function digest(path: string, algorithm = "sha256"): Promise<Buffer> {
  const hash = NodeCrypto.createHash(algorithm);
  for await (const chunk of NodeFS.createReadStream(path)) hash.update(chunk as Buffer);
  return hash.digest();
}

const base64 = (bytes: Buffer | string) => Buffer.from(bytes).toString("base64");

interface ThrowawayKey {
  readonly privateKey: NodeCrypto.KeyObject;
  readonly keyId: Buffer;
  /** The minisign public key as the updater's `_PUBKEY` takes it. */
  readonly wrapped: string;
}

/** A throwaway minisign key: generated per run, never the production key. */
function throwawayKey(): ThrowawayKey {
  const { privateKey, publicKey } = NodeCrypto.generateKeyPairSync("ed25519");
  const keyId = NodeCrypto.randomBytes(8);
  const raw = Buffer.from(publicKey.export({ format: "jwk" }).x!, "base64url");
  const label = Buffer.from(keyId).reverse().toString("hex").toUpperCase();
  const wrapped = base64(
    `untrusted comment: minisign public key: ${label}\n${base64(Buffer.concat([Buffer.from("Ed"), keyId, raw]))}\n`,
  );
  return { privateKey, keyId, wrapped };
}

/** A prehashed minisign signature bound to the asset name and version, as Tauri's signer emits. */
async function signPayload(
  key: ThrowawayKey,
  path: string,
  name: string,
  version: string,
): Promise<string> {
  const signature = NodeCrypto.sign(null, await digest(path, "blake2b512"), key.privateKey);
  const comment = `timestamp:${Math.floor(Date.now() / 1000)}\tfile:${name}\tversion:${version}`;
  const global = NodeCrypto.sign(
    null,
    Buffer.concat([signature, Buffer.from(comment)]),
    key.privateKey,
  );
  return base64(
    `untrusted comment: signature from qualification key\n${base64(Buffer.concat([Buffer.from("ED"), key.keyId, signature]))}\ntrusted comment: ${comment}\n${base64(global)}\n`,
  );
}

/** One Chrome DevTools Protocol session on a page target. */
class DevTools {
  readonly #socket: WebSocket;
  readonly #pending = new Map<
    number,
    { resolve: (value: unknown) => void; reject: (error: Error) => void }
  >();
  #next = 0;

  private constructor(socket: WebSocket) {
    this.#socket = socket;
    socket.addEventListener("message", (event) => {
      const message = JSON.parse(String(event.data)) as {
        id?: number;
        result?: unknown;
        error?: { message: string };
      };
      const pending = message.id === undefined ? undefined : this.#pending.get(message.id);
      if (pending === undefined) return;
      this.#pending.delete(message.id!);
      if (message.error) pending.reject(new Error(message.error.message));
      else pending.resolve(message.result);
    });
    socket.addEventListener("close", () => {
      for (const pending of this.#pending.values()) pending.reject(new Error("DevTools closed"));
      this.#pending.clear();
    });
  }

  static connect(url: string): Promise<DevTools> {
    const socket = new WebSocket(url);
    const { promise, resolve, reject } = Promise.withResolvers<DevTools>();
    socket.addEventListener("open", () => resolve(new DevTools(socket)), { once: true });
    socket.addEventListener("error", () => reject(new Error(`DevTools ${url} failed`)), {
      once: true,
    });
    return promise;
  }

  call<T>(method: string, params: object = {}): Promise<T> {
    const id = ++this.#next;
    const { promise, resolve, reject } = Promise.withResolvers<unknown>();
    this.#pending.set(id, { resolve, reject });
    this.#socket.send(JSON.stringify({ id, method, params }));
    const timer = setTimeout(() => {
      this.#pending.delete(id);
      reject(new Error(`DevTools ${method} deadline`));
    }, 15_000);
    timer.unref();
    return promise.finally(() => clearTimeout(timer)) as Promise<T>;
  }

  async evaluate<T>(expression: string): Promise<T> {
    const result = await this.call<{
      result: { value?: unknown };
      exceptionDetails?: { text: string; exception?: { description?: string } };
    }>("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (result.exceptionDetails) {
      const details = result.exceptionDetails;
      throw new Error(details.exception?.description ?? details.text);
    }
    return result.result.value as T;
  }

  close(): void {
    this.#socket.close();
  }
}

interface Point {
  readonly x: number;
  readonly y: number;
  readonly dpr: number;
  readonly innerWidth: number;
  readonly innerHeight: number;
}

/** A visible X11 window of this run's app. */
interface AppWindow {
  readonly id: string;
  readonly pid: number;
  readonly width: number;
  readonly height: number;
}

/** The center of the first visible element matching `selector` and, when given, `text`. */
const locate = (selector: string, text: string | null, exact = true) => `(() => {
  const text = ${JSON.stringify(text)};
  for (const element of document.querySelectorAll(${JSON.stringify(selector)})) {
    const content = element.textContent.trim();
    if (text !== null && !(${exact} ? content === text : content.includes(text))) continue;
    const box = element.getBoundingClientRect();
    if (box.width === 0 || box.height === 0 || box.bottom < 0 || box.top > innerHeight) continue;
    return { x: box.x + box.width / 2, y: box.y + box.height / 2, dpr: devicePixelRatio, innerWidth, innerHeight };
  }
  return null;
})()`;

/** Trusted input into one app window. */
interface Input {
  click(point: Point): Promise<void>;
  type(text: string): Promise<void>;
  press(key: "Escape"): Promise<void>;
}

/**
 * Input.dispatchMouseEvent and insertText enter Chromium's input pipeline as trusted events
 * and need no Accessibility permission or window geometry; focus emulation keeps an unfocused
 * window typing.
 */
async function devtoolsInput(session: DevTools): Promise<Input> {
  await session.call("Page.bringToFront");
  await session.call("Emulation.setFocusEmulationEnabled", { enabled: true });
  return {
    async click({ x, y }) {
      await session.call("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
      for (const type of ["mousePressed", "mouseReleased"]) {
        await session.call("Input.dispatchMouseEvent", {
          type,
          x,
          y,
          button: "left",
          clickCount: 1,
        });
      }
    },
    async type(text) {
      await session.call("Input.insertText", { text });
    },
    async press(key) {
      for (const type of ["keyDown", "keyUp"]) {
        await session.call("Input.dispatchKeyEvent", {
          type,
          key,
          code: key,
          windowsVirtualKeyCode: 27,
        });
      }
    },
  };
}

/** This run's private folder and the packages it qualifies. */
interface Scratch {
  readonly root: string;
  readonly home: string;
  readonly noliHome: string;
  readonly old: string;
  readonly candidate: string;
}

/** What Linux and macOS do differently; the update flow itself is shared. */
interface Host {
  /** The app's environment, without the qualification feed. */
  readonly env: Readonly<Record<string, string>>;
  /** Folders the environment names, created before the first launch. */
  readonly dirs: ReadonlyArray<string>;
  readonly journal: string;
  /** Places the baseline in the scratch root; `sha` is the payload's digest. */
  install(sha: string): Promise<void>;
  launch(log: string, env: Readonly<Record<string, string>>): NodeChildProcess.ChildProcess;
  /** Every process of this run's app, its servers included. */
  owned(): Promise<number[]>;
  /** The app's main process, other than `excluded`. */
  main(excluded?: number): Promise<number | undefined>;
  /** `host:port` addresses the processes listen on over TCP. */
  listeners(pids: ReadonlySet<number>): Promise<string[]>;
  input(session: DevTools): Promise<Input>;
  /** Asserts the installed package is the payload. */
  installed(sha: string): Promise<void>;
  /** System-specific facts about the installed package, for the report. */
  extra(): Promise<Record<string, unknown>>;
}

function spawnLogged(
  file: string,
  args: ReadonlyArray<string>,
  cwd: string,
  env: Readonly<Record<string, string>>,
  log: string,
): NodeChildProcess.ChildProcess {
  const fd = NodeFS.openSync(log, "a", 0o600);
  try {
    return NodeChildProcess.spawn(file, args, { cwd, env, stdio: ["ignore", fd, fd] });
  } finally {
    NodeFS.closeSync(fd);
  }
}

const DEVTOOLS_SWITCHES = ["--remote-debugging-port=0", "--remote-debugging-address=127.0.0.1"];

function linuxHost({ root, home, noliHome, old }: Scratch): Host {
  const appimage = NodePath.join(root, "Noli.AppImage");
  const dirs = {
    HOME: home,
    XDG_CONFIG_HOME: NodePath.join(root, "config"),
    XDG_DATA_HOME: NodePath.join(root, "data"),
    XDG_CACHE_HOME: NodePath.join(root, "cache"),
    XDG_STATE_HOME: NodePath.join(root, "state"),
    XDG_RUNTIME_DIR: process.env.XDG_RUNTIME_DIR!,
    NOLI_HOME: noliHome,
  };
  // xvfb-run's environment: the display, plus a private runtime dir and a bus that does not exist.
  const display = {
    PATH: process.env.PATH!,
    DISPLAY: process.env.DISPLAY!,
    XAUTHORITY: process.env.XAUTHORITY!,
    XDG_RUNTIME_DIR: process.env.XDG_RUNTIME_DIR!,
    DBUS_SESSION_BUS_ADDRESS: process.env.DBUS_SESSION_BUS_ADDRESS!,
  };
  const command = async (file: string, args: ReadonlyArray<string>) =>
    (await execFile(file, args, { env: display, timeout: 60_000 })).stdout.trim();
  const xdo = (...args: ReadonlyArray<string>) => command("xdotool", args);

  // Processes with this run's private HOME or working directory, which no other process can have.
  // Chromium overwrites its environ with the process title, so its processes match by directory.
  const owned = async (): Promise<number[]> => {
    const marker = `HOME=${home}`;
    const pids = (await NodeFSP.readdir("/proc")).filter((pid) => /^\d+$/.test(pid));
    const found = await Promise.all(
      pids.map(async (pid) => {
        const cwd = await NodeFSP.readlink(`/proc/${pid}/cwd`).catch(() => "");
        if (cwd === root || cwd.startsWith(`${root}/`)) return Number(pid);
        const environ = await NodeFSP.readFile(`/proc/${pid}/environ`, "utf8").catch(() => "");
        return environ.split("\0").includes(marker) ? Number(pid) : null;
      }),
    );
    return found.filter((pid): pid is number => pid !== null && pid !== process.pid);
  };

  const mainWindow = async (excluded?: number): Promise<AppWindow | undefined> => {
    const pids = new Set(await owned());
    const ids = (await xdo("search", "--onlyvisible", "--name", ".").catch(() => ""))
      .split(/\s+/)
      .filter(Boolean);
    let best: AppWindow | undefined;
    for (const id of ids) {
      const pid = Number(await xdo("getwindowpid", id).catch(() => "0"));
      if (!pids.has(pid) || pid === excluded) continue;
      const shell = await xdo("getwindowgeometry", "--shell", id);
      const width = Number(/^WIDTH=(\d+)$/m.exec(shell)?.[1]);
      const height = Number(/^HEIGHT=(\d+)$/m.exec(shell)?.[1]);
      if (best === undefined || width * height > best.width * best.height) {
        best = { id, pid, width, height };
      }
    }
    return best;
  };
  // Web content fills the window below any native menu bar.
  const click = async (target: AppWindow, point: Point) => {
    await xdo(
      "windowfocus",
      "--sync",
      target.id,
      "mousemove",
      "--window",
      target.id,
      String(Math.round(point.x * point.dpr)),
      String(
        Math.round(
          point.y * point.dpr + Math.max(0, target.height - point.innerHeight * point.dpr),
        ),
      ),
      "click",
      "1",
    );
  };

  return {
    env: {
      ...display,
      LANG: "en_US.UTF-8",
      ...dirs,
      ...(process.env.APPIMAGE_EXTRACT_AND_RUN === "1" ? { APPIMAGE_EXTRACT_AND_RUN: "1" } : {}),
    },
    dirs: Object.values(dirs),
    journal: NodePath.join(root, `.${NodePath.basename(appimage)}.noli-update`),
    async install(sha) {
      await NodeFSP.copyFile(old, appimage);
      await NodeFSP.chmod(appimage, 0o700);
      NodeAssert.notEqual(
        (await digest(appimage)).toString("hex"),
        sha,
        "The baseline must be an older package",
      );
    },
    launch: (log, env) =>
      spawnLogged(appimage, [...DEVTOOLS_SWITCHES, "--password-store=basic"], root, env, log),
    owned,
    main: async (excluded) => (await mainWindow(excluded))?.pid,
    async listeners(pids) {
      const found: string[] = [];
      for (const line of (await command("ss", ["-H", "-ltnp"])).split("\n")) {
        if (![...line.matchAll(/pid=(\d+)/g)].some((match) => pids.has(Number(match[1])))) continue;
        found.push(line.trim().split(/\s+/)[3] ?? "");
      }
      return found;
    },
    async input() {
      const window = await until("baseline window", () => mainWindow(), 60_000);
      return {
        click: (point) => click(window, point),
        type: async (text) => {
          await xdo("type", "--clearmodifiers", "--delay", "1", text);
        },
        press: async (key) => {
          await xdo("windowfocus", "--sync", window.id, "key", key);
        },
      };
    },
    async installed(sha) {
      NodeAssert.equal((await digest(appimage)).toString("hex"), sha, "Installed bytes differ");
    },
    extra: async () => ({}),
  };
}

function macHost({ root, home, noliHome, old, candidate }: Scratch): Host {
  const bundle = NodePath.join(root, "Applications", "Noli.app");
  let executable = "";
  // Electron's userData is `os.homedir()`/Library/Application Support/noli-v2, and libuv's
  // homedir reads HOME first, so the journal (keyed by the bundle path) lands in the root.
  const journal = NodePath.join(
    home,
    "Library/Application Support/noli-v2/desktop-updates",
    NodeCrypto.createHash("sha256").update(bundle).digest().subarray(0, 8).toString("hex"),
  );
  const dirs = {
    HOME: home,
    XDG_CONFIG_HOME: NodePath.join(root, "config"),
    XDG_DATA_HOME: NodePath.join(root, "data"),
    XDG_CACHE_HOME: NodePath.join(root, "cache"),
    XDG_STATE_HOME: NodePath.join(root, "state"),
    NOLI_HOME: noliHome,
  };
  const run = async (file: string, args: ReadonlyArray<string>) =>
    (await execFile(file, args, { timeout: 300_000, maxBuffer: 64 * 1024 * 1024 })).stdout.trim();
  const unpack = async (archive: string, into: string) => {
    await NodeFSP.mkdir(into);
    await run("/usr/bin/tar", ["-xzf", archive, "-C", into]);
    const apps = (await NodeFSP.readdir(into)).filter((name) => name.endsWith(".app"));
    NodeAssert.equal(apps.length, 1, `${NodePath.basename(archive)} must hold one app bundle`);
    return NodePath.join(into, apps[0]!);
  };

  // `comm` is the full executable path, so the app, its helpers, its ELECTRON_RUN_AS_NODE server
  // and the Mesh helper all sit under the root; HOME catches what they start from elsewhere.
  const scan = async () => {
    const [listing, environs] = await Promise.all([
      run("/bin/ps", ["-axww", "-o", "pid=,ppid=,comm="]),
      run("/bin/ps", ["eww", "-axo", "pid=,command="]),
    ]);
    const all = listing.split("\n").flatMap((line) => {
      const match = /^\s*(\d+)\s+(\d+)\s+(.+)$/.exec(line);
      return match ? [{ pid: Number(match[1]), ppid: Number(match[2]), comm: match[3]! }] : [];
    });
    const owned = new Set(
      all.filter((entry) => entry.comm.startsWith(`${root}/`)).map((entry) => entry.pid),
    );
    const servers = new Set<number>();
    for (const line of environs.split("\n")) {
      const pid = Number(line.trim().split(/\s+/, 1)[0]);
      if (`${line} `.includes(` HOME=${home} `)) owned.add(pid);
      if (`${line} `.includes(" ELECTRON_RUN_AS_NODE=1 ")) servers.add(pid);
    }
    owned.delete(process.pid);
    return { all, owned, servers };
  };

  return {
    env: {
      PATH: process.env.PATH!,
      ...(process.env.TMPDIR === undefined ? {} : { TMPDIR: process.env.TMPDIR }),
      LANG: "en_US.UTF-8",
      ...dirs,
    },
    dirs: Object.values(dirs),
    journal,
    async install() {
      const source = old.endsWith(".tar.gz")
        ? await unpack(old, NodePath.join(root, "baseline"))
        : old;
      NodeAssert.ok(
        source.endsWith(".app") && (await NodeFSP.stat(source)).isDirectory(),
        "The baseline must be an app bundle or its .app.tar.gz",
      );
      // Never /Applications: a private writable folder, without quarantine so Gatekeeper does
      // not translocate it.
      await NodeFSP.mkdir(NodePath.dirname(bundle), { mode: 0o700 });
      await run("/usr/bin/ditto", [source, bundle]);
      await run("/usr/bin/xattr", ["-cr", bundle]);
      const names = await NodeFSP.readdir(NodePath.join(bundle, "Contents/MacOS"));
      NodeAssert.equal(names.length, 1, "The bundle must have one executable");
      executable = NodePath.join(bundle, "Contents/MacOS", names[0]!);
    },
    launch: (log, env) => spawnLogged(executable, DEVTOOLS_SWITCHES, root, env, log),
    owned: async () => [...(await scan()).owned],
    // The relaunched app is started by launchd (`open -n`) and the server by the app, so the
    // main process is the bundle's executable whose parent is not one of this run's processes
    // and which does not run as Node (an orphaned server would otherwise qualify).
    async main(excluded) {
      const { all, owned, servers } = await scan();
      return all.find(
        (entry) =>
          entry.comm === executable &&
          entry.pid !== excluded &&
          !owned.has(entry.ppid) &&
          !servers.has(entry.pid),
      )?.pid;
    },
    async listeners(pids) {
      if (pids.size === 0) return [];
      // lsof exits 1 when nothing matches.
      const out = await run("/usr/sbin/lsof", [
        "-nP",
        "-a",
        "-iTCP",
        "-sTCP:LISTEN",
        "-p",
        [...pids].join(","),
        "-Fn",
      ]).catch(() => "");
      return out
        .split("\n")
        .filter((line) => line.startsWith("n"))
        .map((line) => line.slice(1));
    },
    input: devtoolsInput,
    async installed() {
      const payload = await unpack(candidate, NodePath.join(root, "payload"));
      await run("/usr/bin/diff", ["-r", payload, bundle]).catch((error: Error) => {
        throw new Error(`The installed bundle differs from the payload: ${error.message}`);
      });
    },
    async extra() {
      const helper = NodePath.join(bundle, "Contents/Resources/mesh/noli-mesh");
      await NodeFSP.access(helper, NodeFS.constants.X_OK);
      const kind = await run("/usr/bin/file", ["-b", helper]);
      NodeAssert.ok(
        kind.includes(
          `Mach-O 64-bit executable ${values.target === "darwin-x86_64-app" ? "x86_64" : "arm64"}`,
        ),
        `The installed Mesh helper is ${kind}`,
      );
      return { meshHelper: kind };
    },
  };
}

async function qualify(target: UpdateTarget): Promise<void> {
  const { old, new: candidate, version, report } = values;
  NodeAssert.ok(old && candidate && version && report, USAGE);
  const [platform, arch] = HOSTS[target]!;
  NodeAssert.ok(
    // oxlint-disable-next-line noli/no-global-process-runtime -- Standalone Node tooling has no Effect runtime.
    process.platform === platform && process.arch === arch,
    `${target} qualifies on ${arch} ${platform}`,
  );
  NodeAssert.ok(/^\d+\.\d+\.\d+$/.test(version), "Qualification requires a stable release version");
  const asset = targetAssetName(target, version);
  NodeAssert.equal(NodePath.basename(candidate), asset, "The release payload needs its asset name");
  const reportPath = NodePath.resolve(report);
  await NodeAssert.rejects(
    NodeFSP.stat(reportPath),
    { code: "ENOENT" },
    "The report already exists",
  );

  // A short root keeps the server's Unix socket paths under the length limit. macOS reports
  // resolved paths, and its /tmp is a link.
  const root =
    platform === "linux"
      ? process.env.NOLI_QUALIFY_ROOT!
      : await NodeFSP.realpath(await NodeFSP.mkdtemp("/tmp/nq-"));
  const scratch: Scratch = {
    root,
    home: NodePath.join(root, "home"),
    noliHome: NodePath.join(root, "noli"),
    old: NodePath.resolve(old),
    candidate: NodePath.resolve(candidate),
  };
  const host = platform === "linux" ? linuxHost(scratch) : macHost(scratch);
  const { noliHome } = scratch;
  const assets = NodePath.join(root, "assets");
  const payload = NodePath.join(assets, asset);
  const manifestPath = NodePath.join(assets, MANIFEST_ASSET);
  const logs = [NodePath.join(root, "old.log"), NodePath.join(root, "verify.log")] as const;

  const stopOwned = async (first?: number) => {
    const signal = (pid: number, name: NodeJS.Signals) => {
      try {
        process.kill(pid, name);
      } catch {
        // Already exited.
      }
    };
    if (first !== undefined) signal(first, "SIGTERM");
    for (let i = 0; i < 150 && (await host.owned()).length > 0; i++) {
      if (i === 50) for (const pid of await host.owned()) signal(pid, "SIGTERM");
      await NodeTimersPromises.setTimeout(200);
    }
    for (const pid of await host.owned()) signal(pid, "SIGKILL");
  };

  let apiRequests = 0;
  let manifestRequests = 0;
  let payloadRequests = 0;
  const violations: string[] = [];
  let release: object | undefined;
  const tag = `v${version}`;
  const feed = NodeHttp.createServer((request, response) => {
    if (request.headers.authorization !== undefined) violations.push("authorization header");
    if (!/^Noli\//.test(request.headers["user-agent"] ?? "")) {
      violations.push(`user-agent ${request.headers["user-agent"] ?? "(none)"}`);
    }
    const path = new URL(request.url ?? "/", "http://127.0.0.1").pathname;
    const send = (file: string) => {
      response.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-length": NodeFS.statSync(file).size,
      });
      NodeFS.createReadStream(file).pipe(response);
    };
    if (path === `/api/repos/${UPDATE_REPOSITORY}/releases/latest` && release !== undefined) {
      apiRequests++;
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify(release));
    } else if (path === `${tagPath}/${MANIFEST_ASSET}`) {
      manifestRequests++;
      send(manifestPath);
    } else if (path === `${tagPath}/${asset}`) {
      payloadRequests++;
      response.writeHead(302, { location: "/asset" });
      response.end();
    } else if (path === "/asset") {
      send(payload);
    } else {
      violations.push(`unexpected ${request.method} ${path}`);
      response.writeHead(404);
      response.end();
    }
  });
  feed.listen(0, "127.0.0.1");
  await NodeEvents.EventEmitter.once(feed, "listening");
  const origin = `http://127.0.0.1:${(feed.address() as NodeNet.AddressInfo).port}`;
  const bases = { api: `${origin}/api`, web: `${origin}/web` };
  const tagPath = new URL(feedUrls(bases).asset(tag, "x")).pathname.slice(0, -2);

  const sessions: DevTools[] = [];
  /** The window the current step drives; captured when the run fails. */
  let underTest: DevTools | undefined;
  /** The thread that holds the draft, once the baseline has opened it. */
  let threadKey: string | null = null;
  const attach = async (log: string): Promise<DevTools> => {
    const port = await until(
      "DevTools endpoint",
      async () =>
        /DevTools listening on ws:\/\/[^\s/]+:(\d+)\//.exec(
          await NodeFSP.readFile(log, "utf8"),
        )?.[1],
      120_000,
    );
    return until(
      "main window with the desktop bridge",
      async () => {
        const targets = (await (
          await fetch(`http://127.0.0.1:${port}/json/list`)
        ).json()) as ReadonlyArray<{ type: string; webSocketDebuggerUrl?: string }>;
        for (const target of targets) {
          if (target.type !== "page" || target.webSocketDebuggerUrl === undefined) continue;
          const session = await DevTools.connect(target.webSocketDebuggerUrl);
          const bridge = await session
            .evaluate<boolean>(`typeof window.desktopBridge?.updates?.getState === "function"`)
            .catch(() => false);
          if (bridge) {
            sessions.push(session);
            return session;
          }
          session.close();
        }
        return undefined;
      },
      120_000,
    );
  };
  const updateState = (session: DevTools) =>
    session.evaluate<DesktopUpdateView>("window.desktopBridge.updates.getState()");
  const find = (session: DevTools, name: string, element: string, ms?: number) =>
    until(name, async () => (await session.evaluate<Point | null>(element)) ?? undefined, ms);
  /** Opens a thread by its sidebar row over DevTools and waits for its route. */
  const openThread = async (session: DevTools, key: string) => {
    const cdp = await devtoolsInput(session);
    await until(
      `thread ${key} open`,
      async () => {
        await cdp.press("Escape");
        const row = await session.evaluate<Point | null>(
          locate(`${THREAD_ROW}[data-thread-item=${JSON.stringify(key)}]`, null),
        );
        if (row === null) return undefined;
        await cdp.click(row);
        await NodeTimersPromises.setTimeout(300);
        return (await session.evaluate<string | null>(ACTIVE_THREAD)) === key ? true : undefined;
      },
      120_000,
    );
  };

  try {
    for (const dir of [...host.dirs, assets, NodePath.join(noliHome, "userdata")]) {
      await NodeFSP.mkdir(dir, { recursive: true, mode: 0o700 });
    }
    // An older snapshot on purpose, as smoke-desktop-app.ts seeds: one project, two threads.
    await NodeFSP.copyFile(FIXTURE_DB, NodePath.join(noliHome, "userdata/statev2.sqlite"));
    await NodeFSP.copyFile(scratch.candidate, payload);
    const sha = (await digest(scratch.candidate)).toString("hex");
    await host.install(sha);

    const key = throwawayKey();
    await NodeFSP.writeFile(`${payload}.sig`, await signPayload(key, payload, asset, version));
    const published = new Date().toISOString().replace(/\.\d+Z$/, "Z");
    await updateManifest([
      "build",
      "--version",
      version,
      "--tag",
      tag,
      "--assets",
      assets,
      "--published-at",
      published,
      "--public-key",
      key.wrapped,
      "--qualification-target",
      target,
      "--qualification-web",
      bases.web,
      "--out",
      manifestPath,
    ]);
    const manifest = JSON.parse(await NodeFSP.readFile(manifestPath, "utf8")) as {
      platforms: Record<string, { sha256: string }>;
    };
    NodeAssert.equal(manifest.platforms[target]?.sha256, sha, "Manifest and payload bytes differ");
    const urls = feedUrls(bases);
    release = {
      tag_name: tag,
      draft: false,
      prerelease: false,
      published_at: published,
      html_url: urls.releasePage(tag),
      assets: await Promise.all(
        [MANIFEST_ASSET, asset].map(async (name) => ({
          name,
          size: (await NodeFSP.stat(NodePath.join(assets, name))).size,
          state: "uploaded",
          browser_download_url: urls.asset(tag, name),
        })),
      ),
    };

    const env = {
      ...host.env,
      NOLI_UPDATE_QUALIFICATION: "1",
      NOLI_UPDATE_QUALIFICATION_API: bases.api,
      NOLI_UPDATE_QUALIFICATION_WEB: bases.web,
      NOLI_UPDATE_QUALIFICATION_PUBKEY: key.wrapped,
    };

    const child = host.launch(logs[0], env);
    const exited = NodeEvents.EventEmitter.once(child, "exit") as Promise<
      [number | null, NodeJS.Signals | null]
    >;
    const session = await attach(logs[0]);
    underTest = session;
    const offered = await until(
      "anonymous discovery of a self-installable offer",
      async () => {
        const view = await updateState(session);
        if (view.checkError) throw new Fatal(`Update check failed: ${view.checkError.message}`);
        if (view.install.kind !== "self" || view.offer?.selfInstall !== true) {
          throw new Error(
            `install ${JSON.stringify(view.install)}, offer ${JSON.stringify(view.offer)}`,
          );
        }
        return view;
      },
      120_000,
    );
    NodeAssert.notEqual(offered.currentVersion, version, "The baseline already runs the release");
    NodeAssert.equal(offered.offer?.version, version);
    NodeAssert.ok(
      apiRequests > 0 && manifestRequests > 0,
      "Discovery did not use the qualification feed",
    );
    NodeAssert.equal(payloadRequests, 0, "Discovery must not fetch the payload");
    await NodeAssert.rejects(
      NodeFSP.stat(host.journal),
      { code: "ENOENT" },
      "Discovery wrote a journal",
    );

    const input = await host.input(session);
    const baselinePid = await until("baseline main process", () => host.main(), 60_000);
    // Selecting the thread is setup, not what this proves, so it uses DevTools input; the draft
    // and the update clicks below are the system's real input.
    threadKey = await until(
      `"${THREAD_TITLE}" in the sidebar`,
      async () => (await session.evaluate<string | null>(ROW_KEY)) ?? undefined,
      180_000,
    );
    const thread = threadKey;
    await openThread(session, thread);
    console.log(`Draft thread: ${thread}`);

    /** A real click that must change the app; retried once at freshly read coordinates. */
    const realClick = async (name: string, element: string, landed: () => Promise<boolean>) => {
      for (let attempt = 1; attempt <= 2; attempt++) {
        const point = await find(session, name, element);
        await input.click(point);
        const hit = await until(name, async () => ((await landed()) ? true : undefined), 5_000)
          .then(() => true)
          .catch(() => false);
        console.log(
          `${name}: real click ${attempt} at (${Math.round(point.x)}, ${Math.round(point.y)}) of ${point.innerWidth}x${point.innerHeight} ${hit ? "landed" : "missed"}`,
        );
        if (hit) return;
      }
      throw new Error(`${name}: both real clicks missed`);
    };

    // The verification launch reads the composer over DevTools, after the draft has survived
    // the update's relaunch and that build's restart.
    const marker = `draft-survived-desktop-update-${NodeCrypto.randomUUID()}`;
    await realClick("the thread's composer", locate(COMPOSER, ""), async () =>
      session.evaluate<boolean>(
        `!!document.activeElement?.closest(${JSON.stringify(COMPOSER)}) && (${ACTIVE_THREAD}) === ${JSON.stringify(thread)}`,
      ),
    );
    await input.type(marker);
    await until(`draft typed into the composer of ${thread}`, async () => {
      const active = await session.evaluate<string | null>(ACTIVE_THREAD);
      if (active !== thread) throw new Fatal(`The draft was typed while ${active} was open`);
      return (await session.evaluate<string>(COMPOSER_TEXT)) === marker ? true : undefined;
    });

    await realClick(
      "sidebar update notice",
      locate("button", `Update to ${version}`),
      async () =>
        (await session.evaluate<Point | null>(locate("button", "Update and relaunch"))) !== null,
    );
    // The baseline may exit before it answers; a closed session counts as started.
    await realClick('"Update and relaunch" button', locate("button", "Update and relaunch"), () =>
      updateState(session).then(
        (view) => view.operation !== null || view.failure !== null,
        () => true,
      ),
    );

    const phases: string[] = [];
    const watch = (async () => {
      for (;;) {
        const view = await updateState(session).catch(() => null);
        if (view === null) return;
        if (view.failure) throw new Fatal(`Update failed: ${view.failure.message}`);
        const phase = view.operation?.phase;
        if (phase !== undefined && phases.at(-1) !== phase) phases.push(phase);
        await NodeTimersPromises.setTimeout(100);
      }
    })();
    const [code, signal] = await Promise.race([
      exited,
      watch.then(() => exited),
      NodeTimersPromises.setTimeout(300_000, undefined, { ref: false }).then(() => {
        throw new Error("The baseline did not exit after the update was accepted");
      }),
    ]);
    NodeAssert.ok(phases.length > 0, "The click did not start an update");
    NodeAssert.equal(code, 0, `The baseline exited with ${code ?? signal}`);
    NodeAssert.equal(payloadRequests, 1, "An update must fetch the payload exactly once");
    await host.installed(sha);
    NodeAssert.equal(
      (await digest(scratch.candidate)).toString("hex"),
      sha,
      "The release file changed",
    );

    const relaunched = await until("relaunched app", () => host.main(baselinePid), 180_000);
    await until(
      "update journal resolved",
      async () => {
        const attempt = await NodeFSP.readFile(NodePath.join(host.journal, "attempt.json"), "utf8")
          .then((json) => JSON.parse(json) as { phase: string; message?: string })
          .catch(() => null);
        if (attempt !== null && RECOVERY_PHASES.includes(attempt.phase)) {
          throw new Fatal(`The update needs recovery (${attempt.phase}): ${attempt.message}`);
        }
        const present = await NodeFSP.stat(host.journal).then(
          () => true,
          () => false,
        );
        if (present) throw new Error(`journal phase ${attempt?.phase ?? "(none)"}`);
        return true;
      },
      240_000,
    );

    const serverVersion = await until("bundled server version", async () => {
      for (const local of await host.listeners(new Set(await host.owned()))) {
        const split = local.lastIndexOf(":");
        const address = local.slice(0, split);
        const reachable =
          address === "*" || address === "0.0.0.0"
            ? "127.0.0.1"
            : address === "[::]"
              ? "[::1]"
              : address;
        const response = await fetch(
          `http://${reachable}:${local.slice(split + 1)}/.well-known/noli/environment`,
          { signal: AbortSignal.timeout(5_000) },
        ).catch(() => null);
        const body = response?.ok ? ((await response.json()) as { serverVersion?: unknown }) : null;
        if (typeof body?.serverVersion === "string") return body.serverVersion;
      }
      return undefined;
    });
    NodeAssert.equal(serverVersion, version, "The relaunched bundled server runs another version");

    await stopOwned(relaunched);
    host.launch(logs[1], env);
    const verifySession = await attach(logs[1]);
    underTest = verifySession;
    const verified = await until("installed version over DevTools", async () => {
      const view = await updateState(verifySession);
      return view.install.kind === "self" ? view : undefined;
    });
    NodeAssert.equal(verified.currentVersion, version, "The installed app reports another version");
    NodeAssert.equal(verified.recovery, null, "The installed app shows a recovery notice");
    NodeAssert.equal(verified.failure, null, "The installed app shows an update failure");
    await openThread(verifySession, thread);
    const restored = await until(
      `the composer of ${thread}`,
      async () => {
        const text = await verifySession.evaluate<string>(COMPOSER_TEXT);
        return text === marker ? text : undefined;
      },
      30_000,
    ).catch(async () => verifySession.evaluate<string>(COMPOSER_TEXT));
    NodeAssert.equal(
      restored,
      marker,
      `The composer of thread ${thread} ("${THREAD_TITLE}") does not hold the unsent draft after the relaunch`,
    );
    const extra = await host.extra();
    NodeAssert.deepEqual(violations, [], "The updater sent an unexpected request");
    await stopOwned(await host.main());

    await NodeFSP.writeFile(
      reportPath,
      `${JSON.stringify({
        target,
        asset,
        sha256: sha,
        fromVersion: offered.currentVersion,
        version: verified.currentVersion,
        serverVersion,
        offerId: offered.offer?.id,
        phases,
        feed: { apiRequests, manifestRequests, payloadRequests },
        draftRestored: true,
        journalResolved: true,
        ...extra,
        result: "passed",
      })}\n`,
      { flag: "wx" },
    );
    console.log(`Qualified ${asset} (${sha}): ${offered.currentVersion} -> ${version}`);
  } catch (error) {
    if (underTest !== undefined) {
      const at = (name: string) => NodePath.join(NodePath.dirname(reportPath), name);
      const view = underTest;
      const shot = await view
        .call<{ data: string }>("Page.captureScreenshot", { format: "png" })
        .catch(() => null);
      if (shot !== null) await NodeFSP.writeFile(at("failure-screenshot.png"), shot.data, "base64");
      const state = {
        error: error instanceof Error ? error.message : String(error),
        update: await updateState(view).catch(String),
        url: await view.evaluate<string>("location.href").catch(String),
        thread: threadKey,
        activeThread: await view.evaluate<string | null>(ACTIVE_THREAD).catch(String),
        composer: await view.evaluate<string>(COMPOSER_TEXT).catch(String),
        sidebar: await view.evaluate<unknown>(SIDEBAR).catch(String),
        text: await view.evaluate<string>("document.body.innerText.slice(0, 20000)").catch(String),
      };
      await NodeFSP.writeFile(at("failure-state.json"), `${JSON.stringify(state, null, 2)}\n`);
      console.error(`--- failure capture: screenshot ${shot !== null}, state written`);
    }
    const userLogs = NodePath.join(noliHome, "userdata/logs");
    const names = await NodeFSP.readdir(userLogs).catch(() => []);
    for (const file of [...logs, ...names.map((name) => NodePath.join(userLogs, name))]) {
      const text = await NodeFSP.readFile(file, "utf8").catch(() => null);
      if (text) console.error(`--- ${NodePath.basename(file)}\n${text.slice(-6_000)}`);
    }
    const pids = await host.owned().catch(() => []);
    if (pids.length > 0) {
      const ps = await execFile("ps", ["-ww", "-o", "pid=,ppid=,command=", "-p", pids.join(",")])
        .then((result) => result.stdout)
        .catch(() => "");
      console.error(`--- processes\n${ps}`);
    }
    throw error;
  } finally {
    for (const session of sessions) session.close();
    feed.closeAllConnections();
    feed.close();
    await stopOwned();
    await NodeFSP.rm(root, { recursive: true, force: true });
  }
}

const target = values.target ?? "";
if (values.help) {
  console.log(USAGE);
} else if (!Object.hasOwn(HOSTS, target)) {
  console.error(USAGE);
  process.exitCode = 2;
} else if (isLinuxTarget(target) && process.env.NOLI_QUALIFY_ROOT === undefined) {
  // A short root keeps the server's Unix socket paths under the length limit. Port plan 7: no
  // session bus, so the bus address names a socket that never exists; unset would fall back to
  // the owner's /run/user bus.
  const root = await NodeFSP.mkdtemp("/tmp/nq-");
  try {
    await NodeFSP.mkdir(NodePath.join(root, "run"), { mode: 0o700 });
    const nested = NodeChildProcess.spawn(
      "xvfb-run",
      [
        "-a",
        "-s",
        "-screen 0 1440x1000x24",
        process.execPath,
        ...process.execArgv,
        ...process.argv.slice(1),
      ],
      {
        env: {
          PATH: process.env.PATH,
          // Not the app's HOME, which marks the processes cleanup may stop.
          HOME: root,
          XDG_RUNTIME_DIR: NodePath.join(root, "run"),
          DBUS_SESSION_BUS_ADDRESS: `unix:path=${NodePath.join(root, "no-bus")}`,
          NOLI_QUALIFY_ROOT: root,
        },
        stdio: "inherit",
      },
    );
    const [code, signal] = (await NodeEvents.EventEmitter.once(nested, "exit")) as [
      number | null,
      NodeJS.Signals | null,
    ];
    process.exitCode = code ?? (signal === null ? 1 : 128);
  } finally {
    await NodeFSP.rm(root, { recursive: true, force: true });
  }
} else {
  await qualify(target as UpdateTarget);
}
