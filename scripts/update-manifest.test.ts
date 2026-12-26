// oxlint-disable effecttsgo/node-builtin-import -- Builds signed payload fixtures on disk with node:crypto.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { afterEach, describe, expect, it } from "@effect/vitest";
import {
  DEFAULT_FEED_BASES,
  MANIFEST_ASSET,
  NIGHTLY_PUBLIC_KEY,
  PRODUCTION_PUBLIC_KEY,
  type UpdateTarget,
  evaluateRelease,
  feedUrls,
  parseManifest,
  selectPayload,
  serializeManifest,
  targetAssetName,
} from "@noli/shared/updateManifest";

import { SHIPPED_TARGETS, run } from "./update-manifest.ts";

const LINUX: UpdateTarget = "linux-x86_64-appimage";
const MAC: UpdateTarget = "darwin-aarch64-app";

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

function payload(target: UpdateTarget): Buffer {
  const bytes = Buffer.alloc(128);
  if (target.endsWith("appimage")) {
    bytes.set([0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01]);
    bytes.set([0x41, 0x49, 0x02], 8);
    bytes[18] = target === "linux-x86_64-appimage" ? 62 : 183;
  } else if (target.endsWith("-app") || target.endsWith("-server")) {
    bytes.set([0x1f, 0x8b]);
  } else {
    bytes.set([0x4d, 0x5a]);
  }
  return bytes;
}

function fixture(directory: string, keys: Keys, target: UpdateTarget, version: string): void {
  const name = targetAssetName(target, version);
  const bytes = payload(target);
  NodeFS.writeFileSync(NodePath.join(directory, name), bytes);
  NodeFS.writeFileSync(NodePath.join(directory, `${name}.sig`), sign(keys, bytes, name, version));
}

const directories: string[] = [];
function tempDirectory(): string {
  const directory = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "update-manifest-"));
  directories.push(directory);
  return directory;
}
afterEach(() => {
  for (const directory of directories.splice(0)) {
    NodeFS.rmSync(directory, { recursive: true, force: true });
  }
});

const build = (directory: string, keys: Keys, tag: string, extra: ReadonlyArray<string> = []) =>
  run([
    "build",
    "--assets",
    directory,
    "--public-key",
    keys.wrapped,
    "--version",
    "2.0.0",
    "--tag",
    tag,
    "--published-at",
    "2026-01-01T00:00:00Z",
    "--out",
    NodePath.join(directory, MANIFEST_ASSET),
    ...extra,
  ]);

const verify = (directory: string, keys: Keys, extra: ReadonlyArray<string> = []) =>
  run([
    "verify",
    "--assets",
    directory,
    "--public-key",
    keys.wrapped,
    "--tag",
    "v2.0.0",
    "--manifest",
    NodePath.join(directory, MANIFEST_ASSET),
    ...extra,
  ]);

describe("update-manifest CLI", () => {
  it("builds the shipped targets and verify detects tampering", async () => {
    const directory = tempDirectory();
    const keys = generateKeys();
    for (const target of SHIPPED_TARGETS) fixture(directory, keys, target, "2.0.0");
    // Released beside them with no signature, since a Windows install doesn't update itself.
    const installer = targetAssetName("windows-x86_64-nsis", "2.0.0");
    NodeFS.writeFileSync(NodePath.join(directory, installer), payload("windows-x86_64-nsis"));
    await build(directory, keys, "v2.0.0");
    const json = NodeFS.readFileSync(NodePath.join(directory, MANIFEST_ASSET), "utf8");
    const manifest = parseManifest(json);
    expect(manifest.notes).toBe(feedUrls(DEFAULT_FEED_BASES).releasePage("v2.0.0"));
    expect(Object.keys(manifest.platforms)).toEqual(SHIPPED_TARGETS.toSorted());
    expect(json).toBe(serializeManifest(manifest));
    expect(json.startsWith('{\n  "version": "2.0.0",\n  "notes": ')).toBe(true);

    await verify(directory, keys);
    await expect(verify(directory, keys, ["--targets", LINUX])).rejects.toThrow(
      "manifest must contain exactly the updater targets",
    );
    const path = NodePath.join(directory, targetAssetName(MAC, "2.0.0"));
    const uploaded = NodeFS.readFileSync(path);
    uploaded[127]! ^= 1;
    NodeFS.writeFileSync(path, uploaded);
    await expect(verify(directory, keys)).rejects.toThrow("checksum does not match");
  });

  it("builds every target when asked", async () => {
    const directory = tempDirectory();
    const keys = generateKeys();
    const all: UpdateTarget[] = [...SHIPPED_TARGETS, "windows-x86_64-nsis"];
    for (const target of all) fixture(directory, keys, target, "2.0.0");
    await build(directory, keys, "v2.0.0", ["--targets", all.join(",")]);
    const json = NodeFS.readFileSync(NodePath.join(directory, MANIFEST_ASSET), "utf8");
    expect(Object.keys(parseManifest(json).platforms)).toEqual(all.toSorted());
    await verify(directory, keys, ["--targets", all.join(",")]);
    await expect(build(directory, keys, "v2.0.0", ["--targets", "linux-x86_64"])).rejects.toThrow(
      "--targets must list distinct update targets",
    );
  });

  it("refuses incomplete, invalid or extra-version assets", async () => {
    const directory = tempDirectory();
    const keys = generateKeys();
    fixture(directory, keys, "linux-aarch64-appimage", "2.0.0");
    await expect(build(directory, keys, "v2.0.0")).rejects.toThrow("missing updater payload");
    fixture(directory, keys, LINUX, "2.0.0");
    const linuxSig = `${targetAssetName(LINUX, "2.0.0")}.sig`;
    NodeFS.rmSync(NodePath.join(directory, linuxSig));
    await expect(build(directory, keys, "v2.0.0")).rejects.toThrow(linuxSig);
    fixture(directory, keys, LINUX, "2.0.0");
    fixture(directory, keys, MAC, "2.0.0");
    const macSig = `${targetAssetName(MAC, "2.0.0")}.sig`;
    NodeFS.writeFileSync(NodePath.join(directory, macSig), "not base64");
    await expect(build(directory, keys, "v2.0.0")).rejects.toThrow(macSig);
    fixture(directory, keys, MAC, "2.0.0");
    fixture(directory, keys, LINUX, "1.0.0");
    await expect(build(directory, keys, "v2.0.0")).rejects.toThrow("does not match --version");
    await expect(build(directory, keys, "v2.0.1")).rejects.toThrow(
      "--tag must be exactly v followed by --version",
    );
    expect(NodeFS.existsSync(NodePath.join(directory, MANIFEST_ASSET))).toBe(false);
  });

  it("builds a QA build's manifest on the nightly channel from its qa- tag", async () => {
    const directory = tempDirectory();
    const keys = generateKeys();
    const version = "2.0.0-nightly.20261221.4";
    const targets: UpdateTarget[] = [LINUX, MAC, "linux-x86_64-server"];
    for (const target of targets) fixture(directory, keys, target, version);
    const out = NodePath.join(directory, MANIFEST_ASSET);
    const scope = ["--assets", directory, "--tag", `qa-${version}`, "--targets", targets.join(",")];
    const published = ["--published-at", "2026-12-21T00:00:00Z", "--out", out];
    await run([
      "build",
      ...scope,
      "--version",
      version,
      ...published,
      "--public-key",
      keys.wrapped,
    ]);
    const manifest = parseManifest(NodeFS.readFileSync(out, "utf8"));
    expect(manifest.noli.channel).toBe("nightly");
    expect(Object.keys(manifest.platforms)).toEqual(targets.toSorted());
    await run(["verify", ...scope, "--manifest", out, "--public-key", keys.wrapped]);
    // Without --public-key a qa- tag verifies against the nightly key, which did not sign these.
    await expect(run(["verify", ...scope, "--manifest", out])).rejects.toThrow("did not verify");
    await expect(run(["build", ...scope, "--version", "2.0.0", ...published])).rejects.toThrow(
      "--tag must be exactly qa- followed by --version",
    );
  });

  it("qualification needs both options and an isolated signer", async () => {
    const directory = tempDirectory();
    const out = NodePath.join(directory, MANIFEST_ASSET);
    const base = [
      "build",
      "--assets",
      directory,
      "--version",
      "2.0.0",
      "--tag",
      "v2.0.0",
      "--out",
      out,
      "--published-at",
      "2026-12-02T00:00:00Z",
    ];
    const web = "http://127.0.0.1:19000/web";
    await expect(run([...base, "--qualification-target", LINUX])).rejects.toThrow("together");
    const scope = ["--qualification-target", LINUX, "--qualification-web", web];
    await expect(run([...base, ...scope])).rejects.toThrow("throwaway");
    await expect(run([...base, ...scope, "--public-key", PRODUCTION_PUBLIC_KEY])).rejects.toThrow(
      "production",
    );
    await expect(run([...base, ...scope, "--public-key", NIGHTLY_PUBLIC_KEY])).rejects.toThrow(
      "nightly",
    );
    const keys = generateKeys();
    for (const foreign of ["http://localhost:19000/web", "http://127.0.0.1:19000/web?x=1"]) {
      const qualification = ["--qualification-target", LINUX, "--qualification-web", foreign];
      await expect(run([...base, ...qualification, "--public-key", keys.wrapped])).rejects.toThrow(
        "loopback",
      );
    }

    fixture(directory, keys, LINUX, "2.0.0");
    await run([...base, ...scope, "--public-key", keys.wrapped]);
    const json = NodeFS.readFileSync(out, "utf8");
    const manifest = parseManifest(json);
    expect(Object.keys(manifest.platforms)).toEqual([LINUX]);

    const bases = { api: DEFAULT_FEED_BASES.api, web };
    const urls = feedUrls(bases);
    const entry = manifest.platforms[LINUX]!;
    const release = {
      tagName: "v2.0.0",
      draft: false,
      prerelease: false,
      htmlUrl: urls.releasePage("v2.0.0"),
      publishedAt: null,
      assets: [
        { name: entry.name, size: entry.size, state: "uploaded", browserDownloadUrl: entry.url },
      ],
    };
    const candidate = evaluateRelease(release, "1.0.0", bases)!;
    expect(selectPayload(manifest, release, candidate, LINUX, bases).platform).toEqual(entry);
  });
});
