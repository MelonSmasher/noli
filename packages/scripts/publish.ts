// Publish public npm packages from packages-v<semver>, anonymously verify bytes,
// then upload verified GitHub release assets before publishing the draft.
// bun packages/scripts/publish.ts [--dry-run]
// bun packages/scripts/publish.ts --verify-published <version> --from <dir> [--record]
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { buildAll, type Built } from "./build";
import { capabilities, schemaHashes } from "../contracts/scripts/gen-types";

const here = import.meta.dir;
const repo = resolve(here, "../..");
const out = join(repo, "dist/packages");
const TAG = /^packages-v((?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?)$/;
const FILE_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;

function env(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`publish: ${name} is not set`);
  return value;
}

const REGISTRY = "https://registry.npmjs.org/";

function github(): { releases: string; headers: Record<string, string> } {
  const api = env("GITHUB_API_URL").replace(/\/$/, "");
  const repository = env("GITHUB_REPOSITORY");
  if (!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repository)) throw new Error("publish: invalid GITHUB_REPOSITORY");
  return { releases: `${api}/repos/${repository}/releases`, headers: { authorization: `Bearer ${env("GITHUB_TOKEN")}`, accept: "application/vnd.github+json" } };
}

type Digests = { sha256: string; sha1: string; integrity: string };

function digests(bytes: Uint8Array): Digests {
  return {
    sha256: createHash("sha256").update(bytes).digest("hex"),
    sha1: createHash("sha1").update(bytes).digest("hex"),
    integrity: `sha512-${createHash("sha512").update(bytes).digest("base64")}`,
  };
}

/** A packed tarball on disk and its digests. */
type Packed = Digests & { name: string; version: string; tarball: string; path: string };

type ProvenancePackage = { name: string; version: string; tarball: string; sha256: string; integrity: string };
export type Provenance = {
  tag: string | null;
  version: string;
  source_commit: string | null;
  pipeline_url: string | null;
  registry: string | null;
  packages: ProvenancePackage[];
  schemas: Record<string, string>;
  capabilities: unknown;
  notices: string[];
};

async function pack(built: Built): Promise<Packed> {
  const filename = `${built.name.replace(/^@/, "").replace("/", "-")}-${built.version}.tgz`;
  const path = join(out, filename);
  const child = Bun.spawn(["bun", "pm", "pack", "--filename", path, "--quiet"], {
    cwd: built.dir,
    stdout: "inherit",
    stderr: "inherit",
  });
  if ((await child.exited) !== 0) throw new Error(`publish: packing ${built.name} failed`);
  return { name: built.name, version: built.version, tarball: filename, path, ...digests(readFileSync(path)) };
}

/** An anonymous registry metadata answer: status and JSON (or raw text). */
type Metadata = { status: number; body: unknown };

/** The registry's metadata document for `name`, always read anonymously. */
async function metadata(registry: string, name: string, signal?: AbortSignal): Promise<Metadata> {
  const response = await fetch(`${registry}${encodeURIComponent(name)}`, { redirect: "manual", signal });
  const text = await response.text();
  try {
    return { status: response.status, body: JSON.parse(text) };
  } catch {
    return { status: response.status, body: text };
  }
}

/** Reads `path` from untrusted JSON without assuming its shape. */
function field(value: unknown, ...path: string[]): unknown {
  for (const key of path) {
    if (!value || typeof value !== "object" || !Object.hasOwn(value, key)) return undefined;
    value = Reflect.get(value, key);
  }
  return value;
}

const isRedirect = (status: number) => status >= 300 && status < 400;

/** An authenticated GitHub API call. A redirect is refused, so the credential never follows it to another origin. */
async function authenticated(url: string, init: RequestInit & { headers: Record<string, string> }): Promise<Response> {
  const response = await fetch(url, { ...init, redirect: "manual" });
  if (isRedirect(response.status)) {
    await response.body?.cancel();
    throw new Error(`publish: ${init.method ?? "GET"} ${url} was redirected (${response.status}) to ${response.headers.get("location") ?? "an unnamed location"}; refusing to follow an authenticated request`);
  }
  return response;
}

/** Downloads may redirect, but credentials are never forwarded. */
async function download(url: string, headers: Record<string, string>): Promise<Response> {
  const plain = new URL(url).protocol === "http:";
  let current = new URL(url);
  let response = await fetch(current, { headers, redirect: "manual" });
  for (let hops = 0; isRedirect(response.status); hops++) {
    const location = response.headers.get("location");
    await response.body?.cancel();
    if (!location || hops === 5) throw new Error(`publish: downloading ${url} was redirected without a usable location`);
    current = new URL(location, current);
    if (current.protocol !== "https:" && !(plain && current.protocol === "http:")) {
      throw new Error(`publish: downloading ${url} was redirected to an unsupported ${current.protocol} URL`);
    }
    response = await fetch(current, { redirect: "manual" });
  }
  return response;
}

/**
 * Total time post-publish verification waits for a version to appear in the
 * npm metadata. `NOLI_PUBLISH_METADATA_WAIT_MS` overrides
 * it; 0 means a single read with no waiting (bounded by the 30 s request
 * limit), and negative or non-integer values are refused.
 */
function metadataWaitMs(): number {
  const raw = process.env.NOLI_PUBLISH_METADATA_WAIT_MS;
  if (raw === undefined || raw === "") return 180_000;
  const value = Number(raw);
  if (!Number.isInteger(value) || value < 0) throw new Error(`publish: NOLI_PUBLISH_METADATA_WAIT_MS must be a non-negative integer of milliseconds, got "${raw}"`);
  return value;
}

/** Per-request limit when the wait budget is 0, so a single read still cannot hang. */
const SINGLE_READ_MS = 30_000;
/** Time kept back from the backoff so the next metadata request can still finish before the deadline. */
const REQUEST_RESERVE_MS = 1_000;

/**
 * The version's `dist` from the registry metadata, polling with exponential
 * backoff (1 s doubling, capped at 30 s) only while the version is not listed
 * yet: the metadata answers 200 with a `versions` object that has no key for
 * it, or 404 (a package's first publish is served only once the registry has
 * replicated it). Every request is aborted at the deadline, and a response
 * that completes after it is refused. Any other answer (another status, a
 * malformed body, a listed version without an object `dist`) fails at once.
 */
async function publishedDist(registry: string, pkg: Packed): Promise<unknown> {
  const what = `${pkg.name}@${pkg.version}`;
  const budget = metadataWaitMs();
  const started = Date.now();
  const deadline = started + (budget === 0 ? SINGLE_READ_MS : budget);
  const overdue = (polls: number) => new Error(`publish: ${what} is not in the registry metadata after ${polls} polls over ${Math.round((Date.now() - started) / 1000)}s (limit ${Math.round(budget / 1000)}s)`);
  for (let delay = 1_000, polls = 1; ; delay = Math.min(delay * 2, 30_000), polls++) {
    let answer: Metadata;
    try {
      answer = await metadata(registry, pkg.name, AbortSignal.timeout(Math.max(deadline - Date.now(), 1)));
    } catch (error) {
      if (error instanceof Error && (error.name === "TimeoutError" || error.name === "AbortError")) {
        throw new Error(`publish: registry metadata request ${polls} for ${what} did not complete before the deadline (${deadline - started} ms)`);
      }
      throw error;
    }
    if (Date.now() > deadline) throw new Error(`publish: registry metadata request ${polls} for ${what} completed after the deadline (${deadline - started} ms); refusing it`);
    const { status, body } = answer;
    if (status !== 200 && status !== 404) throw new Error(`publish: registry metadata for ${pkg.name} answered ${status}`);
    if (status === 200) {
      const versions = field(body, "versions");
      if (!versions || typeof versions !== "object" || Array.isArray(versions)) {
        throw new Error(`publish: registry metadata for ${pkg.name} is malformed (no versions object)`);
      }
      if (Object.hasOwn(versions, pkg.version)) {
        const dist = field(versions, pkg.version, "dist");
        if (!dist || typeof dist !== "object" || Array.isArray(dist)) throw new Error(`publish: registry metadata lists ${what} without a dist object`);
        return dist;
      }
    }
    // Leave the next request time to complete before the deadline rather than sleeping into it.
    const remaining = budget - (Date.now() - started) - REQUEST_RESERVE_MS;
    if (remaining <= 0) throw overdue(polls);
    const wait = Math.min(delay, remaining);
    console.log(`publish: ${what} is not in the registry metadata yet (poll ${polls}); waiting ${wait} ms`);
    await Bun.sleep(wait);
  }
}

/**
 * Requires every published tarball to be byte-identical to the packed one:
 * the metadata's SHA-1 (`dist.shasum` and `dist.integrity`)
 * must match, and the downloaded bytes must have the packed SHA-512 and SHA-1.
 */
export async function verifyPublished(registry: string, packed: Packed[]): Promise<void> {
  for (const pkg of packed) {
    const what = `${pkg.name}@${pkg.version}`;
    const dist = await publishedDist(registry, pkg);
    const tarball = field(dist, "tarball");
    if (typeof tarball !== "string" || !tarball.startsWith(registry)) {
      throw new Error(`publish: ${what} tarball URL ${String(tarball)} is not under ${registry}; refusing an off-registry tarball`);
    }
    const shasum = field(dist, "shasum");
    if (shasum !== pkg.sha1) throw new Error(`publish: registry shasum for ${what} is ${String(shasum)}, packed ${pkg.sha1}`);
    const integrity = field(dist, "integrity");
    if (integrity !== pkg.integrity) {
      throw new Error(`publish: registry integrity for ${what} is ${String(integrity)}, packed ${pkg.integrity}`);
    }
    const response = await download(tarball, {});
    if (!response.ok) throw new Error(`publish: downloading ${tarball} answered ${response.status}`);
    const downloaded = digests(new Uint8Array(await response.arrayBuffer()));
    if (downloaded.integrity !== pkg.integrity || downloaded.sha1 !== pkg.sha1) {
      throw new Error(`publish: the published ${what} tarball differs from the packed one (downloaded ${downloaded.integrity}, packed ${pkg.integrity})`);
    }
    console.log(`publish: ${what} published tarball verified (${pkg.integrity}, sha1 ${pkg.sha1})`);
  }
}

function releaseDescription(provenance: Provenance, packed: Packed[]): string {
  const rows = packed.map(pkg => `| \`${pkg.name}\` | \`${pkg.version}\` | \`${pkg.integrity}\` | \`${pkg.sha256}\` |`);
  const schemas = Object.entries(provenance.schemas).map(([name, sha]) => `| \`${name}\` | \`${sha}\` |`);
  return [
    `Shared TypeScript packages ${provenance.version}, published to npmjs.org (\`${provenance.registry ?? ""}\`).`,
    "",
    `- Source commit: \`${provenance.source_commit ?? "unknown"}\``,
    `- Actions run: ${provenance.pipeline_url ?? "unknown"}`,
    "- Provenance, third-party notices and tarballs: the release assets below.",
    "",
    "| Package | Version | Tarball integrity (SHA-512) | Tarball SHA-256 |",
    "|---|---|---|---|",
    ...rows,
    "",
    "| Schema | SHA-256 |",
    "|---|---|",
    ...schemas,
    "",
  ].join("\n");
}

type Asset = { id: number; name: string; url: string };
type Release = { id: number; draft: boolean; upload_url: string; assets: Asset[] };

function releaseFiles(from: string, provenance: Provenance, packed: Packed[]): Map<string, Uint8Array> {
  const files = new Map<string, Uint8Array>();
  for (const name of ["provenance.json", ...provenance.notices, ...packed.map(pkg => pkg.tarball)]) {
    files.set(name, readFileSync(join(from, name)));
  }
  return files;
}

async function checkAssets(release: Release, files: Map<string, Uint8Array>, headers: Record<string, string>): Promise<void> {
  const names = new Set<string>();
  for (const asset of release.assets) {
    const local = files.get(asset.name);
    if (!local || names.has(asset.name)) throw new Error(`publish: release has unexpected or duplicate asset ${asset.name}`);
    names.add(asset.name);
    const api = new URL(env("GITHUB_API_URL"));
    if (new URL(asset.url).origin !== api.origin || !asset.url.startsWith(api.href.replace(/\/$/, "") + "/")) throw new Error("publish: asset URL is outside the GitHub API");
    const response = await download(asset.url, { ...headers, accept: "application/octet-stream" });
    if (!response.ok) throw new Error(`publish: reading asset ${asset.name} answered ${response.status}`);
    if (digests(new Uint8Array(await response.arrayBuffer())).sha256 !== digests(local).sha256) {
      throw new Error(`publish: release already holds a different ${asset.name}; refusing to overwrite`);
    }
  }
}

async function existingRelease(tag: string, files: Map<string, Uint8Array>): Promise<Release | null> {
  const { releases, headers } = github();
  const response = await authenticated(`${releases}/tags/${encodeURIComponent(tag)}`, { headers });
  if (response.status === 404) { await response.body?.cancel(); return null; }
  if (!response.ok) throw new Error(`publish: reading release answered ${response.status}`);
  const release = await response.json() as Release;
  await checkAssets(release, files, headers);
  if (!release.draft && release.assets.length !== files.size) throw new Error("publish: published release is missing assets");
  return release;
}

/** Resume identical drafts, never replace assets, and publish only after verifying all bytes. */
async function record(from: string, provenance: Provenance, packed: Packed[]): Promise<void> {
  if (!provenance.tag) throw new Error("publish: provenance has no tag; refusing to record");
  const files = releaseFiles(from, provenance, packed);
  const { releases, headers } = github();
  let release = await existingRelease(provenance.tag, files);
  if (!release) {
    const response = await authenticated(releases, {
      method: "POST", headers: { ...headers, "content-type": "application/json" },
      body: JSON.stringify({ tag_name: provenance.tag, target_commitish: provenance.source_commit, name: `Shared packages ${provenance.version}`, body: releaseDescription(provenance, packed), draft: true, make_latest: "false" }),
    });
    if (!response.ok) throw new Error(`publish: creating release answered ${response.status}`);
    release = await response.json() as Release;
  }
  for (const [name, bytes] of files) {
    if (release.assets.some(asset => asset.name === name)) { console.log(`publish: ${name} already recorded`); continue; }
    const upload = new URL(release.upload_url.split("{")[0]!);
    const api = new URL(env("GITHUB_API_URL"));
    if (upload.origin !== api.origin && !(api.hostname === "api.github.com" && upload.origin === "https://uploads.github.com")) throw new Error("publish: untrusted GitHub upload host");
    upload.searchParams.set("name", name);
    const response = await authenticated(upload.href, { method: "POST", headers: { ...headers, "content-type": "application/octet-stream" }, body: new Uint8Array(bytes) });
    if (!response.ok) throw new Error(`publish: uploading ${name} answered ${response.status}`);
    release.assets.push(await response.json() as Asset);
  }
  await checkAssets(release, files, headers);
  if (release.draft) {
    const response = await authenticated(`${releases}/${release.id}`, { method: "PATCH", headers: { ...headers, "content-type": "application/json" }, body: JSON.stringify({ draft: false, make_latest: "false" }) });
    if (!response.ok) throw new Error(`publish: publishing release answered ${response.status}`);
  }
  console.log(`publish: release ${provenance.tag} records the provenance`);
}

function notices(pkg: Built): string | null {
  try {
    return readFileSync(join(pkg.dir, "THIRD_PARTY_NOTICES"), "utf8");
  } catch {
    return null;
  }
}

const workspaceNames = () =>
  ["contracts", "presentation"].map(dir => String(field(JSON.parse(readFileSync(join(repo, "packages", dir, "package.json"), "utf8")), "name")));

/** Validates a provenance.json read from disk; it names the files the verifier reads next to it. */
function readProvenance(path: string): Provenance {
  const value: unknown = JSON.parse(readFileSync(path, "utf8"));
  const text = (key: string) => {
    const v = field(value, key);
    if (v !== null && typeof v !== "string") throw new Error(`publish: ${path}: ${key} is not a string`);
    return v;
  };
  const version = text("version");
  if (typeof version !== "string") throw new Error(`publish: ${path}: version is missing`);
  const packages = field(value, "packages");
  const notices = field(value, "notices");
  const schemas = field(value, "schemas");
  if (!Array.isArray(packages) || !Array.isArray(notices) || !schemas || typeof schemas !== "object") {
    throw new Error(`publish: ${path} is not a provenance manifest`);
  }
  const strings = (entry: unknown, keys: string[]) => keys.every(key => typeof field(entry, key) === "string");
  if (!packages.every(entry => strings(entry, ["name", "version", "tarball", "sha256", "integrity"]))) {
    throw new Error(`publish: ${path} has a malformed package entry`);
  }
  for (const name of [...packages.map(entry => String(field(entry, "tarball"))), ...notices]) {
    if (typeof name !== "string" || !FILE_NAME.test(name)) throw new Error(`publish: ${path} names an unsafe file ${String(name)}`);
  }
  return {
    tag: text("tag"),
    version,
    source_commit: text("source_commit"),
    pipeline_url: text("pipeline_url"),
    registry: text("registry"),
    packages: packages.map(entry => ({
      name: String(field(entry, "name")),
      version: String(field(entry, "version")),
      tarball: String(field(entry, "tarball")),
      sha256: String(field(entry, "sha256")),
      integrity: String(field(entry, "integrity")),
    })),
    schemas: Object.fromEntries(Object.entries(schemas).map(([name, sha]) => [name, String(sha)])),
    capabilities: field(value, "capabilities"),
    notices: notices.map(String),
  };
}

/** Verifies (and with `--record`, records) an already-published version from its packed tarballs and provenance. */
async function verifyPublishedVersion(version: string, from: string, recordToo: boolean): Promise<void> {
  const registry = REGISTRY;
  const provenance = readProvenance(join(from, "provenance.json"));
  if (provenance.version !== version || provenance.tag !== `packages-v${version}`) {
    throw new Error(`publish: ${from}/provenance.json is for ${provenance.tag ?? provenance.version}, not packages-v${version}`);
  }
  if (provenance.registry !== registry) throw new Error(`publish: provenance names registry ${String(provenance.registry)}, not ${registry}`);
  const expected = workspaceNames().sort();
  if (provenance.packages.map(pkg => pkg.name).sort().join() !== expected.join()) {
    throw new Error(`publish: provenance must list exactly ${expected.join(", ")}`);
  }
  const packed: Packed[] = provenance.packages.map(pkg => {
    if (pkg.version !== version) throw new Error(`publish: provenance lists ${pkg.name}@${pkg.version}, not ${version}`);
    const path = join(from, pkg.tarball);
    const local = digests(readFileSync(path));
    if (local.sha256 !== pkg.sha256 || local.integrity !== pkg.integrity) {
      throw new Error(`publish: ${path} does not match its provenance (sha256 ${local.sha256}, provenance ${pkg.sha256})`);
    }
    return { ...pkg, path, ...local };
  });
  await verifyPublished(registry, packed);
  if (recordToo) await record(from, provenance, packed);
}

async function main(dryRun: boolean): Promise<void> {
  const tag = process.env.GITHUB_REF_TYPE === "tag" ? env("GITHUB_REF_NAME") : null;
  if (!dryRun && !tag) throw new Error("publish: GITHUB_REF_TYPE must be tag");
  const version = tag ? TAG.exec(tag)?.[1] : null;
  if (tag && !version) throw new Error(`publish: tag ${tag} is not packages-v<semver>`);
  const manifests = ["contracts", "presentation"].map(dir => JSON.parse(readFileSync(join(repo, "packages", dir, "package.json"), "utf8")) as { name: string; version: string });
  for (const pkg of manifests) {
    if (version && pkg.version !== version) throw new Error(`publish: ${pkg.name} is ${pkg.version} but the tag is ${tag}`);
  }
  if (new Set(manifests.map(pkg => pkg.version)).size !== 1) throw new Error("publish: both packages must share one version");
  if (!dryRun) {
    for (const name of ["GITHUB_SHA", "GITHUB_SERVER_URL", "GITHUB_RUN_ID", "NPM_TOKEN"]) env(name);
    github();
    metadataWaitMs();
  }
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  const built = buildAll();
  const packed: Packed[] = [];
  for (const pkg of built) packed.push(await pack(pkg));

  const provenance: Provenance = {
    tag,
    version: built[0]!.version,
    source_commit: process.env.GITHUB_SHA ?? null,
    pipeline_url: process.env.GITHUB_SERVER_URL && process.env.GITHUB_REPOSITORY && process.env.GITHUB_RUN_ID
      ? `${process.env.GITHUB_SERVER_URL}/${process.env.GITHUB_REPOSITORY}/actions/runs/${process.env.GITHUB_RUN_ID}` : null,
    registry: REGISTRY,
    packages: packed.map(pkg => ({ name: pkg.name, version: pkg.version, tarball: pkg.tarball, sha256: pkg.sha256, integrity: pkg.integrity })),
    schemas: await schemaHashes(),
    capabilities: await capabilities(),
    notices: [],
  };
  for (const pkg of built) {
    const notice = notices(pkg);
    if (!notice) continue;
    const name = `${packed.find(p => p.name === pkg.name)!.tarball.replace(/\.tgz$/, "")}.THIRD_PARTY_NOTICES`;
    writeFileSync(join(out, name), notice);
    provenance.notices.push(name);
  }
  writeFileSync(join(out, "provenance.json"), `${JSON.stringify(provenance, null, 2)}\n`);
  if (dryRun) {
    console.log(`publish: dry run; wrote ${join(out, "provenance.json")}`);
    for (const pkg of packed) console.log(`  ${pkg.name}@${pkg.version} ${pkg.tarball} sha256=${pkg.sha256}`);
    return;
  }

  const token = env("NPM_TOKEN");
  const registry = REGISTRY;

  for (const pkg of packed) {
    const { status, body } = await metadata(registry, pkg.name);
    if (status === 404) continue;
    if (status !== 200) throw new Error(`publish: registry answered ${status} for ${pkg.name}`);
    const versions = field(body, "versions");
    if (!versions || typeof versions !== "object" || Array.isArray(versions)) throw new Error(`publish: registry metadata for ${pkg.name} is malformed (no versions object)`);
    if (field(body, "versions", pkg.version) !== undefined) throw new Error(`publish: ${pkg.name}@${pkg.version} is already published; versions are immutable`);
  }
  await existingRelease(tag!, releaseFiles(out, provenance, packed));

  for (const pkg of packed) {
    const child = Bun.spawn(["bun", "publish", pkg.path, "--registry", registry, "--access", "public"], {
      cwd: out,
      env: { ...Object.fromEntries(Object.entries(process.env).filter(([key]) => key !== "GITHUB_TOKEN" && key !== "NPM_TOKEN")), NPM_CONFIG_TOKEN: token },
      stdout: "inherit",
      stderr: "inherit",
    });
    if ((await child.exited) !== 0) throw new Error(`publish: publishing ${pkg.name}@${pkg.version} failed`);
  }

  await verifyPublished(registry, packed);
  await record(out, provenance, packed);
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const allowed: Record<string, true> = { "--dry-run": true, "--verify-published": true, "--from": true, "--record": true };
  for (const arg of args) if (arg.startsWith("--") && !Object.hasOwn(allowed, arg)) throw new Error(`publish: unknown option ${arg}`);
  const option = (name: string) => {
    const i = args.indexOf(name);
    if (i < 0) return undefined;
    const value = args[i + 1];
    if (!value || value.startsWith("--")) throw new Error(`publish: ${name} needs a value`);
    return value;
  };
  if (args.includes("--verify-published")) {
    const version = option("--verify-published")!;
    await verifyPublishedVersion(version, resolve(option("--from") ?? out), args.includes("--record"));
  } else {
    await main(args.includes("--dry-run"));
  }
}
