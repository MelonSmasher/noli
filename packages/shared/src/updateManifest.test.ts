// oxlint-disable effecttsgo/node-builtin-import -- Signs minisign fixtures with node:crypto Ed25519.
import * as NodeCrypto from "node:crypto";

import { describe, expect, it } from "@effect/vitest";

import fixtures from "./updateManifest.fixtures.json" with { type: "json" };
import {
  DEFAULT_FEED_BASES,
  MANIFEST_ASSET,
  MANIFEST_SCHEMA,
  MAX_MANIFEST_BYTES,
  MAX_PAYLOAD_BYTES,
  NIGHTLY_PUBLIC_KEY,
  PRODUCTION_PUBLIC_KEY,
  UPDATE_REPOSITORY,
  UpdateManifestError,
  type UpdateManifestErrorCode,
  type GithubRelease,
  type UpdateManifest,
  type UpdateTarget,
  checkManifestBinding,
  checkPackage,
  checkPublicKey,
  compareVersions,
  createPayloadVerifier,
  currentUpdateTarget,
  evaluateRelease,
  feedUrls,
  parseGithubRelease,
  parseGithubReleases,
  parseManifest,
  parseRfc3339Ms,
  pickNightlyRelease,
  selectPayload,
  serializeManifest,
  targetAssetName,
  targetAssetVersion,
  updateChannelOf,
  verifyPayload,
} from "./updateManifest.ts";

const TARGET: UpdateTarget = "linux-x86_64-appimage";
const DATE = "2026-01-01T00:00:00Z";
const official = feedUrls(DEFAULT_FEED_BASES);

function expectCode(run: () => unknown, code: UpdateManifestErrorCode): UpdateManifestError {
  try {
    run();
  } catch (error) {
    expect(error).toBeInstanceOf(UpdateManifestError);
    expect((error as UpdateManifestError).code).toBe(code);
    return error as UpdateManifestError;
  }
  throw new Error(`expected ${code}`);
}

function github(overrides: Partial<GithubRelease> = {}): GithubRelease {
  return {
    tagName: "v2.0.0",
    draft: false,
    prerelease: false,
    htmlUrl: official.releasePage("v2.0.0"),
    publishedAt: DATE,
    assets: [],
    ...overrides,
  };
}

const sha256Hex = (bytes: Uint8Array | string) =>
  NodeCrypto.createHash("sha256").update(bytes).digest("hex");
const wrap = (text: string) => Buffer.from(text).toString("base64");
const unwrap = (wrapped: string) => Buffer.from(wrapped, "base64").toString("utf8");

// A minimal minisign signer, matching what Tauri's signer and `minisign::sign` emit.
interface Keys {
  readonly privateKey: NodeCrypto.KeyObject;
  readonly keyId: Buffer;
  readonly wrapped: string;
}

function generateKeys(): Keys {
  const { privateKey, publicKey } = NodeCrypto.generateKeyPairSync("ed25519");
  const keyId = NodeCrypto.randomBytes(8);
  const raw = Buffer.from(publicKey.export({ format: "jwk" }).x!, "base64url");
  const label = Buffer.from(keyId).reverse().toString("hex").toUpperCase();
  const wrapped = wrap(
    `untrusted comment: minisign public key: ${label}\n${Buffer.concat([Buffer.from("Ed"), keyId, raw]).toString("base64")}\n`,
  );
  return { privateKey, keyId, wrapped };
}

function signComment(keys: Keys, bytes: Uint8Array, comment: string, legacy = false): string {
  // OpenSSL's BLAKE2b-512 here cross-checks the module's own implementation.
  const message = legacy ? bytes : NodeCrypto.createHash("blake2b512").update(bytes).digest();
  const signature = NodeCrypto.sign(null, message, keys.privateKey);
  const global = NodeCrypto.sign(
    null,
    Buffer.concat([signature, Buffer.from(comment)]),
    keys.privateKey,
  );
  const algorithm = Buffer.from(legacy ? "Ed" : "ED");
  return wrap(
    `untrusted comment: signature from tauri secret key\n${Buffer.concat([algorithm, keys.keyId, signature]).toString("base64")}\ntrusted comment: ${comment}\n${global.toString("base64")}\n`,
  );
}

const signPayload = (keys: Keys, bytes: Uint8Array, file: string, version: string) =>
  signComment(keys, bytes, `timestamp:1700000000\tfile:${file}\tversion:${version}`);

describe("release discovery", () => {
  it("requires a canonical stable tag and release page", () => {
    expectCode(() => evaluateRelease(github({ draft: true }), "1.0.0"), "draft");
    expectCode(() => evaluateRelease(github({ prerelease: true }), "1.0.0"), "prerelease");
    for (const tag of ["2.0.0", "vv2.0.0", "v02.0.0", "v2.0", "v2.0.0-rc.1", "v2.0.0+ci"]) {
      const release = github({ tagName: tag, htmlUrl: official.releasePage(tag) });
      expectCode(() => evaluateRelease(release, "1.0.0"), "invalid_tag");
    }
    const foreign = github({ htmlUrl: "https://example.test/releases/tag/v2.0.0" });
    expectCode(() => evaluateRelease(foreign, "1.0.0"), "release_url");
  });

  it("never downgrades and offers a release without a manifest as a link", () => {
    // Being most recently published is no indication of version precedence.
    const release = github({ publishedAt: "2035-01-01T00:00:00Z" });
    for (const current of ["2.0.0", "3.0.0", "2.0.0+local"]) {
      expect(evaluateRelease(release, current)).toBeNull();
    }
    expect(evaluateRelease(release, "1.0.0")).toEqual({
      tag: "v2.0.0",
      version: "2.0.0",
      releaseUrl: official.releasePage("v2.0.0"),
      publishedMs: Date.UTC(2035, 0, 1),
      manifestUrl: null,
    });
  });

  it("keeps qualification base paths and requires the manifest asset URL", () => {
    const bases = { api: "http://127.0.0.1:1234/api/", web: "http://127.0.0.1:1234/web" };
    const urls = feedUrls(bases);
    expect(urls.latestRelease).toBe(
      "http://127.0.0.1:1234/api/repos/MelonSmasher/noli/releases/latest",
    );
    const url = urls.asset("v2.0.0", MANIFEST_ASSET);
    const asset = { name: MANIFEST_ASSET, size: 42, state: "uploaded", browserDownloadUrl: url };
    const release = github({ htmlUrl: urls.releasePage("v2.0.0"), assets: [asset] });
    expect(evaluateRelease(release, "1.0.0", bases)?.manifestUrl).toBe(url);
    const oversized = { ...release, assets: [{ ...asset, size: MAX_MANIFEST_BYTES + 1 }] };
    expectCode(() => evaluateRelease(oversized, "1.0.0", bases), "manifest_too_large");
  });

  it("compares versions by semver precedence", () => {
    expect(compareVersions("2.0.0", "2.0.0+local")).toBe(0);
    expect(compareVersions("1.0.0-rc.1", "1.0.0")).toBeLessThan(0);
    expect(compareVersions("1.0.0-2", "1.0.0-10")).toBeLessThan(0);
    expect(compareVersions("1.0.0-alpha", "1.0.0-alpha.1")).toBeLessThan(0);
    expect(compareVersions("1.0.0-beta", "1.0.0-1")).toBeGreaterThan(0);
    expectCode(() => compareVersions("1.0", "1.0.0"), "invalid_version");
  });

  it("reads RFC3339 dates as the time crate does", () => {
    expect(parseRfc3339Ms(DATE)).toBe(Date.UTC(2026, 0, 1));
    expect(parseRfc3339Ms("2026-01-01 01:30:00.5+01:30")).toBe(Date.UTC(2026, 0, 1) + 500);
    expect(parseRfc3339Ms("2016-12-31T23:59:60Z")).toBe(Date.UTC(2017, 0, 1) - 1);
    expect(parseRfc3339Ms("2016-12-30T23:59:60Z")).toBeNull();
    expect(parseRfc3339Ms("2026-02-29T00:00:00Z")).toBeNull();
    expect(parseRfc3339Ms("2026-01-01T00:00:00")).toBeNull();
  });
});

describe("nightly channel", () => {
  const NIGHTLY = "2.0.0-nightly.20261221.10";
  const TAG = `qa-${NIGHTLY}`;
  const nightly = (version: string, overrides: Partial<GithubRelease> = {}) => {
    const tagName = `qa-${version}`;
    const url = official.asset(tagName, MANIFEST_ASSET);
    return github({
      tagName,
      prerelease: true,
      htmlUrl: official.releasePage(tagName),
      assets: [{ name: MANIFEST_ASSET, size: 42, state: "uploaded", browserDownloadUrl: url }],
      ...overrides,
    });
  };

  it("tells a QA build's version from every other", () => {
    expect(updateChannelOf(NIGHTLY)).toBe("nightly");
    for (const version of [
      "2.0.0",
      "2.0.0-rc.1",
      "2.0.0-preview.20261221.1",
      "2.0.0-nightly.2026122.1",
      "2.0.0-nightly.20261221.01",
      "2.0.0-nightly.20261221.1+ci",
    ]) {
      expect(updateChannelOf(version)).toBe("stable");
    }
  });

  it("picks the highest signed QA build, whatever order GitHub lists them in", () => {
    const picked = pickNightlyRelease([
      github({ tagName: "v3.0.0", htmlUrl: official.releasePage("v3.0.0") }),
      nightly("2.0.0-nightly.20261221.9"),
      nightly(NIGHTLY),
      // Higher, but without a manifest: a manual run off the qa branch, which is not signed.
      nightly("2.0.0-nightly.20261221.11", { assets: [] }),
      nightly("2.0.0-nightly.20261221.12", { draft: true }),
      nightly("2.0.0-rc.1"),
    ]);
    expect(picked?.tagName).toBe(TAG);
    expect(pickNightlyRelease([github()])).toBeNull();
  });

  it("offers QA builds only on the nightly channel, and stable releases only on stable", () => {
    const offer = evaluateRelease(
      nightly(NIGHTLY),
      "2.0.0-nightly.20261220.3",
      DEFAULT_FEED_BASES,
      "nightly",
    );
    expect(offer?.version).toBe(NIGHTLY);
    expect(evaluateRelease(nightly(NIGHTLY), NIGHTLY, DEFAULT_FEED_BASES, "nightly")).toBeNull();
    expectCode(() => evaluateRelease(nightly(NIGHTLY), "1.0.0"), "prerelease");
    expectCode(
      () => evaluateRelease(github(), "1.0.0", DEFAULT_FEED_BASES, "nightly"),
      "not_prerelease",
    );
    expectCode(
      () => evaluateRelease(github({ prerelease: true }), "1.0.0", DEFAULT_FEED_BASES, "nightly"),
      "nightly_tag",
    );
  });

  it("binds a manifest to its channel both ways", () => {
    const manifest: UpdateManifest = {
      version: NIGHTLY,
      notes: official.releasePage(TAG),
      pub_date: DATE,
      platforms: {},
      noli: {
        schema: MANIFEST_SCHEMA,
        repository: UPDATE_REPOSITORY,
        tag: TAG,
        channel: "nightly",
      },
    };
    checkManifestBinding(manifest, TAG, NIGHTLY, "nightly");
    expectCode(() => checkManifestBinding(manifest, TAG, NIGHTLY), "manifest_binding");
    const stable = { ...manifest, noli: { ...manifest.noli, channel: "stable" } };
    expectCode(() => checkManifestBinding(stable, TAG, NIGHTLY, "nightly"), "manifest_binding");
  });

  it("reads the release list under one limit", () => {
    const entry = {
      tag_name: TAG,
      draft: false,
      prerelease: true,
      html_url: official.releasePage(TAG),
      assets: [],
    };
    expect(parseGithubReleases(JSON.stringify([entry])).map((release) => release.tagName)).toEqual([
      TAG,
    ]);
    expectCode(() => parseGithubReleases(JSON.stringify(entry)), "release_json");
    expectCode(() => parseGithubReleases(JSON.stringify([JSON.stringify(entry)])), "release_json");
  });
});

function selectionFixture() {
  const name = targetAssetName(TARGET, "2.0.0");
  const url = official.asset("v2.0.0", name);
  const platform = { url, signature: wrap("signature"), name, size: 123, sha256: "a".repeat(64) };
  const release = github({
    assets: [{ name, size: platform.size, state: "uploaded", browserDownloadUrl: url }],
  });
  const candidate = evaluateRelease(release, "1.0.0")!;
  const manifest: UpdateManifest = {
    version: "2.0.0",
    notes: candidate.releaseUrl,
    pub_date: DATE,
    platforms: { [TARGET]: platform },
    noli: {
      schema: MANIFEST_SCHEMA,
      repository: UPDATE_REPOSITORY,
      tag: candidate.tag,
      channel: "stable",
    },
  };
  return { release, candidate, manifest, platform };
}

const withPlatform = (manifest: UpdateManifest, changes: object): UpdateManifest => ({
  ...manifest,
  platforms: { [TARGET]: { ...manifest.platforms[TARGET]!, ...changes } },
});

describe("payload selection", () => {
  it("binds the manifest and the exact target", () => {
    const { release, candidate, manifest } = selectionFixture();
    const select = (value: UpdateManifest) =>
      selectPayload(parseManifest(serializeManifest(value)), release, candidate, TARGET);
    const offer = select(manifest);
    expect(offer.rawManifest).toEqual(manifest);
    expect(offer.offerId).toBe(
      sha256Hex(
        `${candidate.tag}\0${TARGET}\0${offer.platform.sha256}\0${offer.platform.signature}`,
      ).slice(0, 32),
    );
    expectCode(
      () => select({ ...manifest, noli: { ...manifest.noli, tag: "v3.0.0" } }),
      "manifest_binding",
    );
    expectCode(() => select({ ...manifest, version: "3.0.0" }), "manifest_binding");
    expectCode(
      () => select({ ...manifest, platforms: { "linux-x86_64": manifest.platforms[TARGET]! } }),
      "missing_target",
    );
  });

  it("requires the expected asset metadata and bounds", () => {
    const { release, candidate, manifest, platform } = selectionFixture();
    const select = (value: UpdateManifest, from: GithubRelease = release) =>
      selectPayload(parseManifest(serializeManifest(value)), from, candidate, TARGET);
    expectCode(() => select(withPlatform(manifest, { name: "unrelated.AppImage" })), "asset_name");
    for (const url of [
      official.asset("latest", platform.name),
      `https://other.test/MelonSmasher/noli/releases/download/${candidate.tag}/${platform.name}`,
    ]) {
      expectCode(() => select(withPlatform(manifest, { url })), "asset_url");
    }
    const asset = release.assets[0]!;
    expectCode(
      () => select(manifest, { ...release, assets: [{ ...asset, size: asset.size + 1 }] }),
      "asset_size_mismatch",
    );
    expectCode(
      () => select(manifest, { ...release, assets: [{ ...asset, state: "new" }] }),
      "asset_not_uploaded",
    );
    expectCode(
      () => select(withPlatform(manifest, { size: MAX_PAYLOAD_BYTES + 1 })),
      "payload_too_large",
    );
    expectCode(() => parseManifest(" ".repeat(MAX_MANIFEST_BYTES + 1)), "manifest_too_large");
    for (const sha256 of ["a".repeat(63), "A".repeat(64), "x".repeat(64)]) {
      expectCode(() => select(withPlatform(manifest, { sha256 })), "invalid_digest");
    }
    for (const signature of ["", "?!bad"]) {
      expectCode(() => select(withPlatform(manifest, { signature })), "invalid_signature");
    }
  });

  it("requires every field, unique targets and a known schema", () => {
    const { manifest } = selectionFixture();
    const original = JSON.parse(serializeManifest(manifest)) as Record<string, unknown>;
    const schema = expectCode(
      () =>
        parseManifest(
          JSON.stringify({ ...original, noli: { ...manifest.noli, schema: MANIFEST_SCHEMA + 1 } }),
        ),
      "manifest_json",
    );
    expect(schema.message).toContain("schema");
    for (const key of ["version", "notes", "pub_date", "platforms", "noli"]) {
      const { [key]: _removed, ...rest } = original;
      expect(
        expectCode(() => parseManifest(JSON.stringify(rest)), "manifest_json").message,
      ).toContain("missing field");
    }
    const compact = JSON.stringify(original);
    const duplicated = compact.replace(
      '"platforms":{',
      `"platforms":{"${TARGET}":${JSON.stringify(manifest.platforms[TARGET])},`,
    );
    expect(expectCode(() => parseManifest(duplicated), "manifest_json").message).toContain(
      "duplicate updater target",
    );
    const read = parseGithubRelease({
      tag_name: "v2.0.0",
      draft: false,
      prerelease: false,
      html_url: "https://github.com/MelonSmasher/noli/releases/tag/v2.0.0",
      unknown: 42,
    });
    expect(read.assets).toEqual([]);
    expect(read.publishedAt).toBeNull();
    expectCode(
      () => parseGithubRelease('{"tag_name":"v2.0.0","tag_name":"v3.0.0"}'),
      "release_json",
    );
  });
});

describe("payload verification", () => {
  it("authenticates the offered version and file", () => {
    const keys = generateKeys();
    const key = keys.wrapped;
    const bytes = Buffer.from("app bytes");
    const base = selectionFixture().platform;
    let platform = {
      ...base,
      size: bytes.length,
      sha256: sha256Hex(bytes),
      signature: signPayload(keys, bytes, base.name, "2.0.0"),
    };
    verifyPayload(bytes, platform, "2.0.0", key);

    expectCode(() => verifyPayload(bytes, platform, "2.0.0", generateKeys().wrapped), "signature");
    expectCode(() => verifyPayload(bytes.subarray(0, 8), platform, "2.0.0", key), "size_mismatch");
    const changed = Buffer.from("APP bytes");
    expectCode(() => verifyPayload(changed, platform, "2.0.0", key), "digest_mismatch");
    const rewritten = { ...platform, sha256: sha256Hex(changed) };
    expectCode(() => verifyPayload(changed, rewritten, "2.0.0", key), "signature");

    platform = {
      ...platform,
      signature: signPayload(keys, bytes, targetAssetName(TARGET, "1.0.0"), "1.0.0"),
    };
    expectCode(() => verifyPayload(bytes, platform, "2.0.0", key), "signed_version");
    const otherName = targetAssetName("linux-aarch64-appimage", "2.0.0");
    platform = { ...platform, signature: signPayload(keys, bytes, otherName, "2.0.0") };
    expectCode(() => verifyPayload(bytes, platform, "2.0.0", key), "signed_file");

    const signed = signPayload(keys, bytes, platform.name, "2.0.0");
    const edited = wrap(unwrap(signed).replace("version:2.0.0", "version:1.0.0"));
    platform = { ...platform, signature: edited };
    expectCode(() => verifyPayload(bytes, platform, "1.0.0", key), "signature");
  });

  it("binds exactly one version, with an optional v, and exactly one file", () => {
    const keys = generateKeys();
    const bytes = Buffer.from("app bytes");
    const name = targetAssetName(TARGET, "2.0.0");
    const platform = (comment: string, legacy = false) => ({
      url: official.asset("v2.0.0", name),
      name,
      size: bytes.length,
      sha256: sha256Hex(bytes),
      signature: signComment(keys, bytes, comment, legacy),
    });
    verifyPayload(bytes, platform(`file:${name}\tversion:v2.0.0`), "2.0.0", keys.wrapped);
    verifyPayload(bytes, platform(`file:${name}\tversion:2.0.0`, true), "2.0.0", keys.wrapped);
    expectCode(
      () =>
        verifyPayload(
          bytes,
          platform(`file:${name}\tversion:2.0.0\tversion:2.0.0`),
          "2.0.0",
          keys.wrapped,
        ),
      "signed_version",
    );
    expectCode(
      () =>
        verifyPayload(
          bytes,
          platform(`file:${name}\tfile:${name}\tversion:2.0.0`),
          "2.0.0",
          keys.wrapped,
        ),
      "signed_file",
    );
    expectCode(
      () =>
        verifyPayload(
          bytes,
          { ...platform("x"), signature: wrap("not minisign") },
          "2.0.0",
          keys.wrapped,
        ),
      "signature_encoding",
    );
  });

  it("verifies minisign's published prehashed and legacy vectors", () => {
    // From minisign-verify 0.3's own tests; their comments carry no version, so the binding refuses.
    const key = wrap(
      "untrusted comment: minisign public key E7620F1842B4E81F\nRWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3\n",
    );
    const legacy = wrap(
      "untrusted comment: signature from minisign secret key\nRWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=\ntrusted comment: timestamp:1555779966\tfile:test\nQtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==\n",
    );
    const prehashed = wrap(
      "untrusted comment: signature from minisign secret key\nRUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\ntrusted comment: timestamp:1556193335\tfile:test\ny/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==\n",
    );
    const test = Buffer.from("test");
    const platform = (signature: string, bytes = test) => ({
      url: "",
      name: "test",
      size: bytes.length,
      sha256: sha256Hex(bytes),
      signature,
    });
    for (const signature of [legacy, prehashed]) {
      expectCode(() => verifyPayload(test, platform(signature), "1.0.0", key), "signed_version");
      const other = Buffer.from("Test");
      expectCode(() => verifyPayload(other, platform(signature, other), "1.0.0", key), "signature");
    }
    const stream = createPayloadVerifier(platform(prehashed), "1.0.0", key);
    stream.update(Buffer.from("te"));
    stream.update(Buffer.from("st"));
    expectCode(() => stream.finish(), "signed_version");
    expectCode(
      () => createPayloadVerifier(platform(legacy), "1.0.0", key),
      "unsupported_legacy_mode",
    );
  });

  it("streams verification and reports size and digest", () => {
    const keys = generateKeys();
    const bytes = NodeCrypto.randomBytes(1000);
    const name = targetAssetName(TARGET, "2.0.0");
    const signature = signPayload(keys, bytes, name, "2.0.0");
    const build = createPayloadVerifier({ name, signature }, "2.0.0", keys.wrapped);
    build.update(bytes.subarray(0, 300));
    build.update(bytes.subarray(300));
    expect(build.finish()).toEqual({ size: 1000, sha256: sha256Hex(bytes) });

    const expected = { name, signature, size: 999, sha256: sha256Hex(bytes) };
    const short = createPayloadVerifier(expected, "2.0.0", keys.wrapped);
    expectCode(() => short.update(bytes), "size_mismatch");
    const tampered = createPayloadVerifier({ ...expected, size: 1000 }, "2.0.0", keys.wrapped);
    tampered.update(Buffer.concat([bytes.subarray(0, 999), Buffer.from([bytes[999]! ^ 1])]));
    expectCode(() => tampered.finish(), "digest_mismatch");
  });

  it("accepts the vectors Noli's Rust crate signed and selected", () => {
    const release = parseGithubRelease(JSON.stringify(fixtures.githubRelease));
    const candidate = evaluateRelease(release, fixtures.currentVersion)!;
    expect(candidate.manifestUrl).toBe(fixtures.manifestUrl);
    const manifest = parseManifest(fixtures.manifest);
    expect(serializeManifest(manifest)).toBe(fixtures.manifest);
    for (const vector of fixtures.offers) {
      const target = vector.target as UpdateTarget;
      const offer = selectPayload(manifest, release, candidate, target);
      expect(offer.offerId).toBe(vector.offerId);
      expect(offer.rawManifest).toEqual(vector.rawManifest);
      const bytes = Buffer.from(vector.payloadBase64, "base64");
      checkPackage(target, bytes.subarray(0, 64));
      verifyPayload(bytes, offer.platform, candidate.version, fixtures.publicKey);
      expectCode(() => verifyPayload(bytes, offer.platform, candidate.version), "signature");
    }
  });
});

describe("package checks", () => {
  it("checks magic, architecture and the minimum prefix", () => {
    const prefix = new Uint8Array(64);
    prefix.set([0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01]);
    prefix.set([0x41, 0x49, 0x02], 8);
    prefix.set([62, 0], 18);
    checkPackage(TARGET, prefix);
    expectCode(() => checkPackage("linux-aarch64-appimage", prefix), "architecture");
    expectCode(() => checkPackage(TARGET, prefix.subarray(0, 63)), "truncated");
    prefix[8] = 0;
    expectCode(() => checkPackage(TARGET, prefix), "app_image");
    expectCode(() => checkPackage("darwin-aarch64-app", prefix), "gzip");
    expectCode(() => checkPackage("windows-x86_64-nsis", prefix), "windows_exe");
    expectCode(() => checkPackage("linux-x86_64-server", prefix), "gzip");
    const gzip = new Uint8Array(64);
    gzip.set([0x1f, 0x8b]);
    checkPackage("darwin-aarch64-server", gzip);
    checkPackage("linux-aarch64-server", gzip);
    expect(targetAssetName("darwin-aarch64-server", "2.0.0")).toBe(
      "noli-2.0.0-darwin-arm64.tar.gz",
    );
    expect(targetAssetVersion("linux-x86_64-server", "noli-2.0.0-linux-x64.tar.gz")).toBe("2.0.0");
  });

  it("names the headless payload of each system by its own CPU", () => {
    const payload = (platform: string, arch: string) => {
      const target = currentUpdateTarget(platform, arch, "server");
      return target && targetAssetName(target, "2.0.0");
    };
    expect(payload("linux", "x64")).toBe("noli-2.0.0-linux-x64.tar.gz");
    expect(payload("linux", "arm64")).toBe("noli-2.0.0-linux-arm64.tar.gz");
    expect(payload("darwin", "x64")).toBe("noli-2.0.0-darwin-x64.tar.gz");
    expect(payload("darwin", "arm64")).toBe("noli-2.0.0-darwin-arm64.tar.gz");
    expect(payload("win32", "x64")).toBeNull();
  });

  it("pins the production key Noli's desktop app ships", () => {
    checkPublicKey(PRODUCTION_PUBLIC_KEY);
    expect(unwrap(PRODUCTION_PUBLIC_KEY)).toContain("minisign public key: 44A2B2BC677555B2");
  });

  it("pins the nightly key QA builds are signed with", () => {
    checkPublicKey(NIGHTLY_PUBLIC_KEY);
    expect(unwrap(NIGHTLY_PUBLIC_KEY)).toContain("minisign public key: 3A0C0877F8F04881");
  });
});
