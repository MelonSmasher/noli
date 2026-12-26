// oxlint-disable effecttsgo/node-builtin-import -- These tests stage a home, a signed release feed on loopback and real version executables on disk.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeZlib from "node:zlib";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { afterEach, describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import {
  feedUrls,
  MANIFEST_ASSET,
  MANIFEST_SCHEMA,
  serializeManifest,
  targetAssetName,
  UPDATE_REPOSITORY,
} from "@noli/shared/updateManifest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import * as ServerConfig from "../config.ts";
import * as ProcessRunner from "../processRunner.ts";
import * as UserService from "../service/UserService.ts";
import * as HeadlessUpdate from "./HeadlessUpdate.ts";

const TAG = "v2.0.0";
const ARCHIVE = targetAssetName("linux-x86_64-server", "2.0.0");
const DARWIN_ARCHIVE = targetAssetName("darwin-aarch64-server", "2.0.0");
const TOP = "noli-2.0.0-linux-x64";
const UID = 501;
// No process has this id, so an unfinished attempt it wrote reads as interrupted.
const DEAD_PID = 2_147_483_646;

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).toReversed()) await cleanup();
});

interface Keys {
  readonly privateKey: NodeCrypto.KeyObject;
  readonly keyId: Buffer;
  readonly wrapped: string;
}

// A minimal prehashed minisign signer, matching what Tauri's signer emits.
function generateKeys(): Keys {
  const { privateKey, publicKey } = NodeCrypto.generateKeyPairSync("ed25519");
  const keyId = NodeCrypto.randomBytes(8);
  const raw = Buffer.from(publicKey.export({ format: "jwk" }).x!, "base64url");
  const encoded = Buffer.concat([Buffer.from("Ed"), keyId, raw]).toString("base64");
  const wrapped = Buffer.from(`untrusted comment: minisign public key\n${encoded}\n`).toString(
    "base64",
  );
  return { privateKey, keyId, wrapped };
}

function sign(keys: Keys, bytes: Uint8Array, name: string, version: string): string {
  const comment = `timestamp:1700000000\tfile:${name}\tversion:${version}`;
  const prehash = NodeCrypto.createHash("blake2b512").update(bytes).digest();
  const signature = NodeCrypto.sign(null, prehash, keys.privateKey);
  const global = NodeCrypto.sign(
    null,
    Buffer.concat([signature, Buffer.from(comment)]),
    keys.privateKey,
  );
  const line = Buffer.concat([Buffer.from("ED"), keys.keyId, signature]).toString("base64");
  return Buffer.from(
    `untrusted comment: signature from tauri secret key\n${line}\ntrusted comment: ${comment}\n${global.toString("base64")}\n`,
  ).toString("base64");
}

interface Entry {
  readonly name: string;
  readonly type: "0" | "5";
  readonly body?: string;
  readonly mode: number;
}

const octal = (value: number, length: number) => `${value.toString(8).padStart(length - 1, "0")}\0`;

function tarGz(entries: ReadonlyArray<Entry>): Buffer {
  const parts: Array<Buffer> = [];
  for (const entry of entries) {
    const body = Buffer.from(entry.body ?? "");
    const header = Buffer.alloc(512);
    header.write(entry.name, 0, 100);
    header.write(octal(entry.mode, 8), 100);
    header.write(octal(0, 8), 108);
    header.write(octal(0, 8), 116);
    header.write(octal(body.length, 12), 124);
    header.write(octal(0, 12), 136);
    header.write("        ", 148);
    header.write(entry.type, 156);
    header.write("ustar\0", 257);
    header.write("00", 263);
    let sum = 0;
    for (const byte of header) sum += byte;
    header.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148);
    parts.push(header, body, Buffer.alloc((512 - (body.length % 512)) % 512));
  }
  parts.push(Buffer.alloc(1024));
  return NodeZlib.gzipSync(Buffer.concat(parts));
}

const versionScript = (version: string) => `#!/bin/sh\necho "noli v${version}"\n`;

/** An installed version folder as `install.sh` leaves it. */
function installVersion(lib: string, version: string): void {
  const dir = NodePath.join(lib, version);
  NodeFS.mkdirSync(dir, { recursive: true });
  NodeFS.writeFileSync(NodePath.join(dir, "noli"), versionScript(version), { mode: 0o755 });
  NodeFS.writeFileSync(NodePath.join(dir, "install.sh"), "#!/bin/sh\n", { mode: 0o755 });
}

interface FixtureOptions {
  /** The manifest's digest or the payload's signature does not match the archive. */
  readonly tamper?: "digest" | "signature";
  /** The restarted service comes up on the new version. */
  readonly healthy?: boolean;
  /** The restarted service is still copying the database when the health check ends. */
  readonly copying?: boolean;
  /** Runs `noli` from outside `~/.local/lib/noli`, or from where the `.deb` puts it. */
  readonly executable?: "installed" | "elsewhere" | "package";
  /** The system the server runs on; the release has a package for both. */
  readonly system?: "linux" | "darwin";
}

async function fixture(options: FixtureOptions = {}) {
  const root = NodeFS.realpathSync(
    NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-headless-update-")),
  );
  cleanups.push(() => NodeFS.rmSync(root, { recursive: true, force: true }));
  const home = NodePath.join(root, "home");
  const lib = NodePath.join(home, ".local", "lib", "noli");
  installVersion(lib, "0.9.0");
  installVersion(lib, "1.0.0");
  NodeFS.symlinkSync("1.0.0", NodePath.join(lib, "current"));
  const baseDir = NodePath.join(root, "noli-home");
  const stateDir = NodePath.join(baseDir, "userdata");
  NodeFS.mkdirSync(stateDir, { recursive: true });

  const keys = generateKeys();
  const archive = tarGz([
    { name: `${TOP}/`, type: "5", mode: 0o755 },
    { name: `${TOP}/noli`, type: "0", body: versionScript("2.0.0"), mode: 0o755 },
    { name: `${TOP}/install.sh`, type: "0", body: "#!/bin/sh\n", mode: 0o755 },
  ]);
  const signed = options.tamper === "signature" ? Buffer.from("other bytes") : archive;
  const digested = options.tamper === "digest" ? Buffer.from("other bytes") : archive;

  const served = { version: "1.0.0" };
  const routes = new Map<string, () => Buffer>();
  const server = NodeHttp.createServer((request, response) => {
    if (request.url === "/.well-known/noli/environment") {
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify({ serverVersion: served.version }));
      return;
    }
    const body = routes.get(request.url ?? "");
    if (body === undefined) response.writeHead(404).end();
    else response.writeHead(200, { "content-length": String(body().length) }).end(body());
  });
  const listening = Promise.withResolvers<void>();
  server.listen(0, "127.0.0.1", () => listening.resolve());
  await listening.promise;
  cleanups.push(async () => {
    const closed = Promise.withResolvers<void>();
    server.closeAllConnections();
    server.close(() => closed.resolve());
    await closed.promise;
  });
  const origin = `http://127.0.0.1:${(server.address() as NodeNet.AddressInfo).port}`;
  const bases = { api: `${origin}/api`, web: `${origin}/web` };
  const urls = feedUrls(bases);
  const manifest = Buffer.from(
    serializeManifest({
      version: "2.0.0",
      notes: urls.releasePage(TAG),
      pub_date: "2026-01-01T00:00:00Z",
      platforms: {
        "linux-x86_64-server": {
          url: urls.asset(TAG, ARCHIVE),
          signature: sign(keys, signed, ARCHIVE, "2.0.0"),
          name: ARCHIVE,
          size: archive.length,
          sha256: NodeCrypto.createHash("sha256").update(digested).digest("hex"),
        },
        "darwin-aarch64-server": {
          url: urls.asset(TAG, DARWIN_ARCHIVE),
          signature: sign(keys, archive, DARWIN_ARCHIVE, "2.0.0"),
          name: DARWIN_ARCHIVE,
          size: archive.length,
          sha256: NodeCrypto.createHash("sha256").update(archive).digest("hex"),
        },
      },
      noli: { schema: MANIFEST_SCHEMA, repository: UPDATE_REPOSITORY, tag: TAG, channel: "stable" },
    }),
  );
  const release = Buffer.from(
    JSON.stringify({
      tag_name: TAG,
      draft: false,
      prerelease: false,
      published_at: "2026-01-01T00:00:00Z",
      html_url: urls.releasePage(TAG),
      assets: [
        [MANIFEST_ASSET, manifest],
        [ARCHIVE, archive],
        [DARWIN_ARCHIVE, archive],
      ].map(([name, bytes]) => ({
        name,
        size: (bytes as Buffer).length,
        state: "uploaded",
        browser_download_url: urls.asset(TAG, name as string),
      })),
    }),
  );
  const path = (url: string) => new URL(url).pathname;
  routes.set(path(urls.latestRelease), () => release);
  routes.set(path(urls.asset(TAG, MANIFEST_ASSET)), () => manifest);
  routes.set(path(urls.asset(TAG, ARCHIVE)), () => archive);
  routes.set(path(urls.asset(TAG, DARWIN_ARCHIVE)), () => archive);

  NodeFS.writeFileSync(
    NodePath.join(stateDir, "server-runtime.json"),
    JSON.stringify({
      version: 1,
      pid: process.pid,
      port: Number(new URL(origin).port),
      origin,
      startedAt: "2026-01-01T00:00:00.000Z",
    }),
  );

  const calls: Array<string> = [];
  const current = () => NodeFS.readlinkSync(NodePath.join(lib, "current"));
  const userService: UserService.UserService["Service"] = {
    install: Effect.sync(() => {
      calls.push("install");
      served.version = current();
      return { manager: "systemd", unitPath: "noli.service", replaced: true, lingerOff: false };
    }),
    uninstall: Effect.die("not used"),
    status: Effect.succeed({
      manager: "systemd",
      unitPath: "noli.service",
      unit: "managed",
      running: true,
    }),
    restart: Effect.sync(() => {
      calls.push("restart");
      // The new build backs the database up before migrating it.
      const copy = NodePath.join(stateDir, "statev2.sqlite.pre-migration-v40");
      if (options.copying === true) {
        NodeFS.writeFileSync(`${copy}.partial`, "co");
        NodeFS.writeFileSync(`${copy}.partial-journal`, "");
      } else NodeFS.writeFileSync(copy, "copy");
      if (options.healthy !== false) served.version = current();
    }),
  };

  const executable =
    options.executable === "elsewhere"
      ? NodePath.join(root, "elsewhere", "noli")
      : options.executable === "package"
        ? "/usr/lib/noli/noli"
        : undefined;
  // Starting an update in the background is recorded, not run; every other command runs.
  const detached: Array<ReadonlyArray<string>> = [];
  const layerRunner = Layer.effect(
    ProcessRunner.ProcessRunner,
    Effect.gen(function* () {
      const real = yield* ProcessRunner.ProcessRunner;
      return ProcessRunner.ProcessRunner.of({
        run: (input) =>
          input.command === "systemd-run" || input.command === "launchctl"
            ? Effect.sync(() => {
                detached.push([input.command, ...input.args]);
                return {
                  stdout: "",
                  stderr: "",
                  code: ChildProcessSpawner.ExitCode(0),
                  timedOut: false,
                  stdoutTruncated: false,
                  stderrTruncated: false,
                  stdoutInvalidUtf8: false,
                  stderrInvalidUtf8: false,
                };
              })
            : real.run(input),
      });
    }),
  ).pipe(Layer.provide(ProcessRunner.layer));
  const darwin = options.system === "darwin";
  const provide = <A, E>(
    use: (updates: HeadlessUpdate.HeadlessUpdate["Service"]) => Effect.Effect<A, E>,
    version = "1.0.0",
  ) =>
    HeadlessUpdate.HeadlessUpdate.pipe(
      Effect.flatMap(use),
      Effect.provide(
        HeadlessUpdate.layer({ healthTimeout: "400 millis", healthInterval: "20 millis" }).pipe(
          Layer.provide(Layer.succeed(UserService.UserService, userService)),
          Layer.provide(layerRunner),
          Layer.provide(FetchHttpClient.layer),
          Layer.provide(ServerConfig.layerTest(root, baseDir)),
          Layer.provide(NodeServices.layer),
        ),
      ),
      Effect.provideService(HostProcess.HomeDirectory, home),
      Effect.provideService(
        HostProcess.ExecutablePath,
        executable ?? NodePath.join(lib, version, "noli"),
      ),
      Effect.provideService(HostProcess.Platform, darwin ? "darwin" : "linux"),
      Effect.provideService(HostProcess.Architecture, darwin ? "arm64" : "x64"),
      Effect.provideService(HostProcess.UserId, UID),
      Effect.provideService(HostProcess.Environment, {
        PATH: "/usr/bin:/bin",
        NOLI_UPDATE_QUALIFICATION: "1",
        NOLI_UPDATE_QUALIFICATION_API: bases.api,
        NOLI_UPDATE_QUALIFICATION_WEB: bases.web,
        NOLI_UPDATE_QUALIFICATION_PUBKEY: keys.wrapped,
      }),
    );
  /** The restarted service finishes a start that outlasted the health check. */
  const comeUp = () => {
    served.version = current();
  };
  return { home, lib, baseDir, calls, detached, provide, comeUp };
}

const listing = (lib: string) => NodeFS.readdirSync(lib).toSorted();
const currentOf = (lib: string) => NodeFS.readlinkSync(NodePath.join(lib, "current"));
const attemptOf = (lib: string) =>
  JSON.parse(NodeFS.readFileSync(NodePath.join(lib, "update-attempt.json"), "utf8")) as {
    readonly phase: string;
    readonly from: string;
    readonly to: string;
  };

const writeLock = (lib: string, pid: number) =>
  NodeFS.writeFileSync(NodePath.join(lib, "update.lock"), JSON.stringify({ pid, to: "2.0.0" }));
const lockOf = (lib: string): unknown =>
  JSON.parse(NodeFS.readFileSync(NodePath.join(lib, "update.lock"), "utf8"));

/** Checks for the release, then installs it. */
const update = (updates: HeadlessUpdate.HeadlessUpdate["Service"], steps: Array<string> = []) =>
  updates.check.pipe(
    Effect.flatMap((offer) =>
      offer === null
        ? Effect.die("no offer")
        : updates.install(offer, (step) => Effect.sync(() => steps.push(step))),
    ),
  );

describe("HeadlessUpdate", () => {
  it.live("installs a verified release, swaps current and keeps the previous version", () =>
    Effect.gen(function* () {
      const { lib, calls, provide } = yield* Effect.promise(() => fixture());
      const steps: Array<string> = [];
      const result = yield* provide((updates) => update(updates, steps));

      expect(result).toEqual({ from: "1.0.0", to: "2.0.0", restarted: true, removed: ["0.9.0"] });
      expect(steps).toEqual(["download", "unpack", "switch", "restart", "health"]);
      expect(calls).toEqual(["restart"]);
      expect(currentOf(lib)).toBe("2.0.0");
      expect(listing(lib)).toEqual(["1.0.0", "2.0.0", "current"]);
      expect(NodeFS.readFileSync(NodePath.join(lib, "2.0.0", "noli"), "utf8")).toBe(
        versionScript("2.0.0"),
      );
      expect((NodeFS.statSync(NodePath.join(lib, "2.0.0", "noli")).mode & 0o111) !== 0).toBe(true);
    }),
  );

  it.live.each(["digest", "signature"] as const)(
    "leaves everything untouched when the %s does not verify",
    (tamper) =>
      Effect.gen(function* () {
        const { lib, calls, provide } = yield* Effect.promise(() => fixture({ tamper }));
        const before = listing(lib);
        const error = yield* provide((updates) => update(updates)).pipe(Effect.flip);

        expect(error).toMatchObject({
          _tag: "HeadlessUpdateVerifyError",
          code: tamper === "digest" ? "digest_mismatch" : "signature",
        });
        expect(listing(lib)).toEqual(before);
        expect(currentOf(lib)).toBe("1.0.0");
        expect(calls).toEqual([]);
      }),
  );

  it.live("records health_failed without rolling back and refuses the next update", () =>
    Effect.gen(function* () {
      const { lib, baseDir, provide } = yield* Effect.promise(() => fixture({ healthy: false }));
      const error = yield* provide((updates) => update(updates)).pipe(Effect.flip);

      expect(error).toMatchObject({ _tag: "HeadlessUpdateHealthError" });
      const backup = NodePath.join(baseDir, "userdata", "statev2.sqlite.pre-migration-v40");
      expect((error as Error).message).toContain(`cp '${backup}' `);
      expect((error as Error).message).toContain(
        `'${NodePath.join(lib, "1.0.0", "noli")}' update --rollback --base-dir '${baseDir}'`,
      );
      expect(currentOf(lib)).toBe("2.0.0");
      expect(listing(lib)).toEqual(["0.9.0", "1.0.0", "2.0.0", "current", "update-attempt.json"]);
      expect(attemptOf(lib)).toMatchObject({ phase: "health_failed", from: "1.0.0", to: "2.0.0" });

      const status = yield* provide((updates) => updates.status);
      expect(status.unresolved).not.toBeNull();
      expect(status.previous).toBe("1.0.0");
      const refused = yield* provide((updates) => update(updates)).pipe(Effect.flip);
      expect(refused).toMatchObject({ _tag: "HeadlessUpdateUnresolvedError" });
    }),
  );

  it.live("ends a failed attempt once the new version is up after all", () =>
    Effect.gen(function* () {
      const { lib, provide, comeUp } = yield* Effect.promise(() =>
        fixture({ healthy: false, copying: true }),
      );
      const error = yield* provide((updates) => update(updates)).pipe(Effect.flip);
      // Restoring the unfinished copy or its journal would destroy the database.
      expect((error as Error).message).not.toContain(".partial");
      expect((yield* provide((updates) => updates.meshStatus)).reason).toBe("unresolved");

      comeUp();
      const status = yield* provide((updates) => updates.status, "2.0.0");
      expect(status).toMatchObject({ attempt: null, unresolved: null, previous: "1.0.0" });
      // Another process may be updating: without the lock, the file is not this one's to remove.
      writeLock(lib, process.ppid);
      yield* provide((updates) => updates.settleLateStart, "2.0.0");
      const busy = yield* provide((updates) => updates.resolve, "2.0.0").pipe(Effect.flip);
      expect(busy).toMatchObject({ _tag: "HeadlessUpdateBusyError" });
      expect(listing(lib)).toContain("update-attempt.json");
      NodeFS.rmSync(NodePath.join(lib, "update.lock"));
      const overMesh = yield* provide((updates) => updates.meshStatus, "2.0.0");
      expect(overMesh).toMatchObject({ canUpdate: true });
      expect(overMesh).not.toHaveProperty("attempt");
      expect(listing(lib)).toEqual(["1.0.0", "2.0.0", "current"]);
    }),
  );

  it.live("keeps a version installed by hand when a late start settles", () =>
    Effect.gen(function* () {
      const { lib, provide } = yield* Effect.promise(() => fixture({ healthy: false }));
      yield* provide((updates) => update(updates)).pipe(Effect.flip);
      installVersion(lib, "3.0.0");
      NodeFS.rmSync(NodePath.join(lib, "current"));
      NodeFS.symlinkSync("3.0.0", NodePath.join(lib, "current"));

      yield* provide((updates) => updates.settleLateStart, "2.0.0");
      expect(listing(lib)).not.toContain("update-attempt.json");
      expect(listing(lib)).toContain("3.0.0");
    }),
  );

  it.live("rolls back to the previous version and clears the attempt", () =>
    Effect.gen(function* () {
      const { lib, calls, provide } = yield* Effect.promise(() => fixture({ healthy: false }));
      yield* provide((updates) => update(updates)).pipe(Effect.flip);

      const result = yield* provide((updates) => updates.rollback(() => Effect.void));
      expect(result).toEqual({ from: "2.0.0", to: "1.0.0", restarted: true });
      expect(calls).toEqual(["restart", "install"]);
      expect(currentOf(lib)).toBe("1.0.0");
      expect(listing(lib)).not.toContain("update-attempt.json");
    }),
  );

  it.live("resolves a failed attempt and reads an abandoned one as interrupted", () =>
    Effect.gen(function* () {
      const { lib, provide } = yield* Effect.promise(() => fixture({ healthy: false }));
      yield* provide((updates) => update(updates)).pipe(Effect.flip);

      const cleared = yield* provide((updates) => updates.resolve);
      expect(cleared).toMatchObject({ phase: "health_failed", to: "2.0.0" });
      expect(currentOf(lib)).toBe("2.0.0");
      expect((yield* provide((updates) => updates.status)).attempt).toBeNull();

      NodeFS.writeFileSync(
        NodePath.join(lib, "update-attempt.json"),
        JSON.stringify({
          schema: 1,
          attemptId: "abandoned",
          from: "1.0.0",
          to: "2.0.0",
          phase: "swapping",
          pid: DEAD_PID,
          startedAt: "2026-01-01T00:00:00.000Z",
          updatedAt: "2026-01-01T00:00:00.000Z",
        }),
      );
      const status = yield* provide((updates) => updates.status);
      expect(status.attempt).toMatchObject({ attemptId: "abandoned", phase: "interrupted" });
      expect(attemptOf(lib).phase).toBe("interrupted");
    }),
  );

  it.live(
    "refuses to run outside the installed layout, and still names the release over Mesh",
    () =>
      Effect.gen(function* () {
        const { lib, provide } = yield* Effect.promise(() => fixture({ executable: "elsewhere" }));
        const before = listing(lib);
        const error = yield* provide((updates) => update(updates)).pipe(Effect.flip);
        expect(error).toMatchObject({ _tag: "HeadlessUpdateNotInstalledError" });
        expect((error as Error).message).toContain("https://github.com/MelonSmasher/noli/releases");
        expect(listing(lib)).toEqual(before);
        const status = yield* provide((updates) => updates.meshStatus);
        expect(status).toMatchObject({
          canUpdate: false,
          reason: "not_installed",
          offer: { version: "2.0.0" },
        });
      }),
  );

  it.live("leaves a .deb install to apt", () =>
    Effect.gen(function* () {
      const { lib, calls, provide } = yield* Effect.promise(() =>
        fixture({ executable: "package" }),
      );
      const before = listing(lib);
      const error = yield* provide((updates) => update(updates)).pipe(Effect.flip);
      expect(error).toMatchObject({ _tag: "HeadlessUpdatePackagedError" });
      expect((error as Error).message).toContain("sudo apt install");
      expect(listing(lib)).toEqual(before);
      expect(calls).toEqual([]);
      const status = yield* provide((updates) => updates.meshStatus);
      expect(status).toMatchObject({
        canUpdate: false,
        reason: "package_manager",
        offer: { version: "2.0.0" },
      });
    }),
  );

  it.live("holds the update lock through the health check and replaces a stale one", () =>
    Effect.gen(function* () {
      const { lib, provide } = yield* Effect.promise(() => fixture());
      writeLock(lib, DEAD_PID);
      const held: Array<readonly [string, unknown]> = [];
      yield* provide((updates) =>
        updates.check.pipe(
          Effect.flatMap((offer) =>
            offer === null
              ? Effect.die("no offer")
              : updates.install(offer, (step) => Effect.sync(() => held.push([step, lockOf(lib)]))),
          ),
        ),
      );

      const lock = { pid: process.pid, to: "2.0.0" };
      expect(held).toEqual(
        ["download", "unpack", "switch", "restart", "health"].map((step) => [step, lock]),
      );
      expect(listing(lib)).not.toContain("update.lock");
    }),
  );

  it.live("refuses a second update while another one holds the lock", () =>
    Effect.gen(function* () {
      const { lib, calls, provide } = yield* Effect.promise(() => fixture());
      // The test runner's parent: alive, and not this process.
      writeLock(lib, process.ppid);
      const error = yield* provide((updates) => update(updates)).pipe(Effect.flip);

      expect(error).toMatchObject({ _tag: "HeadlessUpdateBusyError", pid: process.ppid });
      expect((error as Error).message).toContain("An update is already running");
      expect(currentOf(lib)).toBe("1.0.0");
      expect(calls).toEqual([]);
      expect(lockOf(lib)).toEqual({ pid: process.ppid, to: "2.0.0" });
      const status = yield* provide((updates) => updates.meshStatus);
      expect(status).toMatchObject({
        canUpdate: true,
        attempt: { phase: "downloading", to: "2.0.0" },
      });
    }),
  );

  it.live("starts a requested update in a systemd unit of its own, once, and follows it", () =>
    Effect.gen(function* () {
      const { lib, baseDir, detached, provide } = yield* Effect.promise(() => fixture());
      const [first, second, running, ended] = yield* provide((updates) =>
        Effect.gen(function* () {
          const first = yield* updates.startDetached();
          const second = yield* updates.startDetached();
          // The job takes the lock, then gives up before switching versions.
          writeLock(lib, process.ppid);
          const running = yield* updates.meshStatus;
          NodeFS.rmSync(NodePath.join(lib, "update.lock"));
          const ended = yield* updates.meshStatus;
          return [first, second, running, ended] as const;
        }),
      );

      expect(first).toMatchObject({
        v: 1,
        canUpdate: true,
        offer: { version: "2.0.0" },
        attempt: { phase: "starting", to: "2.0.0" },
      });
      expect(second.attempt).toEqual({ phase: "starting", to: "2.0.0" });
      expect(detached).toEqual([
        [
          "systemd-run",
          "--user",
          expect.stringMatching(/^--unit=noli-update-[0-9a-f-]{36}$/),
          "--collect",
          "--quiet",
          "--",
          NodePath.join(lib, "current", "noli"),
          "update",
          "--yes",
          "--release",
          "2.0.0",
          "--base-dir",
          baseDir,
        ],
      ]);
      expect(running.attempt).toEqual({ phase: "downloading", to: "2.0.0" });
      expect(ended).toMatchObject({
        canUpdate: true,
        offer: { version: "2.0.0" },
        attempt: { phase: "failed", to: "2.0.0" },
      });
    }),
  );

  it.live("starts nothing for a release that is no longer the one offered", () =>
    Effect.gen(function* () {
      const { detached, provide } = yield* Effect.promise(() => fixture());
      const status = yield* provide((updates) => updates.startDetached("1.9.0"));
      expect(status.offer).toEqual({ version: "2.0.0" });
      expect(status).not.toHaveProperty("attempt");
      expect(detached).toEqual([]);
    }),
  );

  it.live("starts a requested update on macOS as a one-shot launchd job", () =>
    Effect.gen(function* () {
      const { home, lib, baseDir, detached, provide } = yield* Effect.promise(() =>
        fixture({ system: "darwin" }),
      );
      const status = yield* provide((updates) => updates.startDetached());

      expect(status.attempt).toEqual({ phase: "starting", to: "2.0.0" });
      expect(detached).toHaveLength(1);
      const [command, verb, domain, plistPath = ""] = detached[0] ?? [];
      expect([command, verb, domain]).toEqual(["launchctl", "bootstrap", `gui/${UID}`]);
      expect(NodePath.dirname(plistPath)).toBe(NodePath.join(lib, "update-jobs"));
      const label = NodePath.basename(plistPath, ".plist");
      expect(label).toMatch(/^codes\.noli\.update\.[0-9a-f-]{36}$/);
      const plist = NodeFS.readFileSync(plistPath, "utf8");
      expect(plist).toContain(`<string>${label}</string>`);
      expect(plist).toContain(
        [
          NodePath.join(lib, "current", "noli"),
          "update",
          "--yes",
          "--release",
          "2.0.0",
          "--base-dir",
          baseDir,
        ]
          .map((argument) => `    <string>${argument}</string>`)
          .join("\n"),
      );
      expect(plist).toContain("<key>KeepAlive</key>\n  <false/>");
      expect(plist).toContain(NodePath.join(home, "Library", "Logs", "codes.noli.update.log"));
    }),
  );
});
