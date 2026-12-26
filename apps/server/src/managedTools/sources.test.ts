// oxlint-disable effecttsgo/node-builtin-import -- These tests serve every publisher from one loopback HTTP server and build real archives.
import * as NodeCrypto from "node:crypto";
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
import * as Layer from "effect/Layer";

import * as ServerConfig from "../config.ts";
import type { ProviderCompatibilityPolicy } from "../provider/providerCompatibility.ts";
import { MANAGED_PROVIDER_EXECUTABLES } from "./managedExecutable.ts";
import * as ManagedToolStore from "./ManagedToolStore.ts";
import { antigravitySource } from "./sources/antigravity.ts";
import { claudeCodeSource } from "./sources/claudeCode.ts";
import { codexSource } from "./sources/codex.ts";
import {
  type ManagedToolEndpoints,
  type ManagedToolHost,
  type ManagedToolSourceContext,
} from "./sources/common.ts";
import { ghSource } from "./sources/gh.ts";
import { glabSource } from "./sources/glab.ts";
import { profileCliSources } from "./sources/profileClis.ts";
import { opencodeSource } from "./sources/opencode.ts";
import {
  BUNDLED_TOOL_COMPATIBILITY,
  makeToolCompatibility,
  TOOL_COMPATIBILITY,
} from "./toolCompatibility.ts";

const LINUX: ManagedToolHost = { platform: "linux", arch: "x64" };
const MAC: ManagedToolHost = { platform: "darwin", arch: "arm64" };

const sha = (algorithm: "sha256" | "sha512", bytes: Buffer) =>
  NodeCrypto.createHash(algorithm).update(bytes);

function tarGz(entries: ReadonlyArray<{ readonly name: string; readonly body: string }>): Buffer {
  const parts: Array<Buffer> = [];
  for (const entry of entries) {
    const body = Buffer.from(entry.body);
    const block = Buffer.alloc(512);
    block.write(entry.name, 0, 100);
    block.write("0000755\0", 100);
    block.write("0000000\0", 108);
    block.write("0000000\0", 116);
    block.write(`${body.length.toString(8).padStart(11, "0")}\0`, 124);
    block.write("00000000000\0", 136);
    block.fill(" ", 148, 156);
    block.write("0", 156);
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

/** A deflated `.zip` with Unix modes, like the macOS `gh` release. */
function zip(entries: ReadonlyArray<{ readonly name: string; readonly body: string }>): Buffer {
  const locals: Array<Buffer> = [];
  const centrals: Array<Buffer> = [];
  let offset = 0;
  for (const entry of entries) {
    const body = Buffer.from(entry.body);
    const data = NodeZlib.deflateRawSync(body);
    const name = Buffer.from(entry.name);
    const crc = NodeZlib.crc32(body);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x800, 6);
    local.writeUInt16LE(8, 8);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(body.length, 22);
    local.writeUInt16LE(name.length, 26);
    const central = Buffer.alloc(46);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE((3 << 8) | 20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0x800, 8);
    central.writeUInt16LE(8, 10);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(data.length, 20);
    central.writeUInt32LE(body.length, 24);
    central.writeUInt16LE(name.length, 28);
    central.writeUInt32LE(((0o100000 | 0o755) << 16) >>> 0, 38);
    central.writeUInt32LE(offset, 42);
    locals.push(local, name, data);
    centrals.push(central, name);
    offset += local.length + name.length + data.length;
  }
  const directory = Buffer.concat(centrals);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(directory.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, directory, end]);
}

/** A `--version` that prints `output` only in the probe's cleared environment. */
const versionScript = (output: string) =>
  [
    "#!/bin/sh",
    '[ "$1" = --version ] || exit 7',
    '[ -z "$VITEST" ] || exit 8',
    `printf '%b\\n' '${output.replaceAll("\n", "\\n")}'`,
    "",
  ].join("\n");

const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).toReversed()) await cleanup();
});

interface Publisher {
  readonly origin: string;
  readonly endpoints: ManagedToolEndpoints;
  readonly serve: (path: string, body: string | Buffer) => void;
  readonly requested: Set<string>;
  readonly context: (
    host: ManagedToolHost,
    compatibility?: ManagedToolSourceContext["compatibility"],
  ) => ManagedToolSourceContext;
}

async function publisher(): Promise<Publisher> {
  const bodies = new Map<string, Buffer>();
  const requested = new Set<string>();
  const server = NodeHttp.createServer((request, response) => {
    const path = request.url ?? "";
    requested.add(path);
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
  const endpoints: ManagedToolEndpoints = {
    cursor: origin + "/co",
    gitea: origin + "/gitea-cli",
    npm: `${origin}/npm`,
    githubApi: `${origin}/github-api`,
    githubWeb: `${origin}/github`,
    gitlab: `${origin}/gitlab`,
    antigravityManifests: `${origin}/agy/manifests`,
    antigravityPayloads: `${origin}/agy-public/antigravity-cli/`,
  };
  return {
    origin,
    endpoints,
    requested,
    serve: (path, body) => bodies.set(path, Buffer.from(body)),
    context: (host, compatibility = BUNDLED_TOOL_COMPATIBILITY) => ({
      feed,
      host,
      endpoints,
      compatibility,
    }),
  };
}

const json = (value: unknown) => JSON.stringify(value);

function publishClaude(p: Publisher, versions: ReadonlyArray<string>, latest = versions.at(-1)) {
  const npm = p.endpoints.npm;
  const entries: Record<string, unknown> = {};
  for (const version of versions) {
    const wrapperIntegrity = `sha512-${sha("sha512", Buffer.from(`wrapper ${version}`)).digest("base64")}`;
    entries[version] = {
      version,
      optionalDependencies: {
        "@anthropic-ai/claude-code-linux-x64": version,
        "@anthropic-ai/claude-code-darwin-arm64": version,
      },
      dist: {
        tarball: `${npm}/@anthropic-ai/claude-code/-/claude-code-${version}.tgz`,
        integrity: wrapperIntegrity,
      },
    };
    for (const [suffix, os, cpu] of [
      ["linux-x64", "linux", "x64"],
      ["darwin-arm64", "darwin", "arm64"],
    ] as const) {
      const name = `@anthropic-ai/claude-code-${suffix}`;
      const archive = tarGz([
        { name: "package/package.json", body: json({ name, version }) },
        { name: "package/claude", body: versionScript(`${version} (Claude Code)`) },
      ]);
      const tarball = `${npm}/${name}/-/claude-code-${suffix}-${version}.tgz`;
      p.serve(new URL(tarball).pathname, archive);
      p.serve(
        `/npm/${name}/${version}`,
        json({
          name,
          version,
          os: [os],
          cpu: [cpu],
          dist: {
            tarball,
            integrity: `sha512-${sha("sha512", archive).digest("base64")}`,
          },
        }),
      );
    }
  }
  p.serve(
    "/npm/@anthropic-ai/claude-code",
    json({ name: "@anthropic-ai/claude-code", "dist-tags": { latest }, versions: entries }),
  );
}

const codexTargets = {
  "linux-x64": "x86_64-unknown-linux-musl",
  "darwin-arm64": "aarch64-apple-darwin",
} as const;

function codexArchive(version: string, target: string, withRg = true) {
  return tarGz([
    {
      name: "codex-package.json",
      body: json({ layoutVersion: 1, version, target, entrypoint: "bin/codex" }),
    },
    { name: "bin/codex", body: versionScript(`codex-cli ${version}`) },
    { name: "bin/codex-code-mode-host", body: "#!/bin/sh\n" },
    ...(withRg ? [{ name: "codex-path/rg", body: "#!/bin/sh\n" }] : []),
  ]);
}

function publishCodex(p: Publisher, version: string, override?: Buffer) {
  p.serve(
    "/github-api/repos/openai/codex/releases/latest",
    json({
      tag_name: `rust-v${version}`,
      draft: false,
      prerelease: false,
    }),
  );
  const sums: Array<string> = [];
  for (const target of Object.values(codexTargets)) {
    const asset = `codex-package-${target}.tar.gz`;
    const archive = codexArchive(version, target);
    sums.push(`${sha("sha256", archive).digest("hex")}  ${asset}`);
    p.serve(
      `/github/openai/codex/releases/download/rust-v${version}/${asset}`,
      override ?? archive,
    );
  }
  p.serve(
    `/github/openai/codex/releases/download/rust-v${version}/codex-package_SHA256SUMS`,
    `${sums.join("\n")}\n`,
  );
}

function publishGh(p: Publisher, version: string) {
  p.serve(
    "/github-api/repos/cli/cli/releases/latest",
    json({
      tag_name: `v${version}`,
      draft: false,
      prerelease: false,
    }),
  );
  const output = `gh version ${version} (2026-12-10)\nhttps://github.com/cli/cli/releases/tag/v${version}`;
  const linuxTop = `gh_${version}_linux_amd64`;
  const macTop = `gh_${version}_macOS_arm64`;
  const linux = tarGz([{ name: `${linuxTop}/bin/gh`, body: versionScript(output) }]);
  const mac = zip([
    { name: `${macTop}/LICENSE`, body: "MIT" },
    { name: `${macTop}/bin/gh`, body: versionScript(output) },
  ]);
  const base = `/github/cli/cli/releases/download/v${version}`;
  p.serve(`${base}/${linuxTop}.tar.gz`, linux);
  p.serve(`${base}/${macTop}.zip`, mac);
  p.serve(
    `${base}/gh_${version}_checksums.txt`,
    `${sha("sha256", linux).digest("hex")}  ${linuxTop}.tar.gz\n${sha("sha256", mac).digest("hex")}  ${macTop}.zip\n`,
  );
}

function publishGlab(p: Publisher, versions: ReadonlyArray<string>) {
  const api = "/gitlab/api/v4/projects/gitlab-org%2Fcli";
  p.serve(
    `${api}/releases?per_page=20`,
    json([
      { tag_name: "v9.0.0", upcoming_release: true },
      ...versions.map((version) => ({ tag_name: `v${version}`, upcoming_release: false })),
    ]),
  );
  for (const version of versions) {
    const sums: Array<string> = [];
    for (const suffix of ["linux_amd64", "darwin_arm64"]) {
      const asset = `glab_${version}_${suffix}.tar.gz`;
      const archive = tarGz([
        { name: "LICENSE", body: "MIT" },
        { name: "bin/glab", body: versionScript(`glab ${version} (5babdc6de)`) },
      ]);
      sums.push(`${sha("sha256", archive).digest("hex")}  ${asset}`);
      p.serve(`${api}/packages/generic/glab/${version}/${asset}`, archive);
    }
    p.serve(`${api}/packages/generic/glab/${version}/checksums.txt`, `${sums.join("\n")}\n`);
  }
}

function publishProfileClis(p: Publisher) {
  const version = "2026.12.10-14-21-52-3332ebe";
  const sha256 = "a".repeat(64);
  p.serve(
    "/co/" + version + "/manifest.json",
    json({
      version,
      platforms: Object.fromEntries(
        ["linux-x64", "darwin-arm64"].map((target) => [
          target,
          { url: p.endpoints.cursor + "/" + version + "/" + target + "/co.tar.gz", sha256 },
        ]),
      ),
    }),
  );
  p.serve(
    "/gitea-cli/2.1.0/checksums.txt",
    ["linux-amd64", "darwin-arm64"]
      .map((host) => sha256 + "  gitea-cli-2.1.0-" + host + "\n")
      .join(""),
  );
  for (const [name, release] of [
    ["@gitcafe/cli", "0.14.0"],
    ["@oven/bun-linux-x64-baseline", "1.4.5"],
    ["@oven/bun-darwin-aarch64", "1.4.5"],
  ] as const) {
    const tarball =
      p.endpoints.npm + "/" + name + "/-/" + name.split("/")[1] + "-" + release + ".tgz";
    const integrity = "sha512-" + sha("sha512", Buffer.from(name)).digest("base64");
    p.serve(
      "/npm/" + name + "/" + release,
      json({ name, version: release, dist: { tarball, integrity } }),
    );
  }
}

function publishAntigravity(p: Publisher, version: string) {
  for (const [manifest, folder, file] of [
    ["linux_amd64", "linux-x64", "cli_linux_x64.tar.gz"],
    ["darwin_arm64", "darwin-arm", "cli_mac_arm64.tar.gz"],
  ] as const) {
    const archive = tarGz([{ name: "antigravity", body: versionScript(version) }]);
    const url = `${p.endpoints.antigravityPayloads}${version}-1234/${folder}/${file}`;
    p.serve(new URL(url).pathname, archive);
    p.serve(
      `/agy/manifests/${manifest}.json`,
      json({ version, url, sha512: sha("sha512", archive).digest("hex") }),
    );
  }
}

/** The platform packages only; the `@opencode/cli` wrapper is never published here. */
function publishOpenCode(p: Publisher, versions: ReadonlyArray<string>) {
  const npm = p.endpoints.npm;
  for (const [suffix, os, cpu] of [
    ["linux-x64", "linux", "x64"],
    ["darwin-arm64", "darwin", "arm64"],
  ] as const) {
    const name = `@opencode/cli-${suffix}`;
    const entries: Record<string, unknown> = {};
    for (const version of versions) {
      const archive = tarGz([
        { name: "package/package.json", body: json({ name, version, os: [os], cpu: [cpu] }) },
        { name: "package/bin/opencode", body: versionScript(`opencode v${version}`) },
      ]);
      const tarball = `${npm}/${name}/-/cli-${suffix}-${version}.tgz`;
      const metadata = {
        name,
        version,
        os: [os],
        cpu: [cpu],
        dist: { tarball, integrity: `sha512-${sha("sha512", archive).digest("base64")}` },
      };
      entries[version] = metadata;
      p.serve(new URL(tarball).pathname, archive);
      p.serve(`/npm/${name}/${version}`, json(metadata));
    }
    p.serve(
      `/npm/${name}`,
      json({ name, "dist-tags": { latest: versions.at(-1) }, versions: entries }),
    );
  }
}

describe("tool compatibility", () => {
  it("withholds only what either table rates broken or unsupported", () => {
    const compatibility = BUNDLED_TOOL_COMPATIBILITY;
    // Nothing caps a tool at a version the fork has qualified.
    expect(compatibility.offerable("codex", "0.179.0")).toBe(true);
    expect(compatibility.offerable("claude-code", "2.1.353")).toBe(true);
    expect(compatibility.offerable("gh", "2.108.0")).toBe(true);
    expect(compatibility.offerable("glab", "1.140.0")).toBe(true);
    expect(compatibility.offerable("opencode", "2.6.6")).toBe(true);
    // Upstream rates no 2.x Antigravity (`unknown`) and this Claude Code only `graceful`; as
    // upstream's own updater does, neither is withheld.
    expect(compatibility.offerable("antigravity", "2.0.0")).toBe(true);
    expect(compatibility.offerable("claude-code", "2.1.200")).toBe(true);
    // Upstream rates these broken or unsupported.
    expect(compatibility.offerable("codex", "0.140.0")).toBe(false);
    expect(compatibility.offerable("codex", "0.150.0")).toBe(false);
    expect(compatibility.offerable("antigravity", "1.5.0")).toBe(false);
    // The fork's floor: early 2.x, and the 1.x generation upstream still rates `graceful`.
    expect(compatibility.offerable("opencode", "2.0.17")).toBe(false);
    expect(compatibility.offerable("opencode", "1.14.19")).toBe(false);
    // A prerelease rates `unknown` but is never offered.
    expect(compatibility.offerable("codex", "0.180.0-alpha.1")).toBe(false);
    expect(compatibility.pinnedVersion("cafe")).toBe("0.14.0");
    expect(compatibility.pinnedVersion("codex")).toBe(null);
  });
});

// The installed fixtures are POSIX shell executables.
describe.skipIf(HostProcess.Platform.defaultValue() === "win32")("managed tool sources", () => {
  it("offers each tool on the systems its publisher builds for", () => {
    const everywhere = [
      "darwin-arm64",
      "darwin-x64",
      "linux-arm64",
      "linux-x64",
      "win32-arm64",
      "win32-x64",
    ];
    const missing: Partial<Record<string, ReadonlyArray<string>>> = {
      cafe: ["win32-arm64", "win32-x64"],
      origin: ["win32-arm64"],
    };
    for (const source of [
      claudeCodeSource,
      codexSource,
      ghSource,
      glabSource,
      antigravitySource,
      opencodeSource,
      ...profileCliSources,
    ]) {
      const supported = (["darwin", "linux", "win32", "freebsd"] as const).flatMap((platform) =>
        ["arm64", "x64", "ia32"]
          .filter((arch) => source.supports({ platform, arch }))
          .map((arch) => `${platform}-${arch}`),
      );
      expect(supported.toSorted()).toEqual(
        everywhere.filter((system) => !missing[source.tool]?.includes(system)),
      );
    }
  });

  it.live("each source resolves a plan for its host and refuses one nobody builds for", () =>
    Effect.gen(function* () {
      const p = yield* Effect.promise(publisher);
      publishClaude(p, ["2.1.346", "2.1.353"]);
      publishCodex(p, "0.179.0");
      publishGh(p, "2.108.0");
      publishGlab(p, ["1.138.0", "1.140.0"]);
      publishAntigravity(p, "1.6.1");
      publishOpenCode(p, ["2.5.1", "2.6.6"]);
      publishProfileClis(p);
      const expected = {
        origin: "2026.12.10",
        cafe: "0.14.0",
        gt: "2.1.0",
        "claude-code": "2.1.353",
        codex: "0.179.0",
        gh: "2.108.0",
        glab: "1.140.0",
        antigravity: "1.6.1",
        opencode: "2.6.6",
      } as const;
      for (const source of [
        claudeCodeSource,
        codexSource,
        ghSource,
        glabSource,
        antigravitySource,
        opencodeSource,
        ...profileCliSources,
      ]) {
        for (const host of [LINUX, MAC]) {
          const release = yield* source.check(p.context(host));
          expect(release?.offer.version).toBe(expected[source.tool]);
          expect(release?.plan.offerId).toBe(release?.offer.id);
          expect(release?.plan.tool).toBe(source.tool);
        }
        expect(
          yield* Effect.flip(source.check(p.context({ platform: "freebsd", arch: "x64" }))),
        ).toMatchObject({ reason: "unsupported_platform" });
      }
      const mac = yield* ghSource.check(p.context(MAC));
      expect(mac?.plan.payload).toStrictEqual({
        _tag: "Archive",
        format: "zip",
        top: "gh_2.108.0_macOS_arm64",
      });
      const claude = yield* claudeCodeSource.check(p.context(LINUX));
      expect(claude?.plan.url).toBe(
        `${p.endpoints.npm}/@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-2.1.353.tgz`,
      );
      expect(claude?.plan.digest.algorithm).toBe("sha512");
      const opencode = yield* opencodeSource.check(p.context(MAC));
      expect(opencode?.plan.url).toBe(
        `${p.endpoints.npm}/@opencode/cli-darwin-arm64/-/cli-darwin-arm64-2.6.6.tgz`,
      );
      expect(opencode?.plan.digest.algorithm).toBe("sha512");
      expect([...p.requested].some((path) => /^\/npm\/@opencode\/cli(?:\/|$)/u.test(path))).toBe(
        false,
      );
      // Checks read metadata only.
      expect([...p.requested].some((path) => /\.(tgz|tar\.gz|zip)$/u.test(path))).toBe(false);
    }),
  );

  it.live("an npm build above the `latest` dist-tag is not offered", () =>
    Effect.gen(function* () {
      const p = yield* Effect.promise(publisher);
      // Claude Code publishes its `next` channel as plain versions above `latest`.
      publishClaude(p, ["2.1.353", "2.1.354"], "2.1.353");
      const release = yield* claudeCodeSource.check(p.context(LINUX));
      expect(release?.offer.version).toBe("2.1.353");
    }),
  );

  it.live("a withdrawn version is skipped for the newest one still offerable", () =>
    Effect.gen(function* () {
      const p = yield* Effect.promise(publisher);
      publishClaude(p, ["2.1.344", "2.1.345", "2.1.346"]);
      publishGlab(p, ["1.137.0", "1.138.0"]);
      const withdrawn: ReadonlyArray<ProviderCompatibilityPolicy> = [
        {
          driver: "claudeAgent",
          noliRange: ">=0.0.0",
          ranges: [
            { range: "=2.1.346", status: "broken" },
            { range: ">=2.1.280", status: "supported" },
          ],
        },
      ];
      const compatibility = makeToolCompatibility(TOOL_COMPATIBILITY, withdrawn);
      const release = yield* claudeCodeSource.check(p.context(LINUX, compatibility));
      expect(release?.offer.version).toBe("2.1.345");

      const glabWithdrawn = makeToolCompatibility(
        [
          ...TOOL_COMPATIBILITY.filter((policy) => policy.driver !== "glab"),
          {
            driver: "glab",
            noliRange: ">=0.0.0",
            ranges: [{ range: "=1.138.0", status: "broken" }],
          },
        ],
        undefined,
      );
      // glab lists its recent releases, so it falls back as npm does.
      const glab = yield* glabSource.check(p.context(LINUX, glabWithdrawn));
      expect(glab?.offer.version).toBe("1.137.0");
    }),
  );

  it.live("installs resolved plans: a rootless Codex package and the macOS gh zip", () =>
    Effect.gen(function* () {
      const p = yield* Effect.promise(publisher);
      publishCodex(p, "0.177.3");
      publishGh(p, "2.107.0");
      const baseDir = yield* Effect.promise(() =>
        NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-managed-sources-")),
      );
      cleanups.push(() => NodeFSP.rm(baseDir, { recursive: true, force: true }));
      const store = yield* ManagedToolStore.ManagedToolStore.pipe(
        Effect.provide(
          ManagedToolStore.layer.pipe(
            Layer.provide(ServerConfig.layerTest(baseDir, baseDir)),
            Layer.provide(NodeServices.layer),
          ),
        ),
        Effect.orDie,
      );
      const codex = (yield* codexSource.check(p.context(LINUX)))!;
      expect((yield* store.install(codex.plan)).version).toBe("0.177.3");
      // The gh zip is the macOS build, but its fixture runs here too.
      const gh = (yield* ghSource.check(p.context(MAC)))!;
      const installed = yield* store.install(gh.plan);
      expect(installed.executable).toBe("gh_2.107.0_macOS_arm64/bin/gh");
      expect((yield* store.inspect("gh"))._tag).toBe("Ready");
    }),
  );

  it.live("installs OpenCode's platform package at the path its driver runs", () =>
    Effect.gen(function* () {
      const p = yield* Effect.promise(publisher);
      publishOpenCode(p, ["2.5.1"]);
      const baseDir = yield* Effect.promise(() =>
        NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-managed-sources-")),
      );
      cleanups.push(() => NodeFSP.rm(baseDir, { recursive: true, force: true }));
      const store = yield* ManagedToolStore.ManagedToolStore.pipe(
        Effect.provide(
          ManagedToolStore.layer.pipe(
            Layer.provide(ServerConfig.layerTest(baseDir, baseDir)),
            Layer.provide(NodeServices.layer),
          ),
        ),
        Effect.orDie,
      );
      const opencode = (yield* opencodeSource.check(p.context(LINUX)))!;
      const installed = yield* store.install(opencode.plan);
      expect(installed.version).toBe("2.5.1");
      expect(installed.executable).toBe(MANAGED_PROVIDER_EXECUTABLES.opencode);
      expect((yield* store.inspect("opencode"))._tag).toBe("Ready");
    }),
  );

  it.live("OpenCode metadata for another package or platform is refused", () =>
    Effect.gen(function* () {
      const p = yield* Effect.promise(publisher);
      publishOpenCode(p, ["2.5.1"]);
      const name = "@opencode/cli-linux-x64";
      p.serve(
        `/npm/${name}/2.5.1`,
        json({
          name,
          version: "2.5.1",
          os: ["darwin"],
          cpu: ["arm64"],
          dist: {
            tarball: `${p.endpoints.npm}/${name}/-/cli-linux-x64-2.5.1.tgz`,
            integrity: `sha512-${sha("sha512", Buffer.from("x")).digest("base64")}`,
          },
        }),
      );
      expect(yield* Effect.flip(opencodeSource.check(p.context(LINUX)))).toMatchObject({
        reason: "identity",
      });
    }),
  );

  it.live("a payload that does not match its published digest installs nothing", () =>
    Effect.gen(function* () {
      const p = yield* Effect.promise(publisher);
      publishCodex(p, "0.177.3", codexArchive("0.177.3", "tampered"));
      const baseDir = yield* Effect.promise(() =>
        NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-managed-sources-")),
      );
      cleanups.push(() => NodeFSP.rm(baseDir, { recursive: true, force: true }));
      const store = yield* ManagedToolStore.ManagedToolStore.pipe(
        Effect.provide(
          ManagedToolStore.layer.pipe(
            Layer.provide(ServerConfig.layerTest(baseDir, baseDir)),
            Layer.provide(NodeServices.layer),
          ),
        ),
        Effect.orDie,
      );
      const codex = (yield* codexSource.check(p.context(LINUX)))!;
      expect(yield* Effect.flip(store.install(codex.plan))).toMatchObject({
        _tag: "ManagedToolFetchError",
        code: "digest_mismatch",
      });
      expect((yield* store.inspect("codex"))._tag).toBe("Missing");
    }),
  );
});
