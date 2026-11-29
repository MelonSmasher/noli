// Real build, pack and publish against anonymous npm metadata and GitHub-shaped APIs.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { appendFileSync, cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
const repo = resolve(import.meta.dir, "../..");
const TOKEN = "npm-token-for-tests";
const GH_TOKEN = "github-token-for-tests";
const VERSION = JSON.parse(readFileSync(join(repo, "packages/contracts/package.json"), "utf8")).version as string;
const TAG = `packages-v${VERSION}`;
const COMMIT = "0123456789abcdef0123456789abcdef01234567";
const NPM = "/npm/";
const API = "/repos/MelonSmasher/noli/releases";
type Tamper = "none" | "tarball" | "shasum" | "integrity" | "nointegrity" | "offhost" | "nodist" | "nonjson";
type Redirect = "none" | "downloads" | "api" | "file";
type Asset = { id: number; name: string; url: string };
type Release = { id: number; tag_name: string; body: string; draft: boolean; make_latest: string; upload_url: string; assets: Asset[] };
const registry = {
  tarballs: new Map<string, Uint8Array<ArrayBuffer>>(),
  assets: new Map<string, Uint8Array<ArrayBuffer>>(),
  releases: new Map<string, Release>(),
  publishes: [] as string[], tamper: "none" as Tamper, redirect: "none" as Redirect,
  lag: 0, lagged: 0, unreplicated: 0, stall: null as Promise<void> | null,
  corruptUpload: false, writes: 0,
  reset(tamper: Tamper = "none") {
    this.tarballs.clear(); this.assets.clear(); this.releases.clear(); this.publishes.length = 0;
    this.tamper = tamper; this.redirect = "none"; this.lag = 0; this.lagged = 0; this.unreplicated = 0; this.stall = null;
    this.corruptUpload = false; this.writes = 0;
  },
};
const sink: { method: string; path: string; credentials: string[] }[] = [];
const urls: string[] = [];
const sha1 = (bytes: Uint8Array) => createHash("sha1").update(bytes).digest("hex");
const integrity = (bytes: Uint8Array) => "sha512-" + createHash("sha512").update(bytes).digest("base64");
let server: Bun.Server<undefined>;
let storage: Bun.Server<undefined>;
let base = "";
let storageBase = "";
let fixture = "";
beforeAll(() => {
  storage = Bun.serve({ port: 0, fetch(request) {
    const url = new URL(request.url); urls.push(request.url);
    sink.push({ method: request.method, path: url.pathname, credentials: ["authorization"].filter(name => request.headers.has(name)) });
    const [, kind, key] = url.pathname.split("/");
    const bytes = kind === "tarball" ? registry.tarballs.get(decodeURIComponent(key!)) : registry.assets.get(decodeURIComponent(key!));
    return bytes ? new Response(bytes) : new Response("{}");
  } });
  storageBase = `http://localhost:${storage.port}`;
  server = Bun.serve({ port: 0, async fetch(request) {
    const url = new URL(request.url); urls.push(request.url);
    if (request.method !== "GET") registry.writes++;
    if (url.pathname.startsWith(NPM)) {
      const rest = decodeURIComponent(url.pathname.slice(NPM.length));
      const [name, file] = rest.split("/-/") as [string, string | undefined];
      if (request.method === "GET") {
        if (request.headers.has("authorization")) return new Response("metadata must be anonymous", { status: 403 });
        if (file) {
          const bytes = registry.tarballs.get(file);
          if (!bytes) return new Response("", { status: 404 });
          if (registry.redirect === "downloads") return Response.redirect(`https://storage.invalid/tarball/${encodeURIComponent(file)}`, 302);
          if (registry.redirect === "file") return new Response(null, { status: 302, headers: { location: "file:///etc/hosts" } });
          return new Response(registry.tamper === "tarball" ? new Uint8Array([...bytes, 0]) : bytes);
        }
        const versions: Record<string, unknown> = {};
        for (const [key, bytes] of registry.tarballs) {
          if (!key.startsWith(`${name}-`)) continue;
          const version = key.slice(name.length + 1, -4);
          versions[version] = registry.tamper === "nodist" ? { name, version } : { name, version, dist: {
            shasum: registry.tamper === "shasum" ? "0".repeat(40) : sha1(bytes),
            integrity: registry.tamper === "nointegrity" ? undefined : registry.tamper === "integrity" ? "sha512-wrong" : integrity(bytes),
            tarball: registry.tamper === "offhost" ? "https://elsewhere.invalid/x.tgz" : `https://registry.npmjs.org/${name}/-/${key}`,
          } };
        }
        if (!Object.keys(versions).length) return new Response("", { status: 404 });
        // A brand-new package is not served until the registry replicates it.
        if (registry.unreplicated > 0) { registry.unreplicated--; registry.lagged++; return new Response("", { status: 404 }); }
        if (registry.stall) await registry.stall;
        if (registry.tamper === "nonjson") return new Response("<html>maintenance</html>");
        if (registry.lag > 0) { registry.lag--; registry.lagged++; return Response.json({ name, versions: {} }); }
        return Response.json({ name, versions });
      }
      if (request.method === "PUT") {
        if (request.headers.get("authorization") !== `Bearer ${TOKEN}`) return new Response("", { status: 401 });
        const body = await request.json() as { access: string; versions: Record<string, unknown>; _attachments: Record<string, { data: string }> };
        if (body.access !== "public") return new Response("access must be public", { status: 400 });
        for (const version of Object.keys(body.versions)) if (registry.tarballs.has(`${name}-${version}.tgz`)) return new Response("exists", { status: 403 });
        const attachment = Object.values(body._attachments)[0]!;
        for (const version of Object.keys(body.versions)) registry.tarballs.set(`${name}-${version}.tgz`, Uint8Array.from(Buffer.from(attachment.data, "base64")));
        registry.publishes.push(`${name}@${Object.keys(body.versions).join()}`);
        return Response.json({ ok: true }, { status: 201 });
      }
    }
    if (url.pathname.startsWith(API) || url.pathname.startsWith("/assets/") || url.pathname === "/uploads") {
      if (request.headers.get("authorization") !== `Bearer ${GH_TOKEN}`) return new Response("", { status: 401 });
      if (registry.redirect === "api") return Response.redirect(`${storageBase}/api`, 307);
      if (url.pathname.startsWith("/assets/")) {
        const name = decodeURIComponent(url.pathname.slice(8));
        if (registry.redirect === "downloads") return Response.redirect(`${storageBase}/asset/${encodeURIComponent(name)}`, 302);
        const bytes = registry.assets.get(name);
        return bytes ? new Response(bytes) : new Response("", { status: 404 });
      }
      if (url.pathname.startsWith(API + "/tags/") && request.method === "GET") {
        const found = registry.releases.get(decodeURIComponent(url.pathname.slice((API + "/tags/").length)));
        return found ? Response.json(found) : new Response("", { status: 404 });
      }
      if (url.pathname === API && request.method === "POST") {
        const body = await request.json() as Release;
        if (!body.draft || body.make_latest !== "false") return new Response("must create non-latest draft", { status: 400 });
        if (registry.releases.has(body.tag_name)) return new Response("exists", { status: 409 });
        const release = { ...body, id: 1, upload_url: base + "/uploads{?name,label}", assets: [] };
        registry.releases.set(body.tag_name, release);
        return Response.json(release, { status: 201 });
      }
      if (url.pathname === "/uploads" && request.method === "POST") {
        const release = registry.releases.get(TAG)!;
        const name = url.searchParams.get("name")!;
        if (!release.draft || registry.assets.has(name)) return new Response("immutable", { status: 409 });
        const bytes = new Uint8Array(await request.arrayBuffer());
        registry.assets.set(name, registry.corruptUpload ? new Uint8Array([...bytes, 0]) : bytes);
        const asset = { id: release.assets.length + 1, name, url: base + "/assets/" + encodeURIComponent(name) };
        release.assets.push(asset);
        return Response.json(asset, { status: 201 });
      }
      if (request.method === "PATCH") {
        const body = await request.json() as { draft: boolean; make_latest: string };
        const release = registry.releases.get(TAG)!;
        if (body.make_latest !== "false" || body.draft !== false) return new Response("wrong publication", { status: 400 });
        release.draft = false;
        return Response.json(release);
      }
    }
    return new Response("not found", { status: 404 });
  } });
  base = `http://127.0.0.1:${server.port}`;
  fixture = mkdtempSync(join(tmpdir(), "noli-publish-preload-"));
  // Redirect only the test process's npm transport, without a production registry override.
  writeFileSync(join(fixture, "preload.ts"), `
    const originalFetch = globalThis.fetch;
    globalThis.fetch = (input, init) => originalFetch(String(input).replace("https://registry.npmjs.org/", ${JSON.stringify(base + NPM)}).replace("https://storage.invalid/", ${JSON.stringify(storageBase + "/")}), init);
    const originalSpawn = Bun.spawn;
    Bun.spawn = (args, options) => {
      if (args[1] === "publish" && (options.env.GITHUB_TOKEN !== undefined || options.env.NPM_TOKEN !== undefined || options.env.NPM_CONFIG_TOKEN !== ${JSON.stringify(TOKEN)})) throw new Error("publisher credentials must be isolated to NPM_CONFIG_TOKEN");
      return originalSpawn(args.map(arg => arg === "https://registry.npmjs.org/" ? ${JSON.stringify(base + NPM)} : arg), options);
    };
  `);
});
afterAll(() => { server.stop(true); storage.stop(true); rmSync(fixture, { recursive: true, force: true }); });
async function run(args: string[], mode: "ci" | "local" = "ci", tag = TAG, extra: Record<string, string> = {}): Promise<{ code: number; output: string }> {
  const env = { ...process.env, GITHUB_API_URL: base, GITHUB_REPOSITORY: "MelonSmasher/noli", GITHUB_TOKEN: GH_TOKEN,
    NPM_TOKEN: TOKEN, GITHUB_REF_TYPE: "tag", GITHUB_REF_NAME: tag, GITHUB_SHA: COMMIT,
    GITHUB_SERVER_URL: "https://github.com", GITHUB_RUN_ID: "1", ...extra };
  if (mode === "local") delete (env as Record<string, string | undefined>).NPM_TOKEN;
  const child = Bun.spawn(["bun", "--preload", join(fixture, "preload.ts"), join(repo, "packages/scripts/publish.ts"), ...args], { cwd: repo, env, stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  return { code, output: stdout + stderr };
}

const PACKAGES = [`@melonsmasher/noli-contracts@${VERSION}`, `@melonsmasher/noli-presentation@${VERSION}`];

describe("tag publish", () => {
  test.each(["contracts", "presentation"])("refuses an existing %s version before any write", async name => {
    registry.reset();
    registry.tarballs.set(`@melonsmasher/noli-${name}-${VERSION}.tgz`, new Uint8Array([1]));
    const result = await run([]);
    expect(result.code).not.toBe(0);
    expect(result.output).toContain(`@melonsmasher/noli-${name}@${VERSION} is already published`);
    expect(registry.writes).toBe(0);
    expect(registry.publishes).toEqual([]);
  }, 120_000);

  test.each(["v0.1.0", "packages-v01.0.0", "packages-v0.1.0-01"])("refuses invalid tag %s before any write", async tag => {
    registry.reset();
    const result = await run([], "ci", tag);
    expect(result.code).not.toBe(0);
    expect(result.output).toContain("is not packages-v<semver>");
    expect(registry.writes).toBe(0);
  }, 120_000);

  test("refuses a branch run before any write", async () => {
    registry.reset();
    const result = await run([], "ci", TAG, { GITHUB_REF_TYPE: "branch" });
    expect(result.code).not.toBe(0);
    expect(result.output).toContain("GITHUB_REF_TYPE must be tag");
    expect(registry.writes).toBe(0);
  });

  test("refuses a conflicting existing release before publishing either package", async () => {
    registry.reset();
    registry.assets.set("provenance.json", new Uint8Array([1]));
    registry.releases.set(TAG, { id: 1, tag_name: TAG, body: "", draft: true, make_latest: "false", upload_url: base + "/uploads{?name}", assets: [{ id: 1, name: "provenance.json", url: base + "/assets/provenance.json" }] });
    const result = await run([]);
    expect(result.code).not.toBe(0);
    expect(result.output).toContain("already holds a different provenance.json");
    expect(registry.writes).toBe(0);
    expect(registry.publishes).toEqual([]);
  }, 120_000);

  test("does not publish a release whose uploaded bytes differ", async () => {
    registry.reset();
    registry.corruptUpload = true;
    const result = await run([]);
    expect(result.code).not.toBe(0);
    expect(result.output).toContain("already holds a different provenance.json");
    expect(registry.releases.get(TAG)!.draft).toBe(true);
  }, 120_000);

  test("dry run needs no credentials and performs no network requests", async () => {
    registry.reset();
    const count = urls.length;
    const result = await run(["--dry-run"], "local", TAG, { GITHUB_TOKEN: "" });
    expect(result.code).toBe(0);
    expect(urls).toHaveLength(count);
    expect(registry.writes).toBe(0);
  }, 120_000);

  test("publishes both packages once, verifies the downloaded tarballs, records provenance and the release; republishing is refused", async () => {
    registry.reset();
    const first = await run([]);
    expect(first.output).toContain(`@melonsmasher/noli-presentation@${VERSION} published tarball verified`);
    expect(first.code).toBe(0);
    expect(registry.publishes).toEqual(PACKAGES);

    const provenance = JSON.parse(new TextDecoder().decode(registry.assets.get("provenance.json")!));
    expect(provenance.source_commit).toBe(COMMIT);
    expect(provenance.tag).toBe(TAG);
    expect(Object.keys(provenance.schemas)).toContain("noli-client.schema.json");
    for (const pkg of provenance.packages) {
      const local = readFileSync(join(repo, "dist/packages", pkg.tarball));
      expect(pkg.sha256).toBe(createHash("sha256").update(local).digest("hex"));
      const published = registry.tarballs.get(`${pkg.name}-${VERSION}.tgz`)!;
      expect(`sha512-${createHash("sha512").update(published).digest("base64")}`).toBe(pkg.integrity);
    }
    for (const notice of provenance.notices) expect(registry.assets.has(notice)).toBe(true);

    const release = registry.releases.get(TAG)!;
    expect(release.draft).toBe(false);
    expect(release.make_latest).toBe("false");
    expect(provenance.registry).toBe("https://registry.npmjs.org/");
    expect(provenance.pipeline_url).toBe("https://github.com/MelonSmasher/noli/actions/runs/1");
    expect(urls.every(url => !url.includes(TOKEN) && !url.includes(GH_TOKEN))).toBe(true);
    expect(release.assets.map(link => link.name)).toEqual([
      "provenance.json", ...provenance.notices, ...provenance.packages.map((pkg: { tarball: string }) => pkg.tarball),
    ]);
    expect(release.body).toContain(COMMIT);
    for (const pkg of provenance.packages) expect(release.body).toContain(pkg.integrity);

    const again = await run([]);
    expect(again.code).not.toBe(0);
    expect(again.output).toContain(`@melonsmasher/noli-contracts@${VERSION} is already published`);
    expect(registry.publishes).toHaveLength(2);
  }, 120_000);

  // Negative controls: the registry misreports what it stored; nothing is recorded.
  test.each([
    ["tarball", "differs from the packed one"],
    ["shasum", "registry shasum for @melonsmasher/noli-contracts"],
    ["integrity", "registry integrity for @melonsmasher/noli-contracts"],
    ["nointegrity", "registry integrity for @melonsmasher/noli-contracts"],
    ["offhost", "is not under"],
  ] as const)("fails post-publish verification when the registry's %s does not match", async (tamper, message) => {
    registry.reset(tamper);
    const result = await run([]);
    expect(result.code).not.toBe(0);
    expect(result.output).toContain(message);
    expect(registry.assets.size).toBe(0);
    expect(registry.releases.size).toBe(0);
  }, 120_000);

  test("waits for metadata that lists the new version a few polls after publishing", async () => {
    registry.reset();
    registry.lag = 2;
    const result = await run([]);
    expect(result.output).toContain(`@melonsmasher/noli-contracts@${VERSION} is not in the registry metadata yet (poll 1); waiting 1000 ms`);
    expect(result.output).toContain(`@melonsmasher/noli-contracts@${VERSION} is not in the registry metadata yet (poll 2); waiting 2000 ms`);
    expect(result.output).toContain(`@melonsmasher/noli-presentation@${VERSION} published tarball verified`);
    expect(result.code).toBe(0);
    expect(registry.lagged).toBe(2);
    expect(registry.releases.has(TAG)).toBe(true);
  }, 120_000);

  test("waits for a brand-new package whose metadata answers 404 until the registry serves it", async () => {
    registry.reset();
    registry.unreplicated = 2;
    const result = await run([]);
    expect(result.output).toContain(`@melonsmasher/noli-contracts@${VERSION} is not in the registry metadata yet (poll 1); waiting 1000 ms`);
    expect(result.output).toContain(`@melonsmasher/noli-contracts@${VERSION} is not in the registry metadata yet (poll 2); waiting 2000 ms`);
    expect(result.output).toContain(`@melonsmasher/noli-presentation@${VERSION} published tarball verified`);
    expect(result.code).toBe(0);
    expect(registry.lagged).toBe(2);
    expect(registry.releases.has(TAG)).toBe(true);
  }, 120_000);

  test("fails with a clear message when the version never appears within the bound, recording nothing", async () => {
    registry.reset();
    registry.lag = 1_000;
    const result = await run([], "ci", TAG, { NOLI_PUBLISH_METADATA_WAIT_MS: "2500" });
    expect(result.code).not.toBe(0);
    expect(result.output).toMatch(new RegExp(`@melonsmasher/noli-contracts@${VERSION.replaceAll(".", "\\.")} is not in the registry metadata after 3 polls over \\d+s \\(limit 3s\\)`));
    expect(registry.lagged).toBe(3);
    expect(registry.assets.size).toBe(0);
    expect(registry.releases.size).toBe(0);
  }, 120_000);

  test("fails on a wrong shasum at once, without waiting", async () => {
    registry.reset("shasum");
    const result = await run([], "ci", TAG, { NOLI_PUBLISH_METADATA_WAIT_MS: "600000" });
    expect(result.code).not.toBe(0);
    expect(result.output).toContain("registry shasum for @melonsmasher/noli-contracts");
    expect(registry.releases.size).toBe(0);
  }, 120_000);

  test.each([
    ["nodist", "lists @melonsmasher/noli-contracts@"],
    ["nonjson", "registry metadata for @melonsmasher/noli-contracts is malformed"],
  ] as const)("fails at once on %s metadata, without waiting", async (tamper, message) => {
    registry.reset(tamper);
    const result = await run([], "ci", TAG, { NOLI_PUBLISH_METADATA_WAIT_MS: "600000" });
    expect(result.code).not.toBe(0);
    expect(result.output).toContain(message);
    expect(result.output).not.toContain("not in the registry metadata yet");
    expect(registry.releases.size).toBe(0);
  }, 120_000);

  test("aborts a metadata request that runs past the deadline", async () => {
    registry.reset();
    // The metadata response is held until the script has exited: it can only
    // finish by aborting the request at its own deadline.
    const { promise, resolve: release } = Promise.withResolvers<void>();
    registry.stall = promise;
    const result = await run([], "ci", TAG, { NOLI_PUBLISH_METADATA_WAIT_MS: "1000" });
    release();
    expect(result.code).not.toBe(0);
    expect(result.output).toContain(`registry metadata request 1 for @melonsmasher/noli-contracts@${VERSION} did not complete before the deadline (1000 ms)`);
    expect(registry.releases.size).toBe(0);
  }, 120_000);

  test("a zero wait override reads once without waiting; a negative one is refused before publishing", async () => {
    registry.reset();
    registry.lag = 1;
    const zero = await run([], "ci", TAG, { NOLI_PUBLISH_METADATA_WAIT_MS: "0" });
    expect(zero.code).not.toBe(0);
    expect(zero.output).toContain(`@melonsmasher/noli-contracts@${VERSION} is not in the registry metadata after 1 polls`);
    expect(zero.output).not.toContain("not in the registry metadata yet");
    expect(registry.lagged).toBe(1);

    registry.reset();
    const negative = await run([], "ci", TAG, { NOLI_PUBLISH_METADATA_WAIT_MS: "-1" });
    expect(negative.code).not.toBe(0);
    expect(negative.output).toContain('NOLI_PUBLISH_METADATA_WAIT_MS must be a non-negative integer of milliseconds, got "-1"');
    expect(registry.publishes).toEqual([]);
  }, 120_000);

  test("refuses a tag whose version differs from the packages", async () => {
    registry.reset();
    const result = await run([], "ci", "packages-v999.0.0");
    expect(result.code).not.toBe(0);
    expect(result.output).toContain("but the tag is packages-v999.0.0");
    expect(registry.publishes).toEqual([]);
  }, 120_000);

});

describe("draft recovery", () => {
  test("resumes an identical partial draft without replacing any asset", async () => {
    registry.reset();
    expect((await run([])).code).toBe(0);
    const release = registry.releases.get(TAG)!;
    const kept = registry.assets.get("provenance.json")!;
    release.draft = true;
    for (const asset of release.assets) if (asset.name !== "provenance.json") registry.assets.delete(asset.name);
    release.assets = release.assets.filter(asset => asset.name === "provenance.json");
    const result = await run(["--verify-published", VERSION, "--from", join(repo, "dist/packages"), "--record"], "local");
    expect(result.code).toBe(0);
    expect(result.output).toContain("provenance.json already recorded");
    expect(registry.assets.get("provenance.json")).toBe(kept);
    expect(release.draft).toBe(false);
    expect(release.assets).toHaveLength(registry.assets.size);
    expect(registry.publishes).toEqual(PACKAGES);
  }, 120_000);
});

describe("--verify-published", () => {
  // A published release whose tarballs and provenance are copied out, like a downloaded job artifact.
  let artifacts = "";
  beforeAll(async () => {
    registry.reset();
    expect((await run([])).code).toBe(0);
    artifacts = mkdtempSync(join(tmpdir(), "noli-publish-artifacts-"));
    cpSync(join(repo, "dist/packages"), artifacts, { recursive: true });
  }, 120_000);
  afterAll(() => rmSync(artifacts, { recursive: true, force: true }));
  const verify = (...extra: string[]) => run(["--verify-published", VERSION, "--from", artifacts, ...extra], "local");

  test("verifies an already-published version without republishing, and fails when the served tarball differs", async () => {
    registry.tamper = "none";
    const ok = await verify();
    expect(ok.output).toContain(`@melonsmasher/noli-contracts@${VERSION} published tarball verified`);
    expect(ok.code).toBe(0);
    registry.tamper = "tarball";
    const tampered = await verify();
    registry.tamper = "none";
    expect(tampered.code).not.toBe(0);
    expect(tampered.output).toContain("differs from the packed one");
    expect(registry.publishes).toEqual(PACKAGES);
  }, 120_000);

  test("rejects local artifacts that do not match their provenance, or another version", async () => {
    const copy = mkdtempSync(join(tmpdir(), "noli-publish-tampered-"));
    try {
      cpSync(artifacts, copy, { recursive: true });
      appendFileSync(join(copy, "melonsmasher-noli-contracts-" + VERSION + ".tgz"), "x");
      const tampered = await run(["--verify-published", VERSION, "--from", copy], "local");
      expect(tampered.code).not.toBe(0);
      expect(tampered.output).toContain("does not match its provenance");
    } finally {
      rmSync(copy, { recursive: true, force: true });
    }
    const other = await run(["--verify-published", "9.9.9", "--from", artifacts], "local");
    expect(other.code).not.toBe(0);
    expect(other.output).toContain("not packages-v9.9.9");
  }, 120_000);

  test("--record attaches provenance and the release once, accepts a repeat and refuses different recorded content", async () => {
    registry.assets.clear();
    registry.releases.clear();
    const first = await verify("--record");
    expect(first.code).toBe(0);
    expect(new Uint8Array(readFileSync(join(artifacts, "provenance.json")))).toEqual(registry.assets.get("provenance.json")!);
    expect(registry.releases.get(TAG)!.assets.some(link => link.name === "provenance.json")).toBe(true);

    const repeat = await verify("--record");
    expect(repeat.code).toBe(0);
    expect(repeat.output).toContain("provenance.json already recorded");
    expect(repeat.output).toContain(`release ${TAG} records the provenance`);

    registry.assets.set("provenance.json", Uint8Array.from(Buffer.from("{}")));
    const conflict = await verify("--record");
    expect(conflict.code).not.toBe(0);
    expect(conflict.output).toContain("already holds a different provenance.json");
    expect(registry.publishes).toEqual(PACKAGES);
  }, 120_000);

  // The stand-in redirects to a second origin (localhost vs 127.0.0.1, another port), as object storage would.
  test.each(["ci", "local"] as const)("follows download redirects without credentials (%s token)", async mode => {
    registry.assets.clear();
    registry.releases.clear();
    expect((await verify("--record")).code).toBe(0);
    registry.redirect = "downloads";
    sink.length = 0;
    const result = await run(["--verify-published", VERSION, "--from", artifacts, "--record"], mode);
    registry.redirect = "none";
    expect(result.output).toContain("provenance.json already recorded");
    expect(result.code).toBe(0);
    expect(sink.filter(request => request.path.startsWith("/tarball/"))).toHaveLength(2);
    expect(sink.filter(request => request.path.startsWith("/asset/")).length).toBeGreaterThan(0);
    expect(sink.flatMap(request => request.credentials)).toEqual([]);
  }, 120_000);

  test("refuses redirected authenticated API calls without sending them on", async () => {
    registry.assets.clear();
    registry.releases.clear();
    registry.redirect = "api";
    sink.length = 0;
    const upload = await run(["--verify-published", VERSION, "--from", artifacts, "--record"], "ci");
    registry.redirect = "none";
    expect(upload.code).not.toBe(0);
    expect(upload.output).toContain("GET");
    expect(upload.output).toContain("refusing to follow an authenticated request");

    expect((await verify("--record")).code).toBe(0);
    registry.releases.clear();
    registry.redirect = "api";
    const release = await run(["--verify-published", VERSION, "--from", artifacts, "--record"], "ci");
    registry.redirect = "none";
    expect(release.code).not.toBe(0);
    expect(release.output).toContain("refusing to follow an authenticated request");
    expect(registry.releases.size).toBe(0);
    expect(sink).toEqual([]);
  }, 120_000);

  test("refuses a download redirect to a non-http scheme", async () => {
    registry.redirect = "file";
    const result = await verify();
    registry.redirect = "none";
    expect(result.code).not.toBe(0);
    expect(result.output).toContain("redirected to an unsupported file: URL");
  }, 120_000);
});
