#!/usr/bin/env node
// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalTimers:off globalDate:off globalFetch:off extendsNativeError:off
// Qualifies a Linux release (port plan 8.1): an older AppImage finds a signed offer on a loopback
// feed, a real click on "Update and relaunch" installs it, and the new AppImage relaunches with the
// unsent draft intact. Needs xvfb-run, dbus-run-session, xdotool, xclip and ss; without FUSE, set
// APPIMAGE_EXTRACT_AND_RUN=1.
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

const USAGE =
  "Usage: node scripts/qualify-desktop-update.ts --old <older.AppImage> --new <Noli_X.Y.Z_amd64.AppImage> --version <X.Y.Z> --report <report.json>";
const TARGET: UpdateTarget = "linux-x86_64-appimage";
const FIXTURE_DB = NodePath.join(import.meta.dirname, "fixtures/desktop-launch/statev2.sqlite");
const THREAD_TITLE = "Release launch check";
const COMPOSER = '[data-testid="composer-editor"]';
const RECOVERY_PHASES = ["interrupted", "relaunch_failed", "health_failed"];

const { values } = NodeUtil.parseArgs({
  options: {
    old: { type: "string" },
    new: { type: "string" },
    version: { type: "string" },
    report: { type: "string" },
    help: { type: "boolean", short: "h" },
  },
});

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

  evaluate<T>(expression: string): Promise<T> {
    const id = ++this.#next;
    const { promise, resolve, reject } = Promise.withResolvers<unknown>();
    this.#pending.set(id, { resolve, reject });
    this.#socket.send(
      JSON.stringify({
        id,
        method: "Runtime.evaluate",
        params: { expression, awaitPromise: true, returnByValue: true },
      }),
    );
    const timer = setTimeout(() => {
      this.#pending.delete(id);
      reject(new Error("DevTools evaluation deadline"));
    }, 15_000);
    timer.unref();
    return promise.then((raw) => {
      clearTimeout(timer);
      const result = raw as {
        result: { value?: unknown };
        exceptionDetails?: { text: string; exception?: { description?: string } };
      };
      if (result.exceptionDetails) {
        const details = result.exceptionDetails;
        throw new Error(details.exception?.description ?? details.text);
      }
      return result.result.value as T;
    });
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

async function qualify(): Promise<void> {
  const { old, new: candidate, version, report } = values;
  NodeAssert.ok(old && candidate && version && report, USAGE);
  NodeAssert.ok(
    // oxlint-disable-next-line noli/no-global-process-runtime -- Standalone Node tooling has no Effect runtime.
    process.platform === "linux" && process.arch === "x64",
    `${TARGET} qualifies on x64 Linux`,
  );
  NodeAssert.ok(/^\d+\.\d+\.\d+$/.test(version), "Qualification requires a stable release version");
  const asset = targetAssetName(TARGET, version);
  NodeAssert.equal(
    NodePath.basename(candidate),
    asset,
    "The release AppImage needs its asset name",
  );
  const reportPath = NodePath.resolve(report);
  await NodeAssert.rejects(
    NodeFSP.stat(reportPath),
    { code: "ENOENT" },
    "The report already exists",
  );

  const root = process.env.NOLI_QUALIFY_ROOT!;
  const appimage = NodePath.join(root, "Noli.AppImage");
  const journal = NodePath.join(root, `.${NodePath.basename(appimage)}.noli-update`);
  const assets = NodePath.join(root, "assets");
  const payload = NodePath.join(assets, asset);
  const manifestPath = NodePath.join(assets, MANIFEST_ASSET);
  const home = NodePath.join(root, "home");
  const noliHome = NodePath.join(root, "noli");
  const logs = [NodePath.join(root, "old.log"), NodePath.join(root, "verify.log")] as const;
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
  const execFile = NodeUtil.promisify(NodeChildProcess.execFile);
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
  const stopOwned = async (first?: number) => {
    const signal = (pid: number, name: NodeJS.Signals) => {
      try {
        process.kill(pid, name);
      } catch {
        // Already exited.
      }
    };
    if (first !== undefined) signal(first, "SIGTERM");
    for (let i = 0; i < 150 && (await owned()).length > 0; i++) {
      if (i === 50) for (const pid of await owned()) signal(pid, "SIGTERM");
      await NodeTimersPromises.setTimeout(200);
    }
    for (const pid of await owned()) signal(pid, "SIGKILL");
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
  const click = (target: AppWindow, point: Point) =>
    xdo(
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
  const launch = (log: string) => {
    const fd = NodeFS.openSync(log, "a", 0o600);
    try {
      return NodeChildProcess.spawn(
        appimage,
        [
          "--remote-debugging-port=0",
          "--remote-debugging-address=127.0.0.1",
          "--password-store=basic",
        ],
        { cwd: root, env: childEnv, stdio: ["ignore", fd, fd] },
      );
    } finally {
      NodeFS.closeSync(fd);
    }
  };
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

  let childEnv: Record<string, string> = {};
  try {
    for (const dir of [...Object.values(dirs), assets, NodePath.join(noliHome, "userdata")]) {
      await NodeFSP.mkdir(dir, { recursive: true, mode: 0o700 });
    }
    // An older snapshot on purpose, as smoke-desktop-app.ts seeds: one project, two threads.
    await NodeFSP.copyFile(FIXTURE_DB, NodePath.join(noliHome, "userdata/statev2.sqlite"));
    await NodeFSP.copyFile(old, appimage);
    await NodeFSP.chmod(appimage, 0o700);
    await NodeFSP.copyFile(candidate, payload);
    const sha = (await digest(candidate)).toString("hex");
    NodeAssert.notEqual(
      (await digest(appimage)).toString("hex"),
      sha,
      "The baseline must be an older package",
    );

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
      TARGET,
      "--qualification-web",
      bases.web,
      "--out",
      manifestPath,
    ]);
    const manifest = JSON.parse(await NodeFSP.readFile(manifestPath, "utf8")) as {
      platforms: Record<string, { sha256: string }>;
    };
    NodeAssert.equal(manifest.platforms[TARGET]?.sha256, sha, "Manifest and payload bytes differ");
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

    childEnv = {
      ...display,
      LANG: "en_US.UTF-8",
      ...dirs,
      NOLI_UPDATE_QUALIFICATION: "1",
      NOLI_UPDATE_QUALIFICATION_API: bases.api,
      NOLI_UPDATE_QUALIFICATION_WEB: bases.web,
      NOLI_UPDATE_QUALIFICATION_PUBKEY: key.wrapped,
      ...(process.env.APPIMAGE_EXTRACT_AND_RUN === "1" ? { APPIMAGE_EXTRACT_AND_RUN: "1" } : {}),
    };

    const child = launch(logs[0]);
    const exited = NodeEvents.EventEmitter.once(child, "exit") as Promise<
      [number | null, NodeJS.Signals | null]
    >;
    const session = await attach(logs[0]);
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
      NodeFSP.stat(journal),
      { code: "ENOENT" },
      "Discovery wrote a journal",
    );

    const baseline = await until("baseline window", () => mainWindow(), 60_000);
    const row = await until(
      `"${THREAD_TITLE}" in the sidebar`,
      async () => {
        const point = await session.evaluate<Point | null>(
          locate("li[data-thread-item]", THREAD_TITLE, false),
        );
        return point ?? undefined;
      },
      180_000,
    );
    await click(baseline, row);
    const composer = await until("empty composer", async () => {
      const point = await session.evaluate<Point | null>(locate(COMPOSER, ""));
      return point ?? undefined;
    });
    // No spaces: the clipboard read after the relaunch must compare byte for byte.
    const marker = `draft-survived-desktop-update-${NodeCrypto.randomUUID()}`;
    await click(baseline, composer);
    await xdo("type", "--clearmodifiers", "--delay", "1", marker);
    await until("draft typed into the composer", async () =>
      (await session.evaluate<string>(
        `document.querySelector(${JSON.stringify(COMPOSER)})?.textContent.trim() ?? ""`,
      )) === marker
        ? true
        : undefined,
    );

    const pill = await until("sidebar update notice", async () => {
      const point = await session.evaluate<Point | null>(locate("button", `Update to ${version}`));
      return point ?? undefined;
    });
    await click(baseline, pill);
    const install = await until('"Update and relaunch" button', async () => {
      const point = await session.evaluate<Point | null>(locate("button", "Update and relaunch"));
      return point ?? undefined;
    });
    await click(baseline, install);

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
    NodeAssert.equal((await digest(appimage)).toString("hex"), sha, "Installed bytes differ");
    NodeAssert.equal((await digest(candidate)).toString("hex"), sha, "The release file changed");

    const relaunched = await until("relaunched window", () => mainWindow(baseline.pid), 180_000);
    await until(
      "update journal resolved",
      async () => {
        const attempt = await NodeFSP.readFile(NodePath.join(journal, "attempt.json"), "utf8")
          .then((json) => JSON.parse(json) as { phase: string; message?: string })
          .catch(() => null);
        if (attempt !== null && RECOVERY_PHASES.includes(attempt.phase)) {
          throw new Fatal(`The update needs recovery (${attempt.phase}): ${attempt.message}`);
        }
        const present = await NodeFSP.stat(journal).then(
          () => true,
          () => false,
        );
        if (present) throw new Error(`journal phase ${attempt?.phase ?? "(none)"}`);
        return true;
      },
      240_000,
    );

    const serverVersion = await until("bundled server version", async () => {
      const pids = new Set(await owned());
      for (const line of (await command("ss", ["-H", "-ltnp"])).split("\n")) {
        if (![...line.matchAll(/pid=(\d+)/g)].some((match) => pids.has(Number(match[1])))) continue;
        const local = line.trim().split(/\s+/)[3] ?? "";
        const split = local.lastIndexOf(":");
        const host = local.slice(0, split);
        const address =
          host === "*" || host === "0.0.0.0" ? "127.0.0.1" : host === "[::]" ? "[::1]" : host;
        const response = await fetch(
          `http://${address}:${local.slice(split + 1)}/.well-known/noli/environment`,
          { signal: AbortSignal.timeout(5_000) },
        ).catch(() => null);
        const body = response?.ok ? ((await response.json()) as { serverVersion?: unknown }) : null;
        if (typeof body?.serverVersion === "string") return body.serverVersion;
      }
      return undefined;
    });
    NodeAssert.equal(serverVersion, version, "The relaunched bundled server runs another version");

    // The relaunch drops command-line switches, so this process has no DevTools: real input and
    // the X clipboard observe the restored composer.
    await until("unsent draft restored after the relaunch", async () => {
      await xdo("windowfocus", "--sync", relaunched.id, "key", "Escape");
      await click(relaunched, row);
      await NodeTimersPromises.setTimeout(300);
      await click(relaunched, composer);
      await xdo("key", "--clearmodifiers", "ctrl+a", "ctrl+c");
      const clip = await command("timeout", ["2", "xclip", "-selection", "clipboard", "-out"]);
      return clip === marker ? true : undefined;
    });

    await stopOwned(relaunched.pid);
    launch(logs[1]);
    const verifySession = await attach(logs[1]);
    const verified = await until("installed version over DevTools", async () => {
      const view = await updateState(verifySession);
      return view.install.kind === "self" ? view : undefined;
    });
    NodeAssert.equal(verified.currentVersion, version, "The installed app reports another version");
    NodeAssert.equal(verified.recovery, null, "The installed app shows a recovery notice");
    NodeAssert.equal(verified.failure, null, "The installed app shows an update failure");
    NodeAssert.deepEqual(violations, [], "The updater sent an unexpected request");
    await stopOwned((await mainWindow())?.pid);

    await NodeFSP.writeFile(
      reportPath,
      `${JSON.stringify({
        target: TARGET,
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
        result: "passed",
      })}\n`,
      { flag: "wx" },
    );
    console.log(`Qualified ${asset} (${sha}): ${offered.currentVersion} -> ${version}`);
  } catch (error) {
    const userLogs = NodePath.join(noliHome, "userdata/logs");
    const names = await NodeFSP.readdir(userLogs).catch(() => []);
    for (const file of [...logs, ...names.map((name) => NodePath.join(userLogs, name))]) {
      const text = await NodeFSP.readFile(file, "utf8").catch(() => null);
      if (text) console.error(`--- ${NodePath.basename(file)}\n${text.slice(-6_000)}`);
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

if (values.help) {
  console.log(USAGE);
} else if (process.env.NOLI_QUALIFY_ROOT === undefined) {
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
  await qualify();
}
