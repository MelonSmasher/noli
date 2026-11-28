// Behaviour of release.ts against a local GitHub Releases API and object storage.
// Run: bun test crates/noli-client-mobile/scripts
import { afterAll, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  ARCHIVES, type BuildInfo, type Component, type LicenceManifest, RELEASE_FILES, TAG, TARGETS, checkBuilds, declaredAbi,
  licenceManifest, lockedUniffi, packageRelease, publishRelease, readVerifiedRelease, sha256, spdxExpression, versionFor,
} from "./release";

const COMMIT = "a".repeat(40);
const TOKEN = "github-token-secret";

function build(platform: string, overrides: Partial<BuildInfo> = {}): BuildInfo {
  return {
    platform, commit: COMMIT, rustc: "rustc 1.98.1 (48a229cea 2026-09-01)\nbinary: rustc\nrelease: 1.98.1\n",
    cargo: "cargo 1.98.1", uniffi: "0.32.2", profile: "mobile-release", mobile_c_abi: 2, ...overrides,
  };
}

/** Notice files of the fixture components, by `name@version/file`. */
const NOTICES: Record<string, string> = {
  "noli-client@0.1.0/LICENSE": "MIT License\n\nCopyright (c) 2026 Alex Markessinis\n",
  "bytes@1.12.1/LICENSE": "Copyright (c) 2018 Carl Lerche\n\nPermission is hereby granted, free of charge, ...\n",
  "uniffi@0.32.2/uniffi-rs-v0.32.2-LICENSE": "Mozilla Public License Version 2.0\n",
  "uniffi@0.32.2/SOURCE.txt": "Source Code Form: https://crates.io/crates/uniffi/0.32.2\n",
  "rust-std@1.98.1/COPYRIGHT-library.html": "<html><body>Copyright notices for The Rust Standard Library</body></html>\n",
  "rust-std@1.98.1/COPYRIGHT-library.txt": "Copyright notices for The Rust Standard Library\n",
};
const files = (key: string) => Object.keys(NOTICES).filter(path => path.startsWith(`${key}/`)).sort()
  .map(path => ({ path, sha256: sha256(new TextEncoder().encode(NOTICES[path]!)) }));
/** crates.json as scripts/notices.py writes it. */
const COMPONENTS: Component[] = [
  { name: "bytes", version: "1.12.1", license: "MIT", repository: "https://github.com/tokio-rs/bytes", workspace: false, files: files("bytes@1.12.1") },
  { name: "noli-client", version: "0.1.0", license: "MIT", repository: "https://github.com/MelonSmasher/noli", workspace: true, files: files("noli-client@0.1.0") },
  { name: "rust-std", version: "1.98.1", license: "Apache-2.0 OR MIT", repository: "https://github.com/rust-lang/rust", workspace: false, files: files("rust-std@1.98.1"), note: "std" },
  { name: "uniffi", version: "0.32.2", license: "MPL-2.0", repository: "https://github.com/mozilla/uniffi-rs", workspace: false, files: files("uniffi@0.32.2"), override: "reviewed" },
];
const readNotice = (path: string) => NOTICES[path]!;

describe("versions and declared inputs", () => {
  test("only client-mobile-v<semver> tags release, and other pipelines get a dev version", () => {
    expect(versionFor("client-mobile-v0.1.0", COMMIT)).toBe("0.1.0");
    expect(versionFor("client-mobile-v1.2.3-rc.1", COMMIT)).toBe("1.2.3-rc.1");
    for (const tag of ["packages-v0.1.0", "client-mobile-v0.1", "client-mobile-v0.1.0+build", "client-mobile-0.1.0"]) {
      expect(TAG.test(tag)).toBe(false);
      expect(() => versionFor(tag, COMMIT)).toThrow("is not client-mobile-v<semver>");
    }
    expect(versionFor(null, COMMIT)).toBe("0.0.0-dev.aaaaaaaaaaaa");
  });

  test("the ABI comes from MOBILE_C_ABI and must be one positive decimal", () => {
    expect(declaredAbi()).toBe(Number(readFileSync(join(import.meta.dir, "../MOBILE_C_ABI"), "utf8")));
    const dir = mkdtempSync(join(tmpdir(), "abi-"));
    for (const bad of ["0\n", "2\n3\n", "two\n", ""]) {
      writeFileSync(join(dir, "MOBILE_C_ABI"), bad);
      expect(() => declaredAbi(dir)).toThrow("MOBILE_C_ABI");
    }
    rmSync(dir, { recursive: true });
  });

  test("the locked UniFFI version is read from Cargo.lock", () => {
    expect(lockedUniffi()).toMatch(/^\d+\.\d+\.\d+$/);
    expect(lockedUniffi('[[package]]\nname = "uniffi"\nversion = "9.8.7"\n')).toBe("9.8.7");
    expect(() => lockedUniffi('[[package]]\nname = "uniffi_core"\nversion = "1.0.0"\n')).toThrow("no uniffi");
  });

  test("builds from another commit, ABI, UniFFI, profile or Rust release are refused", () => {
    const expected = { commit: COMMIT, created: CREATED, abi: 2, uniffi: "0.32.2" };
    expect(checkBuilds([build("ios"), build("android")], expected)).toBe("1.98.1");
    expect(() => checkBuilds([build("ios"), build("android", { commit: "b".repeat(40) })], expected)).toThrow("android was built from");
    expect(() => checkBuilds([build("ios", { mobile_c_abi: 1 }), build("android")], expected)).toThrow("mobile_c_abi 1");
    expect(() => checkBuilds([build("ios"), build("android", { uniffi: "0.31.0" })], expected)).toThrow("UniFFI 0.31.0");
    expect(() => checkBuilds([build("ios", { profile: "release" })], expected)).toThrow("profile release");
    expect(() => checkBuilds([build("ios"), build("android", { rustc: "release: 1.99.0\n" })], expected)).toThrow("different Rust releases");
  });
});

describe("licences and SBOMs", () => {
  test("the licence manifest has one native entry per component with its full notice text", () => {
    const manifest: LicenceManifest = licenceManifest([COMPONENTS, COMPONENTS.slice(0, 2)], readNotice);
    expect(manifest.schemaVersion).toBe(1);
    expect(manifest.entries.map(entry => `${entry.kind} ${entry.name} ${entry.version} ${entry.license}`)).toEqual([
      "native bytes 1.12.1 MIT", "native noli-client 0.1.0 MIT", "native rust-std 1.98.1 Apache-2.0 OR MIT", "native uniffi 0.32.2 MPL-2.0",
    ]);
    const text = (name: string) => manifest.texts[manifest.entries.find(entry => entry.name === name)!.textId]!;
    // The copyright and permission notice the MIT licence requires travels with the artifact.
    expect(text("bytes")).toBe(NOTICES["bytes@1.12.1/LICENSE"]!);
    // Several files are kept, each under its name; the stdlib's HTML original yields to its text rendering.
    expect(text("uniffi")).toBe("==> SOURCE.txt <==\n\nSource Code Form: https://crates.io/crates/uniffi/0.32.2\n\n\n==> uniffi-rs-v0.32.2-LICENSE <==\n\nMozilla Public License Version 2.0\n");
    expect(text("rust-std")).toBe(NOTICES["rust-std@1.98.1/COPYRIGHT-library.txt"]!);
    for (const [id, body] of Object.entries(manifest.texts)) expect(sha256(new TextEncoder().encode(body))).toBe(id);
  });

  test("a component without notices, or recorded differently by two targets, fails", () => {
    expect(() => licenceManifest([[{ ...COMPONENTS[0]!, files: [] }]], readNotice)).toThrow("bytes@1.12.1 has no notice files");
    expect(() => licenceManifest([COMPONENTS, [{ ...COMPONENTS[0]!, license: "Apache-2.0" }]], readNotice)).toThrow("different notices on different targets");
  });

  test("only valid SPDX expressions are declared in SBOMs", () => {
    for (const valid of ["MIT", "MIT OR Apache-2.0", "(MIT OR Apache-2.0) AND Unicode-3.0", "Apache-2.0 WITH LLVM-exception OR MIT"]) expect(spdxExpression(valid)).toBe(true);
    for (const invalid of ["MIT/Apache-2.0", "MIT OR", "(MIT", "AND MIT", ""]) expect(spdxExpression(invalid)).toBe(false);
  });
});

/** Build outputs as the build scripts and package-archives.sh leave them. */
function fakeDist(root: string, ios: BuildInfo = build("ios"), android: BuildInfo = build("android")) {
  const libraries = (platform: string) => Object.values(TARGETS).filter(target => target.platform === platform).map(target => target.library);
  const inputs: Record<string, [string, string[]]> = {
    ios: [ARCHIVES[0], libraries("ios")], android: [ARCHIVES[1], libraries("android")],
    bindings: [ARCHIVES[2], ["swift/NoliClientMobile.swift"]], notices: [ARCHIVES[3], Object.keys(NOTICES).sort()],
  };
  for (const [platform, [archive, members]] of Object.entries(inputs)) {
    mkdirSync(join(root, platform), { recursive: true });
    writeFileSync(join(root, platform, archive), `zip bytes of ${archive}`);
    const hashOf = (member: string) => (member in NOTICES ? sha256(new TextEncoder().encode(NOTICES[member]!)) : sha256(new TextEncoder().encode(member)));
    writeFileSync(join(root, platform, `${archive}.contents`), members.map(member => `${hashOf(member)} ${member}\n`).join(""));
    writeFileSync(join(root, platform, `${archive}.sha1`), members.map(member => `${"1".repeat(40)} ${member}\n`).join(""));
  }
  writeFileSync(join(root, "ios/build.json"), JSON.stringify(ios));
  writeFileSync(join(root, "android/build.json"), JSON.stringify(android));
  for (const [target, { platform }] of Object.entries(TARGETS)) {
    const dir = join(root, platform, `notices-${target}`);
    for (const [path, body] of Object.entries(NOTICES)) {
      mkdirSync(join(dir, path.split("/")[0]!), { recursive: true });
      writeFileSync(join(dir, path), body);
    }
    writeFileSync(join(dir, "crates.json"), JSON.stringify(COMPONENTS));
  }
}

const CREATED = "2026-10-16T05:40:11Z";
describe("packaging", () => {
  let work: string;
  beforeEach(() => {
    work = mkdtempSync(join(tmpdir(), "client-mobile-release-"));
    fakeDist(join(work, "dist"));
  });

  test("provenance records the source, toolchains, ABI and every file's SHA-256", () => {
    const provenance = packageRelease({ from: join(work, "dist"), out: join(work, "out"), version: "0.1.0", tag: "client-mobile-v0.1.0", commit: COMMIT, created: CREATED, abi: 2, uniffi: "0.32.2" });
    expect(provenance.mobile_c_abi).toBe(2);
    expect(provenance.rust).toBe("1.98.1");
    expect(provenance.source.commit).toBe(COMMIT);
    expect(provenance.files.map(file => file.name)).toEqual(RELEASE_FILES);
    expect(RELEASE_FILES).toEqual([...ARCHIVES, "licenses.json", ...Object.keys(TARGETS).map(target => `noli-client-mobile-${target}.spdx.json`)]);
    for (const file of provenance.files) expect(file.sha256).toBe(sha256(readFileSync(join(work, "out", file.name))));
    expect(provenance.contents["noli-client-mobile-notices.zip"]!.map(entry => entry.path)).toEqual(Object.keys(NOTICES).sort());
    expect(JSON.parse(readFileSync(join(work, "out/provenance.json"), "utf8"))).toEqual(provenance);
    expect(readVerifiedRelease(join(work, "out")).bytes.size).toBe(RELEASE_FILES.length + 1);
  });

  test("GitHub repository and Actions run populate the unchanged provenance source fields", () => {
    const keys = ["GITHUB_REPOSITORY", "GITHUB_SERVER_URL", "GITHUB_RUN_ID"] as const;
    const saved = keys.map(key => process.env[key]);
    try {
      process.env.GITHUB_REPOSITORY = "MelonSmasher/noli";
      process.env.GITHUB_SERVER_URL = "https://github.com";
      process.env.GITHUB_RUN_ID = "12345";
      const provenance = packageRelease({ from: join(work, "dist"), out: join(work, "out"), version: "0.1.0", tag: "client-mobile-v0.1.0", commit: COMMIT, created: CREATED, abi: 2, uniffi: "0.32.2" });
      expect(provenance.source).toEqual({ project: "MelonSmasher/noli", commit: COMMIT, pipeline: "https://github.com/MelonSmasher/noli/actions/runs/12345", job: "https://github.com/MelonSmasher/noli/actions/runs/12345" });
    } finally {
      keys.forEach((key, index) => { if (saved[index] === undefined) delete process.env[key]; else process.env[key] = saved[index]; });
    }
  });

  test("each target's SBOM names its library by hash and every component with its notice files", () => {
    packageRelease({ from: join(work, "dist"), out: join(work, "out"), version: "0.1.0", tag: null, commit: COMMIT, created: CREATED, abi: 2, uniffi: "0.32.2" });
    type Sbom = {
      spdxVersion: string; creationInfo: { created: string };
      packages: { SPDXID: string; name: string; versionInfo: string; licenseDeclared: string; checksums?: { checksumValue: string }[]; downloadLocation: string }[];
      files: { SPDXID: string; fileName: string; checksums: { checksumValue: string }[] }[];
      relationships: { spdxElementId: string; relationshipType: string; relatedSpdxElement: string }[];
      hasExtractedLicensingInfos: { extractedText: string }[];
    };
    const sbom = JSON.parse(readFileSync(join(work, "out/noli-client-mobile-aarch64-linux-android.spdx.json"), "utf8")) as Sbom;
    expect(sbom.spdxVersion).toBe("SPDX-2.3");
    expect(sbom.creationInfo.created).toBe(CREATED);
    const facade = sbom.packages.find(item => item.name === "noli-client-mobile")!;
    expect(facade.checksums![0]!.checksumValue).toBe(sha256(new TextEncoder().encode(TARGETS["aarch64-linux-android"]!.library)));
    expect(sbom.packages.map(item => item.name).sort()).toEqual(["bytes", "noli-client", "noli-client-mobile", "rust-std", "uniffi"]);
    expect(sbom.packages.find(item => item.name === "bytes")!.downloadLocation).toBe("https://crates.io/api/v1/crates/bytes/1.12.1/download");
    const depends = sbom.relationships.filter(r => r.spdxElementId === facade.SPDXID && r.relationshipType === "DEPENDS_ON").length;
    expect(depends).toBe(4);
    const bytesLicense = sbom.files.find(file => file.fileName === "./notices/bytes@1.12.1/LICENSE")!;
    expect(bytesLicense.checksums[0]!.checksumValue).toBe(files("bytes@1.12.1")[0]!.sha256);
    expect(sbom.hasExtractedLicensingInfos.map(info => info.extractedText)).toContain(NOTICES["bytes@1.12.1/LICENSE"]!);
    // Re-packaging the same inputs gives the same bytes.
    const first = readFileSync(join(work, "out/noli-client-mobile-aarch64-linux-android.spdx.json"));
    packageRelease({ from: join(work, "dist"), out: join(work, "out"), version: "0.1.0", tag: null, commit: COMMIT, created: CREATED, abi: 2, uniffi: "0.32.2" });
    expect(readFileSync(join(work, "out/noli-client-mobile-aarch64-linux-android.spdx.json"))).toEqual(first);
  });

  test("a notice changed after collection, or missing from the notices archive, is refused", () => {
    writeFileSync(join(work, "dist/android/notices-x86_64-linux-android/bytes@1.12.1/LICENSE"), "changed");
    expect(() => packageRelease({ from: join(work, "dist"), out: join(work, "out"), version: "0.1.0", tag: null, commit: COMMIT, created: CREATED, abi: 2, uniffi: "0.32.2" }))
      .toThrow("bytes@1.12.1/LICENSE does not match crates.json");
    fakeDist(join(work, "dist"));
    const contents = join(work, "dist/notices", `${ARCHIVES[3]}.contents`);
    writeFileSync(contents, readFileSync(contents, "utf8").split("\n").filter(line => !line.includes("bytes@")).join("\n"));
    expect(() => packageRelease({ from: join(work, "dist"), out: join(work, "out"), version: "0.1.0", tag: null, commit: COMMIT, created: CREATED, abi: 2, uniffi: "0.32.2" }))
      .toThrow("notices archive lacks bytes@1.12.1/LICENSE");
  });

  test("a build for another ABI is refused", () => {
    fakeDist(join(work, "dist"), build("ios", { mobile_c_abi: 3 }));
    expect(() => packageRelease({ from: join(work, "dist"), out: join(work, "out"), version: "0.1.0", tag: null, commit: COMMIT, created: CREATED, abi: 2, uniffi: "0.32.2" })).toThrow("mobile_c_abi 3");
  });

  test("a file changed after packaging is refused before upload", () => {
    packageRelease({ from: join(work, "dist"), out: join(work, "out"), version: "0.1.0", tag: null, commit: COMMIT, created: CREATED, abi: 2, uniffi: "0.32.2" });
    writeFileSync(join(work, "out", ARCHIVES[1]), "tampered");
    expect(() => readVerifiedRelease(join(work, "out"))).toThrow(`${ARCHIVES[1]} does not match provenance.json`);
  });
});

/** GitHub Releases and a distinct object-storage origin. */
type ReleaseMetadata = { tag_name: string; name: string; body: string; draft: boolean; make_latest: string };
type Github = {
  files: Map<string, Uint8Array>; uploads: string[]; writes: { method: string; body: ReleaseMetadata }[];
  exists: boolean; draft: boolean; storageSawToken: boolean; urls: string[]; downloads: string[];
  corrupt: string | null; redirectUpload: boolean; untrustedUpload: boolean; invalidResponse: "release" | "asset" | null;
};
let github: Github;
let server: Bun.Server<undefined>;
let storage: Bun.Server<undefined>;
let api: string;
const PREFIX = "/repos/MelonSmasher/noli/releases";
const asset = (name: string) => ({ id: [...github.files.keys()].indexOf(name) + 1, name });

beforeAll(() => {
  storage = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch(request) {
    github.urls.push(request.url);
    if (request.headers.has("Authorization")) github.storageSawToken = true;
    const name = decodeURIComponent(new URL(request.url).pathname.slice(1));
    github.downloads.push(name);
    const bytes = github.files.get(name);
    return bytes ? new Response(github.corrupt === name ? "corrupted" : bytes) : new Response("", { status: 404 });
  } });
  server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: answer });
  api = `http://127.0.0.1:${server.port}`;
});
afterAll(() => { server.stop(true); storage.stop(true); });

async function answer(request: Request): Promise<Response> {
  github.urls.push(request.url);
  const url = new URL(request.url);
  if (request.headers.get("Authorization") !== `Bearer ${TOKEN}`) return new Response("", { status: 401 });
  const release = { id: github.invalidResponse === "release" ? "invalid" : 7, draft: github.draft, upload_url: github.untrustedUpload ? `http://127.0.0.1:${storage.port}/upload` : `${api}/upload{?name,label}` };
  if (url.pathname === `${PREFIX}/tags/client-mobile-v0.1.0`) return github.exists ? Response.json(release) : new Response("", { status: 404 });
  if (url.pathname === `${PREFIX}/7/assets`) {
    const page = Number(url.searchParams.get("page"));
    return Response.json([...github.files.keys()].slice((page - 1) * 100, page * 100).map(asset));
  }
  if (url.pathname.startsWith(`${PREFIX}/assets/`)) {
    const name = [...github.files.keys()][Number(url.pathname.split("/").at(-1)) - 1];
    return name ? new Response("", { status: 302, headers: { location: `http://127.0.0.1:${storage.port}/${encodeURIComponent(name)}` } }) : new Response("", { status: 404 });
  }
  if (url.pathname === PREFIX && request.method === "POST") {
    github.writes.push({ method: "POST", body: await request.json() as ReleaseMetadata });
    github.exists = true;
    return Response.json(release, { status: 201 });
  }
  if (url.pathname === "/upload" && request.method === "POST") {
    if (github.redirectUpload) return new Response("", { status: 307, headers: { location: `http://127.0.0.1:${storage.port}/upload` } });
    const name = url.searchParams.get("name")!;
    github.files.set(name, new Uint8Array(await request.arrayBuffer()));
    github.uploads.push(name);
    return Response.json(github.invalidResponse === "asset" ? { id: "invalid", name } : asset(name), { status: 201 });
  }
  if (url.pathname === `${PREFIX}/7` && request.method === "PATCH") {
    github.writes.push({ method: "PATCH", body: await request.json() as ReleaseMetadata });
    return Response.json(release);
  }
  return new Response("unexpected", { status: 500 });
}

describe("publishing", () => {
  let dir: string;
  beforeEach(() => {
    github = { files: new Map(), uploads: [], writes: [], exists: false, draft: true, storageSawToken: false, urls: [], downloads: [], corrupt: null, redirectUpload: false, untrustedUpload: false, invalidResponse: null };
    const work = mkdtempSync(join(tmpdir(), "client-mobile-publish-"));
    fakeDist(join(work, "dist"));
    dir = join(work, "out");
    packageRelease({ from: join(work, "dist"), out: dir, version: "0.1.0", tag: "client-mobile-v0.1.0", commit: COMMIT, created: CREATED, abi: 2, uniffi: "0.32.2" });
  });
  const publish = (tag = "client-mobile-v0.1.0") => publishRelease({ api, repository: "MelonSmasher/noli", tag, dir, headers: { Authorization: `Bearer ${TOKEN}` } });

  test("uploads every file with provenance last, verifies bytes and publishes without changing latest", async () => {
    await publish();
    expect(github.uploads).toEqual([...RELEASE_FILES, "provenance.json"]);
    expect(github.downloads).toEqual(github.uploads);
    for (const name of github.uploads) expect(sha256(github.files.get(name)!)).toBe(sha256(readFileSync(join(dir, name))));
    expect(github.storageSawToken).toBe(false);
    for (const url of github.urls) {
      expect(url).not.toContain(TOKEN);
      expect(new URL(url).username).toBe("");
      expect(new URL(url).password).toBe("");
    }
    expect(github.writes.map(write => write.method)).toEqual(["POST", "PATCH"]);
    expect(github.writes[0]!.body).toMatchObject({ tag_name: "client-mobile-v0.1.0", draft: true, make_latest: "false" });
    expect(github.writes[1]!.body).toMatchObject({ draft: false, make_latest: "false" });
    expect(github.writes[1]!.body.body).toContain("mobile_c_abi` 2");
    expect(github.writes[1]!.body.body).toContain("UniFFI 0.32.2; Rust 1.98.1");
    for (const name of github.uploads) expect(github.writes[1]!.body.body).toContain(sha256(readFileSync(join(dir, name))));
  });

  test("an existing differing asset is refused before any write", async () => {
    github.exists = true;
    github.files.set(ARCHIVES[0], new Uint8Array([1]));
    await expect(publish()).rejects.toThrow(`serves different bytes for ${ARCHIVES[0]}`);
    expect(github.uploads).toEqual([]);
    expect(github.writes).toEqual([]);
  });

  test("an unexpected existing asset is refused before any write", async () => {
    github.exists = true;
    github.files.set("unexpected-leftover.bin", new Uint8Array([1]));
    await expect(publish()).rejects.toThrow("unexpected or duplicate asset");
    expect(github.uploads).toEqual([]);
    expect(github.writes).toEqual([]);
  });

  test("a partially uploaded identical release is finished without replacing assets", async () => {
    github.exists = true;
    github.files.set(ARCHIVES[0], readFileSync(join(dir, ARCHIVES[0])));
    await publish();
    expect(github.uploads).toEqual([...RELEASE_FILES.slice(1), "provenance.json"]);
    expect(github.writes.map(write => write.method)).toEqual(["PATCH"]);
  });

  test("a published partial release is drafted only after its existing bytes match", async () => {
    github.exists = true;
    github.draft = false;
    github.files.set(ARCHIVES[0], readFileSync(join(dir, ARCHIVES[0])));
    await publish();
    expect(github.writes.map(write => write.body.draft)).toEqual([true, false]);
    expect(github.uploads).toEqual([...RELEASE_FILES.slice(1), "provenance.json"]);
  });

  test("an identical complete release is verified and finished without uploading", async () => {
    github.exists = true;
    for (const name of [...RELEASE_FILES, "provenance.json"]) github.files.set(name, readFileSync(join(dir, name)));
    await publish();
    expect(github.uploads).toEqual([]);
    expect(github.writes.map(write => write.method)).toEqual(["PATCH"]);
    expect(github.downloads).toHaveLength(2 * (RELEASE_FILES.length + 1));
  });

  test("a release serving different bytes remains a draft", async () => {
    github.corrupt = ARCHIVES[0];
    await expect(publish()).rejects.toThrow(`serves different bytes for ${ARCHIVES[0]}`);
    expect(github.writes.map(write => write.method)).toEqual(["POST"]);
  });

  test("a malformed GitHub release response is refused before any write", async () => {
    github.exists = true;
    github.invalidResponse = "release";
    await expect(publish()).rejects.toThrow("invalid GitHub release response");
    expect(github.writes).toEqual([]);
    expect(github.uploads).toEqual([]);
  });

  test("a malformed uploaded asset response prevents publication", async () => {
    github.invalidResponse = "asset";
    await expect(publish()).rejects.toThrow("invalid GitHub asset response");
    expect(github.writes.map(write => write.method)).toEqual(["POST"]);
  });

  test("an authenticated upload is never redirected", async () => {
    github.redirectUpload = true;
    await expect(publish()).rejects.toThrow("refusing to follow an authenticated request");
    expect(github.storageSawToken).toBe(false);
    expect(github.urls.some(url => new URL(url).port === String(storage.port))).toBe(false);
  });

  test("an untrusted upload origin never receives credentials", async () => {
    github.untrustedUpload = true;
    await expect(publish()).rejects.toThrow("untrusted release upload URL");
    expect(github.storageSawToken).toBe(false);
    expect(github.urls.some(url => new URL(url).port === String(storage.port))).toBe(false);
  });

  test("changed local release files are refused before any network access", async () => {
    writeFileSync(join(dir, ARCHIVES[1]), "tampered");
    await expect(publish()).rejects.toThrow(`${ARCHIVES[1]} does not match provenance.json`);
    expect(github.urls).toEqual([]);
  });

  test("a release directory packaged for another tag is refused", async () => {
    await expect(publish("client-mobile-v0.2.0")).rejects.toThrow("not client-mobile-v0.2.0");
    expect(github.urls).toEqual([]);
  });
});
