// oxlint-disable effecttsgo/node-builtin-import -- Builds minisign secret keys and payloads on disk with node:crypto.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { blake2b } from "@noble/hashes/blake2";
import { afterEach, describe, expect, it } from "@effect/vitest";
import {
  PRODUCTION_PUBLIC_KEY,
  UpdateManifestError,
  targetAssetName,
  verifyPayload,
} from "@noli/shared/updateManifest";

import { decodeSecretKey, run, scryptParams, signPayload } from "./sign-update-payload.ts";

const PASSWORD = "correct horse battery staple";
const VERSION = "2.0.0";
const NAME = targetAssetName("linux-x86_64-appimage", VERSION);

const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) NodeFS.rmSync(dir, { recursive: true, force: true });
});

function payload(bytes = NodeCrypto.randomBytes(4096)) {
  const dir = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "sign-update-payload-"));
  dirs.push(dir);
  const path = NodePath.join(dir, NAME);
  NodeFS.writeFileSync(path, bytes);
  return { dir, path, bytes };
}

/**
 * A minisign secret key encoded here from minisign's own layout (`EdScB2`, salt, opslimit and
 * memlimit, then key id, secret key and BLAKE2b-256 checksum XORed with scrypt N=2^15 r=8 p=1),
 * not through the script under test.
 */
function minisignSecretKey(password: string) {
  const { privateKey, publicKey } = NodeCrypto.generateKeyPairSync("ed25519");
  const seed = privateKey.export({ format: "der", type: "pkcs8" }).subarray(-32);
  const raw = Buffer.from(publicKey.export({ format: "jwk" }).x!, "base64url");
  const keyId = NodeCrypto.randomBytes(8);
  const salt = NodeCrypto.randomBytes(32);
  const limits = Buffer.alloc(16);
  limits.writeBigUInt64LE(1_048_576n, 0);
  limits.writeBigUInt64LE(33_554_432n, 8);
  const sk = Buffer.concat([seed, raw]);
  const chk = blake2b(Buffer.concat([Buffer.from("Ed"), keyId, sk]), { dkLen: 32 });
  const plain = Buffer.concat([keyId, sk, chk]);
  const stream = NodeCrypto.scryptSync(password, salt, 104, {
    N: 32_768,
    r: 8,
    p: 1,
    maxmem: 64 * 1024 * 1024,
  });
  const encrypted = plain.map((byte, index) => byte ^ stream[index]!);
  const line = Buffer.concat([Buffer.from("EdScB2"), salt, limits, encrypted]).toString("base64");
  const label = Buffer.from(keyId).reverse().toString("hex").toUpperCase();
  const publicLine = Buffer.concat([Buffer.from("Ed"), keyId, raw]).toString("base64");
  return {
    secretKey: Buffer.from(`untrusted comment: rsign encrypted secret key\n${line}\n`).toString(
      "base64",
    ),
    publicKey: Buffer.from(
      `untrusted comment: minisign public key: ${label}\n${publicLine}\n`,
    ).toString("base64"),
  };
}

function verify(bytes: Buffer, signature: string, publicKey: string) {
  verifyPayload(
    bytes,
    {
      url: "https://example.invalid",
      name: NAME,
      signature,
      size: bytes.length,
      sha256: NodeCrypto.createHash("sha256").update(bytes).digest("hex"),
    },
    VERSION,
    publicKey,
  );
}

describe("sign-update-payload", () => {
  it("derives scrypt parameters as libsodium does for minisign keys", () => {
    expect(scryptParams(1_048_576, 33_554_432)).toEqual({ N: 32_768, r: 8, p: 1 });
    expect(scryptParams(33_554_432, 1_073_741_824)).toEqual({ N: 1_048_576, r: 8, p: 1 });
    expect(scryptParams(524_288, 16_777_216)).toEqual({ N: 16_384, r: 8, p: 1 });
  });

  it("signs a payload that the updater verifies under the matching public key", async () => {
    const keys = minisignSecretKey(PASSWORD);
    const key = await decodeSecretKey(keys.secretKey, PASSWORD);
    expect(key.publicKey).toBe(keys.publicKey);
    const { path, bytes } = payload();
    const signature = await signPayload(key, path, VERSION, 1_700_000_000);
    expect(Buffer.from(signature, "base64").toString("utf8")).toContain(
      `trusted comment: timestamp:1700000000\tfile:${NAME}\tversion:${VERSION}\n`,
    );
    verify(bytes, signature, keys.publicKey);
    expect(() => verify(bytes, signature, PRODUCTION_PUBLIC_KEY)).toThrow(UpdateManifestError);
    const tampered = Buffer.from(bytes);
    tampered[0]! ^= 1;
    expect(() => verify(tampered, signature, keys.publicKey)).toThrow(UpdateManifestError);
  });

  it("signs a QA build's nightly version and refuses any other prerelease", async () => {
    const { dir } = payload();
    const nightly = "2.0.0-nightly.20261221.4";
    const path = NodePath.join(dir, targetAssetName("linux-x86_64-appimage", nightly));
    NodeFS.writeFileSync(path, "app bytes");
    const keys = minisignSecretKey(PASSWORD);
    const env = {
      UPDATER_SIGNING_PRIVATE_KEY: keys.secretKey,
      UPDATER_SIGNING_PRIVATE_KEY_PASSWORD: PASSWORD,
    };
    await expect(run(["sign", "--version", "2.0.0-rc.1", path], env)).rejects.toThrow();
    await run(["sign", "--version", nightly, path], env);
    const signature = Buffer.from(NodeFS.readFileSync(`${path}.sig`, "utf8"), "base64");
    expect(signature.toString("utf8")).toContain(`\tversion:${nightly}\n`);
  });

  it("refuses a wrong password by the key's checksum", async () => {
    const keys = minisignSecretKey(PASSWORD);
    await expect(decodeSecretKey(keys.secretKey, "wrong")).rejects.toThrow("checksum mismatch");
  });

  it("generates a throwaway key and signs files with it from the command line", async () => {
    const { dir, path, bytes } = payload();
    const secretOut = NodePath.join(dir, "updater.key");
    const publicOut = NodePath.join(dir, "updater.pub");
    const env = { UPDATER_SIGNING_PRIVATE_KEY_PASSWORD: PASSWORD };
    await run(["generate", "--secret-key-out", secretOut, "--public-key-out", publicOut], env);
    const secretKey = NodeFS.readFileSync(secretOut, "utf8");
    const publicKey = NodeFS.readFileSync(publicOut, "utf8");
    await run(["sign", "--version", VERSION, path], {
      ...env,
      UPDATER_SIGNING_PRIVATE_KEY: secretKey,
    });
    verify(bytes, NodeFS.readFileSync(`${path}.sig`, "utf8"), publicKey);
    await expect(
      run(["sign", "--version", VERSION, path], { ...env, UPDATER_SIGNING_PRIVATE_KEY: secretKey }),
    ).rejects.toThrow();
  });
});
