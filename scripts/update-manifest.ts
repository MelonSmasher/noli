#!/usr/bin/env node
// oxlint-disable effecttsgo/node-builtin-import -- Streams release payloads through node:fs file handles.
/**
 * Builds and verifies `noli-updater.json` for a release: a port of Noli's `noli-update-manifest`
 * CLI. `--targets` defaults to every install that updates itself; a QA build names its own.
 */
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";

import {
  DEFAULT_FEED_BASES,
  type FeedBases,
  MANIFEST_SCHEMA,
  MAX_MANIFEST_BYTES,
  UPDATE_REPOSITORY,
  UPDATE_TARGETS,
  type UpdateManifest,
  type UpdatePlatform,
  type UpdateTarget,
  checkManifestBinding,
  checkPackage,
  checkPlatform,
  checkPublicKey,
  checkSignatureEncoding,
  createPayloadVerifier,
  feedUrls,
  isNightlyPublicKey,
  isProductionPublicKey,
  isUpdateTarget,
  NIGHTLY_PUBLIC_KEY,
  parseManifest,
  parseRfc3339Ms,
  serializeManifest,
  tagChannel,
  tagVersion,
  targetAssetName,
  type UpdateChannel,
  targetAssetVersion,
} from "@noli/shared/updateManifest";

/** Windows, the Flatpak and the .debs are missing on purpose: they update outside the app. */
export const SHIPPED_TARGETS: ReadonlyArray<UpdateTarget> = [
  "linux-x86_64-appimage",
  "linux-aarch64-appimage",
  "darwin-aarch64-app",
  "darwin-x86_64-app",
  "linux-x86_64-server",
  "linux-aarch64-server",
  "darwin-aarch64-server",
  "darwin-x86_64-server",
];

const BUILD =
  "node scripts/update-manifest.ts build --version <version> --tag <tag> --assets <dir> --published-at <RFC3339> [--targets <key,...>] [--public-key <key>] [--qualification-target <key> --qualification-web <loopback-url>] --out <file>";
const VERIFY =
  "node scripts/update-manifest.ts verify --manifest <file> --assets <dir> --tag <tag> [--targets <key,...>] [--public-key <key>]";

const fileError = (path: string, error: unknown) =>
  new Error(`${path}: ${error instanceof Error ? error.message : String(error)}`);

/** Runs one command; resolves to help text when asked for it, and throws a one-line error. */
export async function run(args: ReadonlyArray<string>): Promise<string | null> {
  const [command, ...rest] = args;
  const usage = { build: BUILD, verify: VERIFY }[command ?? ""];
  if (command === "--help" || command === "-h") return `Usage:\n  ${BUILD}\n  ${VERIFY}`;
  if (usage === undefined) throw new Error("expected `build` or `verify`; use --help for usage");
  const required =
    command === "build"
      ? ["--version", "--tag", "--assets", "--published-at", "--out"]
      : ["--manifest", "--assets", "--tag"];
  const opts = new Map<string, string>();
  for (let index = 0; index < rest.length; index++) {
    const flag = rest[index]!;
    if (flag === "--help" || flag === "-h") return `Usage: ${usage}`;
    const qualification =
      command === "build" && (flag === "--qualification-target" || flag === "--qualification-web");
    if (
      !qualification &&
      flag !== "--public-key" &&
      flag !== "--targets" &&
      !required.includes(flag)
    ) {
      throw new Error(`unexpected argument ${JSON.stringify(flag)}; use --help for usage`);
    }
    const value = rest[++index];
    if (value === undefined || value === "" || value.startsWith("--")) {
      throw new Error(`${flag} requires a value`);
    }
    if (opts.has(flag)) throw new Error(`duplicate argument ${flag}`);
    opts.set(flag, value);
  }
  for (const flag of required) {
    if (!opts.has(flag)) throw new Error(`required argument ${flag} is missing`);
  }
  const option = (flag: string) => opts.get(flag)!;

  // The tag decides the channel: `v` tags are stable releases, `qa-` tags nightly QA builds.
  const tag = option("--tag");
  const channel = tagChannel(tag);
  const version = tagVersion(tag, channel);
  const { bases, targets } = buildScope(opts);
  const assets = option("--assets");
  const given = opts.get("--public-key");
  if (given !== undefined) checkPublicKey(given);
  // Without --public-key, nightly payloads verify against the pinned nightly key, never production.
  const key = given ?? (channel === "nightly" ? NIGHTLY_PUBLIC_KEY : undefined);
  if (command === "build") {
    if (version !== option("--version")) {
      throw new Error(
        channel === "stable"
          ? "--tag must be exactly v followed by --version"
          : "--tag must be exactly qa- followed by --version",
      );
    }
    const date = option("--published-at");
    if (parseRfc3339Ms(date) === null) {
      throw new Error("--published-at must be an RFC3339 timestamp");
    }
    const manifest = await build(bases, tag, version, channel, date, assets, key, targets);
    const path = option("--out");
    const json = serializeManifest(manifest);
    if (Buffer.byteLength(json) > MAX_MANIFEST_BYTES) {
      throw fileError(path, "The Noli updater manifest exceeds the download limit.");
    }
    await NodeFSP.writeFile(path, json).catch((error) => {
      throw fileError(path, error);
    });
  } else {
    const path = option("--manifest");
    const bytes = await readBounded(path, MAX_MANIFEST_BYTES);
    let manifest: UpdateManifest;
    try {
      manifest = parseManifest(bytes);
      checkManifestBinding(manifest, tag, version, channel);
    } catch (error) {
      throw fileError(path, error);
    }
    await verify(bases, tag, version, manifest, assets, key, targets);
  }
  return null;
}

function buildScope(opts: ReadonlyMap<string, string>): {
  bases: FeedBases;
  targets: ReadonlyArray<UpdateTarget>;
} {
  let targets = SHIPPED_TARGETS;
  const list = opts.get("--targets");
  if (list !== undefined) {
    const keys = list.split(",");
    if (!keys.every(isUpdateTarget) || new Set(keys).size !== keys.length) {
      throw new Error(`--targets must list distinct update targets: ${UPDATE_TARGETS.join(", ")}`);
    }
    targets = keys;
  }
  const target = opts.get("--qualification-target");
  const web = opts.get("--qualification-web");
  if (target === undefined && web === undefined) return { bases: DEFAULT_FEED_BASES, targets };
  if (target === undefined || web === undefined) {
    throw new Error("--qualification-target and --qualification-web are required together");
  }
  const key = opts.get("--public-key");
  if (key === undefined)
    throw new Error("Qualification requires an explicit throwaway --public-key");
  if (isProductionPublicKey(key)) {
    throw new Error("Qualification may not use the production public key");
  }
  if (isNightlyPublicKey(key)) {
    throw new Error("Qualification may not use the nightly public key");
  }
  let url: URL;
  try {
    url = new URL(web);
  } catch {
    throw new Error("Invalid qualification web URL");
  }
  if (
    (url.protocol !== "http:" && url.protocol !== "https:") ||
    url.hostname !== "127.0.0.1" ||
    url.username !== "" ||
    url.password !== "" ||
    web.includes("?") ||
    web.includes("#")
  ) {
    throw new Error("Qualification requires a loopback HTTP(S) web base");
  }
  if (!isUpdateTarget(target)) throw new Error("Unsupported qualification target");
  // A release publishes every target; a qualification feed carries only the one it tests.
  return {
    bases: { api: DEFAULT_FEED_BASES.api, web: url.href.replace(/\/+$/, "") },
    targets: [target],
  };
}

async function build(
  bases: FeedBases,
  tag: string,
  version: string,
  channel: UpdateChannel,
  date: string,
  directory: string,
  key: string | undefined,
  enabled: ReadonlyArray<UpdateTarget>,
): Promise<UpdateManifest> {
  const names = new Map(UPDATE_TARGETS.map((target) => [targetAssetName(target, version), target]));
  const present = new Set<UpdateTarget>();
  const entries = await NodeFSP.readdir(directory).catch((error) => {
    throw fileError(directory, error);
  });
  for (const name of entries) {
    const target = names.get(name);
    if (target !== undefined) {
      present.add(target);
    } else if (UPDATE_TARGETS.some((candidate) => targetAssetVersion(candidate, name) !== null)) {
      throw new Error(`updater payload ${name} does not match --version ${version}`);
    }
  }
  const urls = feedUrls(bases);
  const platforms: Record<string, UpdatePlatform> = {};
  // A release also holds packages that nothing updates to by itself, such as the Windows installer.
  for (const target of UPDATE_TARGETS.filter((candidate) => enabled.includes(candidate))) {
    const name = targetAssetName(target, version);
    if (!present.has(target)) throw new Error(`missing updater payload ${name}`);
    const signaturePath = NodePath.join(directory, `${name}.sig`);
    const wrapped = await readBounded(signaturePath, MAX_MANIFEST_BYTES);
    let signature: string;
    try {
      signature = new TextDecoder("utf-8", { fatal: true }).decode(wrapped);
      checkSignatureEncoding(signature);
    } catch (error) {
      throw fileError(signaturePath, error);
    }
    const path = NodePath.join(directory, name);
    const { size, sha256 } = await inspectPayload(path, target, key, signature, version, name);
    platforms[target] = { url: urls.asset(tag, name), signature, name, size, sha256 };
  }
  return {
    version,
    notes: urls.releasePage(tag),
    pub_date: date,
    platforms,
    noli: { schema: MANIFEST_SCHEMA, repository: UPDATE_REPOSITORY, tag, channel },
  };
}

async function verify(
  bases: FeedBases,
  tag: string,
  version: string,
  manifest: UpdateManifest,
  directory: string,
  key: string | undefined,
  targets: ReadonlyArray<UpdateTarget>,
): Promise<void> {
  if (Object.keys(manifest.platforms).length !== targets.length) {
    throw new Error("manifest must contain exactly the updater targets");
  }
  for (const target of targets) {
    const platform = manifest.platforms[target];
    if (platform === undefined) throw new Error(`manifest is missing updater target ${target}`);
    try {
      checkPlatform(target, platform, tag, version, bases);
    } catch (error) {
      throw new Error(`${target}: ${(error as Error).message}`, { cause: error });
    }
    const path = NodePath.join(directory, platform.name);
    try {
      checkSignatureEncoding(platform.signature);
    } catch (error) {
      throw fileError(path, error);
    }
    await inspectPayload(path, target, key, platform.signature, version, platform.name, platform);
  }
}

/**
 * Checks the package header and byte limits, then hashes and verifies the prehashed minisign
 * signature in one pass. In build mode the size and digest become the manifest's claims.
 */
async function inspectPayload(
  path: string,
  target: UpdateTarget,
  key: string | undefined,
  signature: string,
  version: string,
  name: string,
  expected?: UpdatePlatform,
): Promise<{ readonly size: number; readonly sha256: string }> {
  try {
    await using file = await NodeFSP.open(path, "r");
    const stat = await file.stat();
    if (!stat.isFile()) throw new Error("not a regular payload file");
    // The verifier refuses oversized and mismatched sizes as it streams.
    const chunk = Buffer.alloc(64 * 1024);
    let { bytesRead: position } = await file.read(chunk, 0, 64, 0);
    checkPackage(target, chunk.subarray(0, position));
    const verifier = createPayloadVerifier(expected ?? { name, signature }, version, key);
    verifier.update(chunk.subarray(0, position));
    for (;;) {
      const { bytesRead } = await file.read(chunk, 0, chunk.length, position);
      if (bytesRead === 0) break;
      position += bytesRead;
      verifier.update(chunk.subarray(0, bytesRead));
    }
    return verifier.finish();
  } catch (error) {
    throw fileError(path, error);
  }
}

async function readBounded(path: string, max: number): Promise<Buffer> {
  try {
    await using file = await NodeFSP.open(path, "r");
    const buffer = Buffer.alloc(max + 1);
    let length = 0;
    for (;;) {
      const { bytesRead } = await file.read(buffer, length, buffer.length - length, null);
      if (bytesRead === 0) break;
      length += bytesRead;
      if (length > max) throw new Error("file exceeds the metadata size limit");
    }
    return buffer.subarray(0, length);
  } catch (error) {
    throw fileError(path, error);
  }
}

if (import.meta.main) {
  run(process.argv.slice(2)).then(
    (output) => {
      if (output !== null) process.stdout.write(`${output}\n`);
    },
    (error: unknown) => {
      process.stderr.write(
        `update-manifest: ${error instanceof Error ? error.message : String(error)}\n`,
      );
      process.exitCode = 1;
    },
  );
}
