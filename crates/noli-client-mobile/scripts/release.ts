// Packages and publishes the noli-client-mobile native artifacts (noli#24).
//
//   bun crates/noli-client-mobile/scripts/release.ts package [--version <v>]
//   bun crates/noli-client-mobile/scripts/release.ts publish
//
// `package` gathers what build-ios.sh, build-android.sh and
// package-archives.sh left in dist/client-mobile into dist/client-mobile/release:
//   NoliClientMobile.xcframework.zip     iOS device + simulator static libraries
//   noli-client-mobile-android.zip       jniLibs/{arm64-v8a,x86_64}/libnoli_client_mobile.so
//   noli-client-mobile-bindings.zip      generated Swift and Kotlin bindings
//   noli-client-mobile-notices.zip       licence/copyright/notice files of every linked component
//   licenses.json                        the same components and notice texts, in the shape of
//                                        noli-mobile's third-party-licenses.json (kind "native")
//   noli-client-mobile-<target>.spdx.json  SPDX 2.3 SBOM of each target's library
//   provenance.json                      source, toolchains, UniFFI, mobile_c_abi, SHA-256s
// It refuses inputs built from another commit, another Mesh Core ABI or
// another UniFFI version than this checkout declares. Without a release tag
// the version is 0.0.0-dev.<commit>.
//
// `publish` runs only for a `client-mobile-v<semver>` tag on GitHub Actions.
// GITHUB_TOKEN is sent in headers only. It verifies provenance, refuses any
// differing existing asset, creates or resumes a draft release, uploads with
// provenance.json last, and downloads every asset to verify its SHA-256 before
// publishing without changing the repository's latest release. Authenticated
// writes never follow redirects; redirected downloads carry no credentials.
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const crate = resolve(import.meta.dir, "..");
const repo = resolve(crate, "../..");
export const PACKAGE = "noli-client-mobile";
export const TAG = /^client-mobile-v(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)$/;
export const ARCHIVES = [
  "NoliClientMobile.xcframework.zip", "noli-client-mobile-android.zip", "noli-client-mobile-bindings.zip", "noli-client-mobile-notices.zip",
] as const;
const ARCHIVE_INPUTS: Record<(typeof ARCHIVES)[number], string> = {
  "NoliClientMobile.xcframework.zip": "ios",
  "noli-client-mobile-android.zip": "android",
  "noli-client-mobile-bindings.zip": "bindings",
  "noli-client-mobile-notices.zip": "notices",
};
/** Each target: its build platform, and its library inside that platform's archive. */
export const TARGETS: Record<string, { platform: "ios" | "android"; archive: (typeof ARCHIVES)[number]; library: string }> = {
  "aarch64-apple-ios": { platform: "ios", archive: "NoliClientMobile.xcframework.zip", library: "NoliClientMobile.xcframework/ios-arm64/libnoli_client_mobile.a" },
  "aarch64-apple-ios-sim": { platform: "ios", archive: "NoliClientMobile.xcframework.zip", library: "NoliClientMobile.xcframework/ios-arm64-simulator/libnoli_client_mobile.a" },
  "aarch64-linux-android": { platform: "android", archive: "noli-client-mobile-android.zip", library: "jniLibs/arm64-v8a/libnoli_client_mobile.so" },
  "x86_64-linux-android": { platform: "android", archive: "noli-client-mobile-android.zip", library: "jniLibs/x86_64/libnoli_client_mobile.so" },
};
const sbomName = (target: string) => `${PACKAGE}-${target}.spdx.json`;
/** Every file a release publishes besides provenance.json. */
export const RELEASE_FILES = [...ARCHIVES, "licenses.json", ...Object.keys(TARGETS).map(sbomName)];

export type BuildInfo = {
  platform: string;
  commit: string;
  rustc: string;
  cargo: string;
  uniffi: string;
  profile: string;
  mobile_c_abi: number;
  [field: string]: unknown;
};

export type PublishedFile = { name: string; size: number; sha256: string };

/** One linked component, as scripts/notices.py records it in crates.json. */
export type Component = {
  name: string;
  version: string;
  license: string;
  repository: string | null;
  workspace: boolean;
  files: { path: string; sha256: string }[];
  override?: string;
  note?: string;
};

/** noli-mobile's third-party-licenses.json (src/licences/manifest.ts). */
export type LicenceManifest = {
  schemaVersion: 1;
  entries: { kind: "native"; name: string; version: string; license: string; source: string | null; textId: string }[];
  texts: Record<string, string>;
};

export type Provenance = {
  package: string;
  version: string;
  tag: string | null;
  source: { project: string | null; commit: string; pipeline: string | null; job: string | null };
  mobile_c_abi: number;
  uniffi: string;
  rust: string;
  builds: BuildInfo[];
  bindings: { swift_module: string; kotlin_package: string };
  files: PublishedFile[];
  contents: Record<string, { path: string; sha256: string }[]>;
};

export function sha256(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

const sha1 = (bytes: Uint8Array | string) => createHash("sha1").update(bytes).digest("hex");

function fail(message: string): never {
  throw new Error(`release: ${message}`);
}

/** The single declared Mesh Core ABI (MOBILE_C_ABI), as src/mesh.rs reads it. */
export function declaredAbi(root = crate): number {
  const text = readFileSync(join(root, "MOBILE_C_ABI"), "utf8");
  if (!/^[1-9][0-9]*\n?$/.test(text)) fail("MOBILE_C_ABI must hold one positive decimal");
  return Number(text.trim());
}

/** The locked UniFFI version (the bindings embed its contract). */
export function lockedUniffi(lock = readFileSync(join(repo, "Cargo.lock"), "utf8")): string {
  const match = /\[\[package\]\]\nname = "uniffi"\nversion = "([^"]+)"/.exec(lock);
  if (!match) fail("Cargo.lock has no uniffi package");
  return match[1]!;
}

/** `release: x.y.z` of `rustc -vV`. */
function rustRelease(rustc: string): string {
  const match = /^release: (\S+)$/m.exec(rustc);
  if (!match) fail(`unrecognised rustc version output: ${rustc}`);
  return match[1]!;
}

/** Rejects builds from another commit, ABI, UniFFI or Rust release. */
export function checkBuilds(builds: BuildInfo[], expected: { commit: string; abi: number; uniffi: string }): string {
  if (builds.length === 0) fail("no build outputs");
  const rust = new Set<string>();
  for (const build of builds) {
    if (build.commit !== expected.commit) fail(`${build.platform} was built from ${build.commit}, not ${expected.commit}`);
    if (build.mobile_c_abi !== expected.abi) fail(`${build.platform} was built for mobile_c_abi ${build.mobile_c_abi}, MOBILE_C_ABI says ${expected.abi}`);
    if (build.uniffi !== expected.uniffi) fail(`${build.platform} used UniFFI ${build.uniffi}, Cargo.lock pins ${expected.uniffi}`);
    if (build.profile !== "mobile-release") fail(`${build.platform} was built with profile ${build.profile}`);
    rust.add(rustRelease(build.rustc));
  }
  if (rust.size !== 1) fail(`builds used different Rust releases: ${[...rust].join(", ")}`);
  return [...rust][0]!;
}

/** A component's notice text: its files in order, each under its name when there are several. */
function noticeText(component: Component, read: (path: string) => string): string {
  // The HTML is the toolchain's original; its plain-text rendering is the text to show.
  const files = component.files.filter(file => !(component.name === "rust-std" && file.path.endsWith(".html")));
  if (files.length === 1) return read(files[0]!.path);
  return files.map(file => `==> ${file.path.slice(file.path.indexOf("/") + 1)} <==\n\n${read(file.path)}`).join("\n\n");
}

/**
 * The linked components of every target as noli-mobile's licence manifest:
 * one `native` entry per component, with its notice text stored once per
 * distinct text. A component recorded differently by two targets fails.
 */
export function licenceManifest(targets: Component[][], read: (path: string) => string): LicenceManifest {
  const components = new Map<string, Component>();
  for (const list of targets) {
    for (const component of list) {
      const key = `${component.name}@${component.version}`;
      const seen = components.get(key);
      if (seen && JSON.stringify(seen) !== JSON.stringify(component)) fail(`${key} has different notices on different targets`);
      if (!component.license) fail(`${key} declares no licence`);
      if (component.files.length === 0) fail(`${key} has no notice files`);
      components.set(key, component);
    }
  }
  const texts: Record<string, string> = {};
  const entries = [...components.values()].sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version)).map(component => {
    const text = noticeText(component, read);
    const textId = sha256(new TextEncoder().encode(text));
    texts[textId] = text;
    return { kind: "native" as const, name: component.name, version: component.version, license: component.license, source: component.repository, textId };
  });
  return { schemaVersion: 1, entries, texts: Object.fromEntries(Object.entries(texts).sort(([a], [b]) => a.localeCompare(b))) };
}

/** A valid SPDX licence expression (ids, `WITH`, `AND`, `OR`, parentheses); Cargo also allows legacy `A/B`. */
export function spdxExpression(expression: string): boolean {
  const tokens = expression.replace(/[()]/g, " $& ").trim().split(/\s+/);
  let depth = 0;
  let operand = true;
  for (const token of tokens) {
    if (token === "(") { if (!operand) return false; depth++; }
    else if (token === ")") { if (operand || --depth < 0) return false; }
    else if (token === "AND" || token === "OR" || token === "WITH") { if (operand) return false; operand = true; }
    else if (/^[A-Za-z0-9.+-]+$/.test(token)) { if (!operand) return false; operand = false; }
    else return false;
  }
  return depth === 0 && !operand;
}

/** An SPDX 2.3 SBOM of one target's library: the facade, every linked component and its notice files. */
export function spdxDocument(options: {
  target: string; version: string; commit: string; created: string; rust: string;
  library: { path: string; sha256: string; sha1: string }; components: Component[]; read: (path: string) => string;
}): unknown {
  const id = (kind: string, value: string) => `SPDXRef-${kind}-${sha256(new TextEncoder().encode(value)).slice(0, 32)}`;
  const facadeId = "SPDXRef-noli-client-mobile";
  const libraryId = id("File", options.library.path);
  const packages: unknown[] = [];
  const files: unknown[] = [{
    SPDXID: libraryId, fileName: `./${options.library.path}`,
    checksums: [{ algorithm: "SHA256", checksumValue: options.library.sha256 }, { algorithm: "SHA1", checksumValue: options.library.sha1 }],
    licenseConcluded: "NOASSERTION", licenseInfoInFiles: ["NOASSERTION"], copyrightText: "NOASSERTION",
  }];
  const extracted = new Map<string, string>();
  const relationships: unknown[] = [
    { spdxElementId: "SPDXRef-DOCUMENT", relationshipType: "DESCRIBES", relatedSpdxElement: facadeId },
    { spdxElementId: facadeId, relationshipType: "CONTAINS", relatedSpdxElement: libraryId },
  ];
  packages.push({
    SPDXID: facadeId, name: PACKAGE, versionInfo: options.version, downloadLocation: "NOASSERTION",
    // Its one file is the library; the verification code is SHA-1 over the sorted file SHA-1s.
    filesAnalyzed: true, packageVerificationCode: { packageVerificationCodeValue: sha1(options.library.sha1) },
    licenseConcluded: "NOASSERTION", licenseInfoFromFiles: ["NOASSERTION"], licenseDeclared: "MIT", copyrightText: "NOASSERTION",
    sourceInfo: `Source commit ${options.commit}; target ${options.target}; Rust ${options.rust}`,
    checksums: [{ algorithm: "SHA256", checksumValue: options.library.sha256 }],
  });
  for (const component of [...options.components].sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version))) {
    if (component.name === PACKAGE) continue;
    const key = `${component.name}@${component.version}`;
    const packageId = id("Package", key);
    const registry = !component.workspace && component.name !== "rust-std";
    packages.push({
      SPDXID: packageId, name: component.name, versionInfo: component.version,
      downloadLocation: registry ? `https://crates.io/api/v1/crates/${component.name}/${component.version}/download` : "NOASSERTION",
      filesAnalyzed: false, licenseConcluded: "NOASSERTION",
      licenseDeclared: spdxExpression(component.license) ? component.license : "NOASSERTION",
      copyrightText: "NOASSERTION",
      ...(component.repository ? { homepage: component.repository } : {}),
      comment: [
        `Declared licence: ${component.license}.`, component.workspace ? "Workspace crate of this repository." : "",
        component.override ? `Notice from a reviewed override: ${component.override}` : "", component.note ?? "",
      ].filter(Boolean).join(" "),
    });
    relationships.push({ spdxElementId: facadeId, relationshipType: "DEPENDS_ON", relatedSpdxElement: packageId });
    for (const file of component.files) {
      const fileId = id("File", `notices/${file.path}`);
      const text = options.read(file.path);
      const licenseRef = `LicenseRef-${sha256(new TextEncoder().encode(text)).slice(0, 32)}`;
      const extractable = !file.path.endsWith(".html");
      if (extractable) extracted.set(licenseRef, text);
      files.push({
        SPDXID: fileId, fileName: `./notices/${file.path}`,
        checksums: [{ algorithm: "SHA256", checksumValue: file.sha256 }, { algorithm: "SHA1", checksumValue: sha1(text) }],
        licenseConcluded: "NOASSERTION", licenseInfoInFiles: [extractable ? licenseRef : "NOASSERTION"], copyrightText: "NOASSERTION",
      });
      // The notice ships in noli-client-mobile-notices.zip, not inside the component's package.
      relationships.push({ spdxElementId: fileId, relationshipType: "OTHER", relatedSpdxElement: packageId, comment: "Licence notice of this component, distributed in noli-client-mobile-notices.zip." });
    }
  }
  const digest = sha256(new TextEncoder().encode(JSON.stringify({ library: options.library, components: options.components })));
  return {
    spdxVersion: "SPDX-2.3", dataLicense: "CC0-1.0", SPDXID: "SPDXRef-DOCUMENT", name: `${PACKAGE}-${options.version}-${options.target}`,
    documentNamespace: `https://spdx.org/spdxdocs/${PACKAGE}-${options.commit}-${options.target}-${digest}`,
    creationInfo: { creators: ["Tool: noli-client-mobile-release.ts"], created: options.created },
    packages, files, relationships,
    hasExtractedLicensingInfos: [...extracted].sort(([a], [b]) => a.localeCompare(b))
      .map(([licenseId, extractedText]) => ({ licenseId, extractedText, name: "Distributed notice text (unclassified)" })),
  };
}

/** `<sha256> <path>` lines written by zip_dir. */
function contents(path: string): { path: string; sha256: string }[] {
  return readFileSync(path, "utf8").trim().split("\n").filter(Boolean).map(line => {
    const match = /^([0-9a-f]{64}) (.+)$/.exec(line);
    if (!match) fail(`malformed contents line in ${path}: ${line}`);
    return { path: match[2]!, sha256: match[1]! };
  });
}

function git(...args: string[]): string {
  const result = Bun.spawnSync(["git", ...args], { cwd: repo });
  if (result.exitCode !== 0) fail(`git ${args.join(" ")} failed`);
  return result.stdout.toString().trim();
}

export function versionFor(tag: string | null, commit: string): string {
  if (tag) {
    const match = TAG.exec(tag);
    if (!match) fail(`tag ${tag} is not client-mobile-v<semver>`);
    return match[1]!;
  }
  return `0.0.0-dev.${commit.slice(0, 12)}`;
}

/** Assembles the release directory from the build outputs in `from`. */
export function packageRelease(options: {
  from: string; out: string; version: string; tag: string | null; commit: string; created?: string; abi?: number; uniffi?: string;
}): Provenance {
  const abi = options.abi ?? declaredAbi();
  const uniffi = options.uniffi ?? lockedUniffi();
  const builds = ["ios", "android"].map(platform => {
    const path = join(options.from, platform, "build.json");
    if (!existsSync(path)) fail(`missing ${path}; run build-${platform}.sh first`);
    return JSON.parse(readFileSync(path, "utf8")) as BuildInfo;
  });
  const rust = checkBuilds(builds, { commit: options.commit, abi, uniffi });
  const notices = Object.fromEntries(Object.entries(TARGETS).map(([target, { platform }]) => {
    const dir = join(options.from, platform, `notices-${target}`);
    if (!existsSync(join(dir, "crates.json"))) fail(`missing ${dir}/crates.json; run build-${platform}.sh first`);
    const components = JSON.parse(readFileSync(join(dir, "crates.json"), "utf8")) as Component[];
    const read = (path: string) => {
      const bytes = readFileSync(join(dir, path));
      const recorded = components.flatMap(component => component.files).find(file => file.path === path);
      if (!recorded || sha256(bytes) !== recorded.sha256) fail(`${target} notice ${path} does not match crates.json`);
      return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    };
    return [target, { components, read }];
  }));

  rmSync(options.out, { recursive: true, force: true });
  mkdirSync(options.out, { recursive: true });
  const files: PublishedFile[] = [];
  const archived: Provenance["contents"] = {};
  const record = (name: string) => {
    const bytes = readFileSync(join(options.out, name));
    files.push({ name, size: bytes.length, sha256: sha256(bytes) });
  };
  for (const name of ARCHIVES) {
    const source = join(options.from, ARCHIVE_INPUTS[name], name);
    if (!existsSync(source) || !existsSync(`${source}.contents`)) fail(`missing ${source} or its .contents`);
    copyFileSync(source, join(options.out, name));
    archived[name] = contents(`${source}.contents`);
    record(name);
  }
  const targets = Object.values(notices);
  const anyRead = (path: string) => {
    const owner = targets.find(({ components }) => components.some(component => component.files.some(file => file.path === path)));
    if (!owner) fail(`no target records notice ${path}`);
    return owner.read(path);
  };
  writeFileSync(join(options.out, "licenses.json"), `${JSON.stringify(licenceManifest(targets.map(t => t.components), anyRead), null, 2)}\n`);
  record("licenses.json");
  // Every notice of every target must be in the published notices archive, unchanged.
  const archivedNotices = new Map(archived["noli-client-mobile-notices.zip"]!.map(entry => [entry.path, entry.sha256]));
  for (const { components } of targets) {
    for (const file of components.flatMap(component => component.files)) {
      if (archivedNotices.get(file.path) !== file.sha256) fail(`notices archive lacks ${file.path} as recorded`);
    }
  }
  const created = options.created ?? new Date(Number(git("log", "-1", "--format=%ct", options.commit)) * 1000).toISOString().replace(/\.\d{3}Z$/, "Z");
  for (const [target, { archive, library }] of Object.entries(TARGETS)) {
    const entry = archived[archive]!.find(item => item.path === library);
    if (!entry) fail(`${archive} has no ${library}`);
    const sha1Line = readFileSync(join(options.from, ARCHIVE_INPUTS[archive], `${archive}.sha1`), "utf8").split("\n").find(line => line.endsWith(` ${library}`));
    if (!sha1Line || !/^[0-9a-f]{40} /.test(sha1Line)) fail(`${archive}.sha1 has no ${library}`);
    const document = spdxDocument({
      target, version: options.version, commit: options.commit, created, rust, library: { ...entry, sha1: sha1Line.slice(0, 40) },
      components: notices[target]!.components, read: notices[target]!.read,
    });
    writeFileSync(join(options.out, sbomName(target)), `${JSON.stringify(document, null, 2)}\n`);
    record(sbomName(target));
  }

  const provenance: Provenance = {
    package: PACKAGE,
    version: options.version,
    tag: options.tag,
    source: {
      project: process.env.GITHUB_REPOSITORY ?? null,
      commit: options.commit,
      pipeline: runUrl(),
      job: runUrl(),
    },
    mobile_c_abi: abi,
    uniffi,
    rust,
    builds,
    bindings: { swift_module: "NoliClientMobile", kotlin_package: "codes.noli.mobile.client" },
    files,
    contents: archived,
  };
  writeFileSync(join(options.out, "provenance.json"), `${JSON.stringify(provenance, null, 2)}\n`);
  return provenance;
}

/** Fails unless every file in `dir` still has the size and SHA-256 provenance.json records. */
export function readVerifiedRelease(dir: string): { provenance: Provenance; bytes: Map<string, Uint8Array> } {
  const provenance = JSON.parse(readFileSync(join(dir, "provenance.json"), "utf8")) as Provenance;
  const bytes = new Map<string, Uint8Array>();
  const expected = [...RELEASE_FILES].sort();
  const names = provenance.files.map(file => file.name).sort();
  if (JSON.stringify(names) !== JSON.stringify(expected)) fail(`provenance lists ${names.join(", ")}, expected ${expected.join(", ")}`);
  for (const file of provenance.files) {
    const data = new Uint8Array(readFileSync(join(dir, file.name)));
    if (data.length !== file.size || sha256(data) !== file.sha256) fail(`${file.name} does not match provenance.json`);
    bytes.set(file.name, data);
  }
  bytes.set("provenance.json", new Uint8Array(readFileSync(join(dir, "provenance.json"))));
  return { provenance, bytes };
}

const isRedirect = (status: number) => status >= 300 && status < 400;

/** An authenticated API call that refuses to follow a redirect. */
async function authenticated(url: string, init: RequestInit & { headers: Record<string, string> }): Promise<Response> {
  const response = await fetch(url, { ...init, redirect: "manual" });
  if (isRedirect(response.status)) {
    await response.body?.cancel();
    fail(`${init.method ?? "GET"} ${url} was redirected (${response.status}); refusing to follow an authenticated request`);
  }
  return response;
}

/** A GET whose redirects (object storage) are followed without credentials. */
async function download(url: string, headers: Record<string, string>): Promise<Response> {
  let current = new URL(url);
  let response = await fetch(current, { headers, redirect: "manual" });
  for (let hops = 0; isRedirect(response.status); hops++) {
    const location = response.headers.get("location");
    await response.body?.cancel();
    if (!location || hops === 5) fail(`downloading ${url} was redirected without a usable location`);
    current = new URL(location, current);
    if (!/^https?:$/.test(current.protocol) || current.username || current.password) fail(`unsafe download redirect`);
    response = await fetch(current, { redirect: "manual" });
  }
  return response;
}

type Release = { id: number; upload_url: string; draft: boolean };
type Asset = { id: number; name: string };

function releaseData(value: unknown): Release {
  if (!value || typeof value !== "object" || !("id" in value) || typeof value.id !== "number" || !Number.isSafeInteger(value.id) || value.id < 1
    || !("upload_url" in value) || typeof value.upload_url !== "string" || !("draft" in value) || typeof value.draft !== "boolean") fail("invalid GitHub release response");
  return { id: value.id, upload_url: value.upload_url, draft: value.draft };
}

function assetData(value: unknown): Asset {
  if (!value || typeof value !== "object" || !("id" in value) || typeof value.id !== "number" || !Number.isSafeInteger(value.id) || value.id < 1
    || !("name" in value) || typeof value.name !== "string") fail("invalid GitHub asset response");
  return { id: value.id, name: value.name };
}

/** Uploads or resumes byte-identical assets, verifies them, then publishes. */
export async function publishRelease(options: { api: string; repository: string; tag: string; dir: string; headers: Record<string, string> }): Promise<Provenance> {
  const version = versionFor(options.tag, "");
  const { provenance, bytes } = readVerifiedRelease(options.dir);
  if (provenance.version !== version || provenance.tag !== options.tag) fail(`release directory is for ${provenance.tag ?? provenance.version}, not ${options.tag}`);
  const names = [...provenance.files.map(file => file.name), "provenance.json"];
  const api = new URL(options.api);
  if (api.username || api.password) fail("API URL must not contain credentials");
  if (!/^[\w.-]+\/[\w.-]+$/.test(options.repository)) fail("invalid GITHUB_REPOSITORY");
  const base = `${options.api.replace(/\/$/, "")}/repos/${options.repository}/releases`;
  const headers = { ...options.headers, accept: "application/vnd.github+json", "X-GitHub-Api-Version": "2022-11-28" };
  const description = [
    `noli-client-mobile ${version} native artifacts (noli#24), built from ${provenance.source.commit}.`,
    "",
    `- Requires Mesh Core \`mobile_c_abi\` ${provenance.mobile_c_abi}; UniFFI ${provenance.uniffi}; Rust ${provenance.rust}.`,
    `- provenance.json SHA-256: \`${sha256(bytes.get("provenance.json")!)}\``,
    ...provenance.files.map(file => `- ${file.name}: \`${file.sha256}\``),
  ].join("\n");
  const metadata = { tag_name: options.tag, name: `noli-client-mobile ${version}`, body: description, make_latest: "false" };
  const lookup = await authenticated(`${base}/tags/${encodeURIComponent(options.tag)}`, { headers });
  let release: Release;
  const assets = new Map<string, Asset>();
  const verify = async (asset: Asset) => {
    const response = await download(`${base}/assets/${asset.id}`, { ...headers, accept: "application/octet-stream" });
    if (response.status !== 200) fail(`downloading ${asset.name} answered ${response.status}`);
    if (sha256(new Uint8Array(await response.arrayBuffer())) !== sha256(bytes.get(asset.name)!)) fail(`release serves different bytes for ${asset.name}`);
  };
  if (lookup.status === 200) {
    release = releaseData(await lookup.json());
    for (let page = 1; ; page++) {
      if (page > 1000) fail("asset listing did not end");
      const response = await authenticated(`${base}/${release.id}/assets?per_page=100&page=${page}`, { headers });
      if (response.status !== 200) fail(`listing release assets answered ${response.status}`);
      const listed: unknown = await response.json();
      if (!Array.isArray(listed)) fail("release asset listing is not an array");
      for (const entry of listed) {
        const asset = assetData(entry);
        if (!bytes.has(asset.name) || assets.has(asset.name)) fail(`existing release has unexpected or duplicate asset ${asset.name}`);
        await verify(asset);
        assets.set(asset.name, asset);
      }
      if (listed.length < 100) break;
    }
  } else if (lookup.status === 404) {
    await lookup.body?.cancel();
    const response = await authenticated(base, {
      method: "POST", headers: { ...headers, "content-type": "application/json" },
      body: JSON.stringify({ ...metadata, draft: true }),
    });
    if (response.status !== 201) fail(`creating draft release answered ${response.status}: ${await response.text()}`);
    release = releaseData(await response.json());
  } else fail(`looking up release answered ${lookup.status}`);
  if (!release.draft && assets.size < names.length) {
    const response = await authenticated(`${base}/${release.id}`, {
      method: "PATCH", headers: { ...headers, "content-type": "application/json" },
      body: JSON.stringify({ ...metadata, draft: true }),
    });
    if (response.status !== 200) fail(`resuming draft release answered ${response.status}: ${await response.text()}`);
    await response.body?.cancel();
  }
  const upload = new URL(release.upload_url.replace(/\{.*$/, ""));
  if (upload.username || upload.password || !(upload.origin === api.origin || (api.origin === "https://api.github.com" && upload.origin === "https://uploads.github.com"))) fail("untrusted release upload URL");
  for (const name of names) {
    if (assets.has(name)) continue;
    upload.search = new URLSearchParams({ name }).toString();
    const response = await authenticated(upload.href, {
      method: "POST", headers: { ...headers, "content-type": "application/octet-stream" }, body: bytes.get(name)!,
    });
    if (response.status !== 201) fail(`uploading ${name} answered ${response.status}: ${await response.text()}`);
    const asset = assetData(await response.json());
    if (asset.name !== name) fail(`upload returned unexpected asset ${asset.name}`);
    assets.set(name, asset);
  }
  for (const name of names) await verify(assets.get(name)!);
  const published = await authenticated(`${base}/${release.id}`, {
    method: "PATCH", headers: { ...headers, "content-type": "application/json" },
    body: JSON.stringify({ ...metadata, draft: false }),
  });
  if (published.status !== 200) fail(`publishing release answered ${published.status}: ${await published.text()}`);
  await published.body?.cancel();
  return provenance;
}

function runUrl(): string | null {
  const { GITHUB_SERVER_URL: server, GITHUB_REPOSITORY: repository, GITHUB_RUN_ID: run } = process.env;
  return server && repository && run ? `${server}/${repository}/actions/runs/${run}` : null;
}

function env(name: string): string {
  const value = process.env[name];
  if (!value) fail(`${name} is not set`);
  return value;
}

if (import.meta.main) {
  const [command, ...args] = process.argv.slice(2);
  const from = join(repo, "dist/client-mobile");
  const out = join(from, "release");
  if (command === "package") {
    const commit = process.env.GITHUB_SHA ?? git("rev-parse", "HEAD");
    const tag = process.env.GITHUB_REF_TYPE === "tag" ? env("GITHUB_REF_NAME") : null;
    const flag = args.indexOf("--version");
    const version = flag >= 0 ? args[flag + 1]! : versionFor(tag, commit);
    const provenance = packageRelease({ from, out, version, tag, commit });
    for (const file of provenance.files) console.log(`release: ${file.sha256}  ${file.size}  ${file.name}`);
    console.log(`release: packaged ${PACKAGE} ${version} (mobile_c_abi ${provenance.mobile_c_abi}, UniFFI ${provenance.uniffi}, Rust ${provenance.rust}) in ${out}`);
  } else if (command === "publish") {
    if (env("GITHUB_REF_TYPE") !== "tag") fail("publish requires a tag ref");
    const tag = env("GITHUB_REF_NAME");
    const provenance = await publishRelease({
      api: env("GITHUB_API_URL"), repository: env("GITHUB_REPOSITORY"), tag, dir: out, headers: { Authorization: `Bearer ${env("GITHUB_TOKEN")}` },
    });
    console.log(`release: published and verified ${PACKAGE} ${provenance.version} (${provenance.files.length + 1} files) and created release ${tag}`);
  } else {
    console.error("usage: release.ts package [--version <v>] | publish");
    process.exit(2);
  }
}
