#!/usr/bin/env node
// oxlint-disable effecttsgo/node-builtin-import, effecttsgo/global-date -- Release tooling: minisign with node:crypto Ed25519 and scrypt.
/**
 * Signs updater payloads with the release minisign key, as `tauri signer sign` did for Noli. The
 * key is Tauri's format: base64 of a minisign secret-key file, encrypted with scrypt. Each
 * `<payload>.sig` is a prehashed signature whose trusted comment binds the file name and version,
 * which is what `verifyPayload` in `@noli/shared/updateManifest` checks.
 */
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import { blake2b } from "@noble/hashes/blake2";
import { isNightlyVersion } from "@noli/shared/updateManifest";

const KEY_ENV = "UPDATER_SIGNING_PRIVATE_KEY";
const PASSWORD_ENV = "UPDATER_SIGNING_PRIVATE_KEY_PASSWORD";
const USAGE = `Usage:
  node scripts/sign-update-payload.ts sign --version <X.Y.Z | X.Y.Z-nightly.YYYYMMDD.N> <payload>...
  node scripts/sign-update-payload.ts generate --secret-key-out <file> --public-key-out <file>
The key comes from ${KEY_ENV} and its password from ${PASSWORD_ENV}; \`generate\` writes a
throwaway key in the same format, encrypted with ${PASSWORD_ENV}.`;

// Minisign's secret-key layout: algorithms, scrypt salt and limits, then the encrypted key number,
// Ed25519 secret key and BLAKE2b-256 checksum.
const SECRET_KEY_BYTES = 158;
const ENCRYPTED_OFFSET = 54;
const ENCRYPTED_BYTES = 104;
// rust-minisign's defaults, which Tauri's `signer generate` uses.
const GENERATE_OPSLIMIT = 1_048_576;
const GENERATE_MEMLIMIT = 33_554_432;
const PKCS8_ED25519_PREFIX = Buffer.from("302e020100300506032b657004220420", "hex");

const scrypt = NodeUtil.promisify(NodeCrypto.scrypt) as (
  password: NodeCrypto.BinaryLike,
  salt: NodeCrypto.BinaryLike,
  length: number,
  options: NodeCrypto.ScryptOptions,
) => Promise<Buffer>;

export interface SigningKey {
  readonly keyId: Buffer;
  readonly privateKey: NodeCrypto.KeyObject;
  /** The public key wrapped as the updater and `update-manifest.ts --public-key` take it. */
  readonly publicKey: string;
}

const wrap = (text: string) => Buffer.from(text).toString("base64");
/** Minisign prints a key id as the little-endian number its eight bytes hold. */
export const keyIdLabel = (keyId: Uint8Array) =>
  Buffer.from(keyId).reverse().toString("hex").toUpperCase();

/** libsodium's `crypto_pwhash_scryptsalsa208sha256` parameter choice, which minisign relies on. */
export function scryptParams(opslimit: number, memlimit: number) {
  const ops = Math.max(opslimit, 32_768);
  const r = 8;
  const log2 = (max: number) => {
    let n = 1;
    while (n < 63 && 2 ** n <= max / 2) n++;
    return n;
  };
  if (ops < Math.floor(memlimit / 32)) {
    return { N: 2 ** log2(Math.floor(ops / (r * 4))), r, p: 1 };
  }
  const N = 2 ** log2(Math.floor(memlimit / (r * 128)));
  const maxrp = Math.min(Math.floor(ops / 4 / N), 0x3fffffff);
  return { N, r, p: Math.floor(maxrp / r) };
}

async function keyStream(password: string, salt: Uint8Array, opslimit: number, memlimit: number) {
  const { N, r, p } = scryptParams(opslimit, memlimit);
  return scrypt(Buffer.from(password, "utf8"), salt, ENCRYPTED_BYTES, {
    N,
    r,
    p,
    maxmem: 2 * 128 * N * r * p,
  });
}

const checksum = (keyId: Uint8Array, secretKey: Uint8Array) =>
  blake2b(Buffer.concat([Buffer.from("Ed"), keyId, secretKey]), { dkLen: 32 });

function publicKeyFile(keyId: Uint8Array, raw: Uint8Array): string {
  const line = Buffer.concat([Buffer.from("Ed"), keyId, raw]).toString("base64");
  return wrap(`untrusted comment: minisign public key: ${keyIdLabel(keyId)}\n${line}\n`);
}

/** Decrypts a Tauri-wrapped minisign secret key and checks its checksum and public half. */
export async function decodeSecretKey(wrapped: string, password: string): Promise<SigningKey> {
  const lines = Buffer.from(wrapped.trim(), "base64").toString("utf8").split("\n");
  const bytes = Buffer.from(lines[1]?.trim() ?? "", "base64");
  if (bytes.length !== SECRET_KEY_BYTES) throw new Error("not a minisign secret key");
  const algorithms = bytes.subarray(0, 6).toString("latin1");
  if (algorithms !== "EdScB2") {
    throw new Error(`unsupported minisign secret key algorithms ${JSON.stringify(algorithms)}`);
  }
  const salt = bytes.subarray(6, 38);
  const opslimit = Number(bytes.readBigUInt64LE(38));
  const memlimit = Number(bytes.readBigUInt64LE(46));
  const stream = await keyStream(password, salt, opslimit, memlimit);
  const plain = Buffer.from(bytes.subarray(ENCRYPTED_OFFSET));
  for (let index = 0; index < plain.length; index++) plain[index]! ^= stream[index]!;
  const keyId = plain.subarray(0, 8);
  const secretKey = plain.subarray(8, 72);
  if (!Buffer.from(checksum(keyId, secretKey)).equals(plain.subarray(72, 104))) {
    throw new Error("wrong password or corrupt minisign secret key (checksum mismatch)");
  }
  const privateKey = NodeCrypto.createPrivateKey({
    key: Buffer.concat([PKCS8_ED25519_PREFIX, secretKey.subarray(0, 32)]),
    format: "der",
    type: "pkcs8",
  });
  const raw = Buffer.from(
    NodeCrypto.createPublicKey(privateKey).export({ format: "jwk" }).x!,
    "base64url",
  );
  if (!raw.equals(secretKey.subarray(32, 64))) {
    throw new Error("minisign secret key does not hold its own public key");
  }
  return { keyId: Buffer.from(keyId), privateKey, publicKey: publicKeyFile(keyId, raw) };
}

/** A fresh key in Tauri's format, for runs that must never touch the release key. */
export async function generateSecretKey(
  password: string,
): Promise<{ readonly secretKey: string; readonly publicKey: string }> {
  const { privateKey, publicKey } = NodeCrypto.generateKeyPairSync("ed25519");
  const seed = privateKey.export({ format: "der", type: "pkcs8" }).subarray(-32);
  const raw = Buffer.from(publicKey.export({ format: "jwk" }).x!, "base64url");
  const keyId = NodeCrypto.randomBytes(8);
  const secretKey = Buffer.concat([seed, raw]);
  const salt = NodeCrypto.randomBytes(32);
  const limits = Buffer.alloc(16);
  limits.writeBigUInt64LE(BigInt(GENERATE_OPSLIMIT), 0);
  limits.writeBigUInt64LE(BigInt(GENERATE_MEMLIMIT), 8);
  const plain = Buffer.concat([keyId, secretKey, checksum(keyId, secretKey)]);
  const stream = await keyStream(password, salt, GENERATE_OPSLIMIT, GENERATE_MEMLIMIT);
  for (let index = 0; index < plain.length; index++) plain[index]! ^= stream[index]!;
  const line = Buffer.concat([Buffer.from("EdScB2"), salt, limits, plain]).toString("base64");
  return {
    secretKey: wrap(`untrusted comment: rsign encrypted secret key\n${line}\n`),
    publicKey: publicKeyFile(keyId, raw),
  };
}

/** A prehashed (`ED`) minisign signature of the file, wrapped in base64 as Tauri writes `.sig`. */
export async function signPayload(
  key: SigningKey,
  path: string,
  version: string,
  timestamp = Math.floor(Date.now() / 1000),
): Promise<string> {
  const hash = blake2b.create({});
  for await (const chunk of NodeFS.createReadStream(path)) hash.update(chunk as Buffer);
  const signature = NodeCrypto.sign(null, hash.digest(), key.privateKey);
  const comment = `timestamp:${timestamp}\tfile:${NodePath.basename(path)}\tversion:${version}`;
  const global = NodeCrypto.sign(
    null,
    Buffer.concat([signature, Buffer.from(comment, "utf8")]),
    key.privateKey,
  );
  const line = Buffer.concat([Buffer.from("ED"), key.keyId, signature]).toString("base64");
  return wrap(
    `untrusted comment: signature from minisign secret key\n${line}\ntrusted comment: ${comment}\n${global.toString("base64")}\n`,
  );
}

/** Runs one command; resolves to the lines to print. */
export async function run(
  args: ReadonlyArray<string>,
  env: Readonly<Record<string, string | undefined>>,
): Promise<ReadonlyArray<string>> {
  const [command, ...rest] = args;
  const { values, positionals } = NodeUtil.parseArgs({
    args: rest,
    allowPositionals: command === "sign",
    options: {
      version: { type: "string" },
      "secret-key-out": { type: "string" },
      "public-key-out": { type: "string" },
      help: { type: "boolean", short: "h" },
    },
  });
  if (command === "--help" || command === "-h" || values.help) return [USAGE];
  const password = env[PASSWORD_ENV] ?? "";
  if (command === "generate") {
    const secretOut = values["secret-key-out"];
    const publicOut = values["public-key-out"];
    if (!secretOut || !publicOut || values.version !== undefined) throw new Error(USAGE);
    const generated = await generateSecretKey(password);
    await NodeFSP.writeFile(secretOut, generated.secretKey, { mode: 0o600, flag: "wx" });
    await NodeFSP.writeFile(publicOut, generated.publicKey, { flag: "wx" });
    return [`Wrote a throwaway minisign key to ${secretOut} and ${publicOut}`];
  }
  if (command !== "sign") throw new Error(USAGE);
  const version = values.version;
  const signable = version && (/^\d+\.\d+\.\d+$/.test(version) || isNightlyVersion(version));
  if (!signable || positionals.length === 0) {
    throw new Error(USAGE);
  }
  const wrapped = env[KEY_ENV];
  if (!wrapped) throw new Error(`${KEY_ENV} is not set`);
  const key = await decodeSecretKey(wrapped, password);
  const lines: string[] = [];
  for (const path of positionals) {
    await NodeFSP.writeFile(`${path}.sig`, await signPayload(key, path, version), { flag: "wx" });
    lines.push(`Signed ${NodePath.basename(path)} with key ${keyIdLabel(key.keyId)}`);
  }
  return lines;
}

if (import.meta.main) {
  run(process.argv.slice(2), process.env).then(
    (lines) => {
      for (const line of lines) process.stdout.write(`${line}\n`);
    },
    (error: unknown) => {
      process.stderr.write(
        `sign-update-payload: ${error instanceof Error ? error.message : String(error)}\n`,
      );
      process.exitCode = 1;
    },
  );
}
