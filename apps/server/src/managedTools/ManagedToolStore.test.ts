// oxlint-disable effecttsgo/node-builtin-import -- These tests serve releases from a loopback HTTP server and inspect and damage the installed files on disk.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeZlib from "node:zlib";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { afterEach, describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import { qualificationFeed } from "@noli/shared/updateFeed";
import { PRODUCTION_PUBLIC_KEY } from "@noli/shared/updateManifest";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";

import * as ServerConfig from "../config.ts";
import * as ProcessRunner from "../processRunner.ts";
import { digestFromNpmIntegrity } from "./managedToolFetch.ts";
import * as ManagedToolStore from "./ManagedToolStore.ts";

const TOOL = "codex";
// No process has this id, so a lock it left reads as abandoned.
const DEAD_PID = 2_147_483_646;

interface Entry {
  readonly name: string;
  readonly type?: "0" | "2" | "5";
  readonly body?: string;
  readonly link?: string;
}

function tarGz(entries: ReadonlyArray<Entry>): Buffer {
  const parts: Array<Buffer> = [];
  for (const entry of entries) {
    const body = Buffer.from(entry.body ?? "");
    const block = Buffer.alloc(512);
    block.write(entry.name, 0, 100);
    block.write("0000755\0", 100);
    block.write("0000000\0", 108);
    block.write("0000000\0", 116);
    block.write(`${body.length.toString(8).padStart(11, "0")}\0`, 124);
    block.write("00000000000\0", 136);
    block.fill(" ", 148, 156);
    block.write(entry.type ?? "0", 156);
    block.write(entry.link ?? "", 157, 100);
    block.write("ustar\0", 257);
    block.write("00", 263);
    let sum = 0;
    for (const byte of block) sum += byte;
    block.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148);
    parts.push(block, body, Buffer.alloc((512 - (body.length % 512)) % 512));
  }
  parts.push(Buffer.alloc(1024));
  return NodeZlib.gzipSync(Buffer.concat(parts));
}

/** Like Noli's fixture: only `--version` in a cleared, isolated environment prints the version. */
const toolArchive = (output: string, extra = "") =>
  tarGz([
    { name: "package/", type: "5" },
    { name: "package/bin/", type: "5" },
    {
      name: "package/bin/tool",
      body: [
        "#!/bin/sh",
        '[ "$1" = --version ] || exit 7',
        '[ -z "$VITEST$OPENAI_API_KEY$ANTHROPIC_API_KEY" ] || exit 8',
        '[ "$HOME" = "$CODEX_HOME" ] || exit 9',
        `printf '%s\\n' '${output}'`,
        extra,
        "",
      ].join("\n"),
    },
  ]);

const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).toReversed()) await cleanup();
});

type Store = ManagedToolStore.ManagedToolStore["Service"];

interface Fixture {
  readonly root: string;
  readonly requests: Map<string, number>;
  /** Resolves once `/held.tgz` has started a body it never finishes. */
  readonly held: Promise<void>;
  readonly heldUrl: string;
  readonly publish: (version: string, archive?: Buffer) => ManagedToolStore.ManagedToolInstallPlan;
  /** A fresh store over the same base folder, as after a restart. */
  readonly restart: Effect.Effect<Store>;
}

async function makeFixture(platform: NodeJS.Platform): Promise<Fixture> {
  const baseDir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-managed-store-"));
  cleanups.push(() => NodeFSP.rm(baseDir, { recursive: true, force: true }));
  const bodies = new Map<string, Buffer>();
  const requests = new Map<string, number>();
  const held = Promise.withResolvers<void>();
  const server = NodeHttp.createServer((request, response) => {
    const path = request.url ?? "";
    requests.set(path, (requests.get(path) ?? 0) + 1);
    if (path === "/held.tgz") {
      response.writeHead(200);
      response.write(Buffer.alloc(16), () => held.resolve());
      return;
    }
    const body = bodies.get(path);
    if (body === undefined) response.writeHead(404).end();
    else response.writeHead(200).end(body);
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
  const feed = qualificationFeed(
    "1.0.0",
    { api: `${origin}/api`, web: `${origin}/web` },
    PRODUCTION_PUBLIC_KEY,
  );
  const publish = (version: string, archive = toolArchive(`codex-cli ${version}`)) => {
    const path = `/codex-${version}-${NodeCrypto.randomUUID()}.tgz`;
    bodies.set(path, archive);
    const integrity = `sha512-${NodeCrypto.createHash("sha512").update(archive).digest("base64")}`;
    return {
      tool: TOOL,
      version,
      offerId: NodeCrypto.randomBytes(16).toString("hex"),
      source: "npm",
      feed,
      url: `${origin}${path}`,
      redirects: "none",
      digest: digestFromNpmIntegrity(integrity)!,
      maxBytes: 1024 * 1024,
      payload: { _tag: "Archive", format: "tar.gz", top: "package" },
      executable: "package/bin/tool",
      versionOutput: `codex-cli ${version}`,
    } satisfies ManagedToolStore.ManagedToolInstallPlan;
  };
  const layer = ManagedToolStore.layer.pipe(
    Layer.provide(ProcessRunner.layer),
    Layer.provide(ServerConfig.layerTest(baseDir, baseDir)),
    Layer.provide(NodeServices.layer),
    Layer.provide(Layer.succeed(HostProcess.Platform, platform)),
  );
  return {
    root: NodePath.join(baseDir, "managed", TOOL),
    requests,
    held: held.promise,
    heldUrl: `${origin}/held.tgz`,
    publish,
    restart: ManagedToolStore.ManagedToolStore.pipe(Effect.provide(layer), Effect.orDie),
  };
}

const withStore = <A, E>(
  use: (f: Fixture, tools: Store) => Effect.Effect<A, E>,
  platform = HostProcess.Platform.defaultValue(),
) =>
  Effect.gen(function* () {
    const f = yield* Effect.promise(() => makeFixture(platform));
    return yield* use(f, yield* f.restart);
  });

const readActive = (root: string) => NodeFS.readFileSync(NodePath.join(root, "active.json"));
const releasesOf = (root: string) => NodeFS.readdirSync(NodePath.join(root, "releases")).toSorted();
/** Anything at the tool root besides its releases, selection and `current` link: staging, locks, temp files. */
const leftovers = (root: string) =>
  NodeFS.readdirSync(root).filter(
    (name) => name !== "releases" && name !== "active.json" && name !== "current",
  );
const executableOf = (root: string, release: ManagedToolStore.ManagedToolProvenance) =>
  NodePath.join(root, "releases", release.release, "files", ...release.executable.split("/"));

// The fixtures are POSIX shell executables.
describe.skipIf(HostProcess.Platform.defaultValue() === "win32")("ManagedToolStore", () => {
  it.live("keeps the active release and one previous, and rollback swaps them", () =>
    withStore((f, tools) =>
      Effect.gen(function* () {
        yield* tools.install(f.publish("1.2.3"));
        expect(yield* Effect.flip(tools.rollback(TOOL))).toBeInstanceOf(
          ManagedToolStore.ManagedToolNoRollbackError,
        );
        const second = yield* tools.install(f.publish("1.2.4"));
        const third = yield* tools.install(f.publish("1.2.5"));
        expect(releasesOf(f.root)).toStrictEqual([second.release, third.release].toSorted());
        expect(leftovers(f.root)).toStrictEqual([]);
        expect(third.release).toMatch(/^1\.2\.5-[0-9a-f-]{36}$/);
        expect(
          JSON.parse(
            NodeFS.readFileSync(
              NodePath.join(f.root, "releases", third.release, "provenance.json"),
              "utf8",
            ),
          ),
        ).toStrictEqual(third);
        expect(yield* tools.inspect(TOOL)).toStrictEqual({
          _tag: "Ready",
          active: third,
          previous: second,
        });

        expect(yield* tools.rollback(TOOL)).toStrictEqual(second);
        expect(yield* (yield* f.restart).inspect(TOOL)).toStrictEqual({
          _tag: "Ready",
          active: second,
          previous: third,
        });
        const lease = yield* Effect.scoped(tools.lease(TOOL));
        expect(lease.executablePath).toBe(executableOf(f.root, second));
        expect(yield* tools.rollback(TOOL)).toStrictEqual(third);
      }),
    ),
  );

  it.live("on Windows links by absolute path, and an old release still running waits", () =>
    withStore(
      (f, tools) =>
        Effect.gen(function* () {
          const linked = () => NodeFS.readlinkSync(NodePath.join(f.root, "current"));
          const filesOf = (release: ManagedToolStore.ManagedToolProvenance) =>
            NodePath.join(f.root, "releases", release.release, "files");
          const first = yield* tools.install(f.publish("1.2.3"));
          expect(linked()).toBe(filesOf(first));
          const second = yield* tools.install(f.publish("1.2.4"));
          expect(linked()).toBe(filesOf(second));
          yield* tools.rollback(TOOL);
          expect(linked()).toBe(filesOf(first));

          // Its files cannot be removed, as when a terminal still runs them.
          const running = NodePath.dirname(executableOf(f.root, second));
          NodeFS.chmodSync(running, 0o500);
          yield* tools.install(f.publish("1.2.5"));
          yield* tools.install(f.publish("1.2.6"));
          expect(releasesOf(f.root)).toContain(second.release);
          NodeFS.chmodSync(running, 0o700);
          yield* tools.install(f.publish("1.2.7"));
          expect(releasesOf(f.root)).toHaveLength(2);
          expect(leftovers(f.root)).toStrictEqual([]);
        }),
      "win32",
    ),
  );

  it.live("reports its phases, and the swap runs inside the caller's drain", () =>
    withStore((f, tools) =>
      Effect.gen(function* () {
        const events: Array<string> = [];
        yield* tools.install(f.publish("1.2.3"), {
          onPhase: (phase) => Effect.sync(() => events.push(phase)),
          aroundSwap: (swap) =>
            Effect.sync(() => events.push("drain")).pipe(
              Effect.andThen(swap),
              Effect.tap(() => Effect.sync(() => events.push("drained"))),
            ),
        });
        expect(events).toStrictEqual([
          "downloading",
          "installing",
          "verifying",
          "drain",
          "activating",
          "drained",
        ]);
      }),
    ),
  );

  it.live("a leased release stays on disk until its lease ends", () =>
    withStore((f, tools) =>
      Effect.gen(function* () {
        const first = yield* tools.install(f.publish("1.2.3"));
        const pinned = executableOf(f.root, first);
        yield* Effect.scoped(
          Effect.gen(function* () {
            yield* tools.lease(TOOL);
            yield* tools.install(f.publish("1.2.4"));
            yield* tools.install(f.publish("1.2.5"));
            expect(NodeFS.existsSync(pinned)).toBe(true);
          }),
        );
        yield* tools.install(f.publish("1.2.6"));
        expect(NodeFS.existsSync(pinned)).toBe(false);
        expect(releasesOf(f.root)).toHaveLength(2);
      }),
    ),
  );

  it.live("a failed install keeps the active release and leaves no staging", () =>
    withStore((f, tools) =>
      Effect.gen(function* () {
        yield* tools.install(f.publish("1.2.3"));
        const before = readActive(f.root);
        const releases = releasesOf(f.root);

        const wrongVersion = f.publish("1.2.4", toolArchive("unexpected version"));
        const probe = yield* Effect.flip(tools.install(wrongVersion));
        expect(probe).toMatchObject({ _tag: "ManagedToolProbeError", reason: "mismatch" });

        const tampered = { ...f.publish("1.2.4"), digest: f.publish("1.2.9").digest };
        const fetch = yield* Effect.flip(tools.install(tampered));
        expect(fetch).toMatchObject({ _tag: "ManagedToolFetchError", code: "digest_mismatch" });

        // Correct output cannot authorize an executable that rewrites itself during the probe.
        const selfModifying = f.publish(
          "1.2.4",
          toolArchive("codex-cli 1.2.4", `printf '\\n# changed\\n' >> "$0"`),
        );
        const changed = yield* Effect.flip(tools.install(selfModifying));
        expect(changed).toMatchObject({ _tag: "ManagedToolPackageError", reason: "changed" });

        const linked = f.publish(
          "1.2.4",
          tarGz([
            { name: "package/", type: "5" },
            { name: "package/bin/", type: "5" },
            { name: "package/bin/tool", type: "2", link: "../../escape" },
          ]),
        );
        const archive = yield* Effect.flip(tools.install(linked));
        expect(archive).toMatchObject({
          _tag: "ManagedToolPackageError",
          reason: "archive",
          archiveCode: "link",
        });

        expect(readActive(f.root)).toStrictEqual(before);
        expect(releasesOf(f.root)).toStrictEqual(releases);
        expect(leftovers(f.root)).toStrictEqual([]);
      }),
    ),
  );

  it.live("cancelling an install keeps the active release", () =>
    withStore((f, tools) =>
      Effect.gen(function* () {
        yield* tools.install(f.publish("1.2.3"));
        const before = readActive(f.root);
        const releases = releasesOf(f.root);
        const fiber = yield* tools
          .install({ ...f.publish("1.2.4"), url: f.heldUrl })
          .pipe(Effect.forkChild({ startImmediately: true }));
        yield* Effect.promise(() => f.held);
        yield* Fiber.interrupt(fiber);
        expect(readActive(f.root)).toStrictEqual(before);
        expect(releasesOf(f.root)).toStrictEqual(releases);
        expect(leftovers(f.root)).toStrictEqual([]);
        // The lock went with the cancelled install.
        yield* tools.install(f.publish("1.2.4"));
      }),
    ),
  );

  it.live(
    "a damaged active release is reported repairable, never used, and a reinstall repairs it",
    () =>
      Effect.forEach(["missing", "corrupt", "not-executable"] as const, (mutation) =>
        withStore((f, tools) =>
          Effect.gen(function* () {
            const installed = yield* tools.install(f.publish("1.2.3"));
            // Prime the stamp cache, so damage must be seen through it.
            yield* tools.inspect(TOOL);
            const executable = executableOf(f.root, installed);
            if (mutation === "missing") NodeFS.rmSync(executable);
            else if (mutation === "corrupt")
              NodeFS.writeFileSync(executable, "corrupted executable");
            else NodeFS.chmodSync(executable, 0o600);
            const record = readActive(f.root);

            for (const store of [tools, yield* f.restart]) {
              expect(yield* store.inspect(TOOL)).toStrictEqual({
                _tag: "Damaged",
                active: installed,
                previous: null,
              });
              expect(yield* Effect.flip(Effect.scoped(store.lease(TOOL)))).toMatchObject({
                _tag: "ManagedToolDamagedError",
                version: "1.2.3",
              });
            }
            expect(readActive(f.root)).toStrictEqual(record);

            const repaired = yield* tools.install(f.publish("1.2.3"));
            expect(repaired.version).toBe("1.2.3");
            expect(repaired.release).not.toBe(installed.release);
            expect(yield* tools.inspect(TOOL)).toStrictEqual({
              _tag: "Ready",
              active: repaired,
              previous: null,
            });
            expect((yield* Effect.scoped(tools.lease(TOOL))).executablePath).toBe(
              executableOf(f.root, repaired),
            );
          }),
        ),
      ),
  );

  it.live("an untrustworthy install record fails closed before any download", () =>
    Effect.forEach(["invalid-json", "unsafe-path", "provenance-mismatch"] as const, (mutation) =>
      withStore((f, tools) =>
        Effect.gen(function* () {
          const installed = yield* tools.install(f.publish("1.2.3"));
          const record = { active: installed, previous: null };
          const active = NodePath.join(f.root, "active.json");
          if (mutation === "invalid-json") NodeFS.writeFileSync(active, "not a selection");
          else if (mutation === "unsafe-path") {
            NodeFS.writeFileSync(
              active,
              JSON.stringify({ ...record, active: { ...installed, executable: "../escape" } }),
            );
          } else {
            NodeFS.writeFileSync(
              active,
              JSON.stringify({ ...record, active: { ...installed, sha256: "0".repeat(64) } }),
            );
          }
          const store = yield* f.restart;
          expect(yield* Effect.flip(store.inspect(TOOL))).toBeInstanceOf(
            ManagedToolStore.ManagedToolRecordError,
          );
          const next = f.publish("1.2.4");
          expect(yield* Effect.flip(store.install(next))).toBeInstanceOf(
            ManagedToolStore.ManagedToolRecordError,
          );
          expect(f.requests.get(new URL(next.url).pathname)).toBeUndefined();
        }),
      ),
    ),
  );

  it.live("one installer at a time; a crashed installer's lock and staging are reclaimed", () =>
    withStore((f, tools) =>
      Effect.gen(function* () {
        yield* tools.install(f.publish("1.2.3"));
        const lock = NodePath.join(f.root, "install.lock");
        NodeFS.writeFileSync(lock, `${JSON.stringify({ pid: process.pid })}\n`);
        const busy = f.publish("1.2.4");
        expect(yield* Effect.flip(tools.install(busy))).toBeInstanceOf(
          ManagedToolStore.ManagedToolBusyError,
        );
        expect(f.requests.get(new URL(busy.url).pathname)).toBeUndefined();

        NodeFS.writeFileSync(lock, `${JSON.stringify({ pid: DEAD_PID })}\n`);
        const abandoned = NodePath.join(f.root, ".preparing-abandoned");
        NodeFS.mkdirSync(abandoned);
        NodeFS.writeFileSync(NodePath.join(abandoned, "canary"), "private staging");
        const unrelated = NodePath.join(f.root, "..", "unrelated");
        NodeFS.mkdirSync(unrelated);
        NodeFS.writeFileSync(NodePath.join(unrelated, "keep"), "not managed data");
        NodeFS.symlinkSync(unrelated, NodePath.join(f.root, ".preparing-linked"));

        yield* tools.install(f.publish("1.2.4"));
        expect(leftovers(f.root)).toStrictEqual([]);
        expect(NodeFS.readFileSync(NodePath.join(unrelated, "keep"), "utf8")).toBe(
          "not managed data",
        );
      }),
    ),
  );
});
