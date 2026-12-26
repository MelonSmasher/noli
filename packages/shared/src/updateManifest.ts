// oxlint-disable effecttsgo/node-builtin-import -- Ed25519 and SHA-256 come from node:crypto in the desktop main process and release scripts.
/**
 * Release discovery and payload verification for desktop and headless updates: a port of Noli's
 * `crates/noli-update-manifest`. Every refusal throws `UpdateManifestError`.
 */
import * as NodeCrypto from "node:crypto";

// Electron's BoringSSL has no BLAKE2b-512, which minisign's prehashed mode needs.
import { blake2b } from "@noble/hashes/blake2";
import * as Schema from "effect/Schema";

export const UPDATE_REPOSITORY = "MelonSmasher/noli";
export const MANIFEST_ASSET = "noli-updater.json";
export const MANIFEST_SCHEMA = 1;
export const MAX_RELEASE_JSON_BYTES = 4 * 1024 * 1024;
export const MAX_MANIFEST_BYTES = 256 * 1024;
export const MAX_PAYLOAD_BYTES = 1024 * 1024 * 1024;
/** Production minisign public key in Tauri's base64 wrapping. */
export const PRODUCTION_PUBLIC_KEY =
  "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDQ0QTJCMkJDNjc3NTU1QjIKUldTeVZYVm52TEtpUk84YXlhQUpYZ2dkYXQ3WlJKUmtlTVR1MnhZTG9JNld2bmtodldwSGd1REwK";
/** The key QA builds are signed with (key id 3A0C0877F8F04881); only nightly installs trust it. */
export const NIGHTLY_PUBLIC_KEY =
  "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDNBMEMwODc3RjhGMDQ4ODEKUldTQlNQRDRkd2dNT3YxcEtEbjhTZERLL2ZibS96N0t2YUZJVWM3ZnN6QXZLVFRmZmFmUVFqYTUK";

/** Stable installs update from `v` releases; nightly (QA) installs only from `qa-` prereleases. */
export type UpdateChannel = "stable" | "nightly";
const TAG_PREFIX: Record<UpdateChannel, string> = { stable: "v", nightly: "qa-" };

export const UPDATE_TARGETS = [
  "linux-x86_64-appimage",
  "linux-aarch64-appimage",
  "darwin-aarch64-app",
  "darwin-x86_64-app",
  "windows-x86_64-nsis",
  // Headless installs: the server archives `scripts/build-cli-archive.ts` writes.
  "linux-x86_64-server",
  "linux-aarch64-server",
  "darwin-aarch64-server",
  "darwin-x86_64-server",
] as const;
export type UpdateTarget = (typeof UPDATE_TARGETS)[number];

/** The payload name around its version. */
const ASSET_NAME: Record<UpdateTarget, readonly [prefix: string, suffix: string]> = {
  "linux-x86_64-appimage": ["Noli_", "_amd64.AppImage"],
  "linux-aarch64-appimage": ["Noli_", "_aarch64.AppImage"],
  "darwin-aarch64-app": ["Noli_", "_aarch64.app.tar.gz"],
  "darwin-x86_64-app": ["Noli_", "_x86_64.app.tar.gz"],
  "windows-x86_64-nsis": ["Noli_", "_x64-setup.exe"],
  "linux-x86_64-server": ["noli-", "-linux-x64.tar.gz"],
  "linux-aarch64-server": ["noli-", "-linux-arm64.tar.gz"],
  "darwin-aarch64-server": ["noli-", "-darwin-arm64.tar.gz"],
  "darwin-x86_64-server": ["noli-", "-darwin-x64.tar.gz"],
};

export function isUpdateTarget(key: string): key is UpdateTarget {
  return (UPDATE_TARGETS as ReadonlyArray<string>).includes(key);
}

export function targetAssetName(target: UpdateTarget, version: string): string {
  const [prefix, suffix] = ASSET_NAME[target];
  return `${prefix}${version}${suffix}`;
}

/** The version in a payload name of `target`, or null when `name` is not one. */
export function targetAssetVersion(target: UpdateTarget, name: string): string | null {
  const [prefix, suffix] = ASSET_NAME[target];
  return name.length > prefix.length + suffix.length &&
    name.startsWith(prefix) &&
    name.endsWith(suffix)
    ? name.slice(prefix.length, -suffix.length)
    : null;
}

/** The target for this process, named as Node names systems and CPUs. */
export function currentUpdateTarget(
  platform: string,
  arch: string,
  installer: "appimage" | "app" | "nsis" | "server",
): UpdateTarget | null {
  switch (`${platform}/${arch}/${installer}`) {
    case "linux/x64/appimage":
      return "linux-x86_64-appimage";
    case "linux/arm64/appimage":
      return "linux-aarch64-appimage";
    case "darwin/arm64/app":
      return "darwin-aarch64-app";
    case "darwin/x64/app":
      return "darwin-x86_64-app";
    case "win32/x64/nsis":
      return "windows-x86_64-nsis";
    case "linux/x64/server":
      return "linux-x86_64-server";
    case "linux/arm64/server":
      return "linux-aarch64-server";
    case "darwin/arm64/server":
      return "darwin-aarch64-server";
    case "darwin/x64/server":
      return "darwin-x86_64-server";
    default:
      return null;
  }
}

export interface FeedBases {
  readonly api: string;
  readonly web: string;
}

export const DEFAULT_FEED_BASES: FeedBases = {
  api: "https://api.github.com",
  web: "https://github.com",
};

export interface FeedUrls {
  readonly latestRelease: string;
  /** The newest releases, prereleases included, newest created first. */
  readonly releases: string;
  readonly releasePage: (tag: string) => string;
  readonly asset: (tag: string, name: string) => string;
}

export function feedUrls(bases: FeedBases = DEFAULT_FEED_BASES): FeedUrls {
  const api = bases.api.replace(/\/+$/, "");
  const web = bases.web.replace(/\/+$/, "");
  return {
    latestRelease: `${api}/repos/${UPDATE_REPOSITORY}/releases/latest`,
    releases: `${api}/repos/${UPDATE_REPOSITORY}/releases?per_page=100`,
    releasePage: (tag) => `${web}/${UPDATE_REPOSITORY}/releases/tag/${tag}`,
    asset: (tag, name) => `${web}/${UPDATE_REPOSITORY}/releases/download/${tag}/${name}`,
  };
}

const ERROR_MESSAGES = {
  // Discovery.
  draft: "The latest Noli release is a draft; wait until it is published.",
  prerelease: "The latest Noli release is a prerelease, not a stable update.",
  not_prerelease: "A Noli nightly build must be published as a prerelease.",
  invalid_tag: "The Noli release tag must be v followed by a stable version such as v1.2.3.",
  nightly_tag:
    "The Noli nightly tag must be qa- followed by a nightly version such as qa-1.2.3-nightly.20261221.1.",
  release_url: "The Noli release page is not at the expected repository and tag URL.",
  manifest_too_large: "The Noli updater manifest exceeds the download limit.",
  manifest_json: "The Noli updater manifest is invalid",
  manifest_binding:
    "The Noli updater manifest does not match the release's tag, version and channel.",
  publication_date: "The Noli updater manifest publication date is not RFC3339.",
  missing_target: "This release has no exact updater payload for this install target.",
  asset_name: "The Noli updater payload filename does not match its release version and target.",
  asset_url: "The Noli updater asset is not at the expected tag-scoped URL.",
  missing_asset: "The Noli updater payload is missing from the release assets.",
  duplicate_asset: "The Noli release contains duplicate updater assets.",
  asset_not_uploaded: "The Noli updater asset has not been uploaded yet.",
  asset_size_mismatch: "The Noli updater payload size does not match the GitHub release asset.",
  payload_too_large: "The Noli updater payload exceeds the download limit.",
  invalid_digest: "The Noli updater payload checksum must be 64 lowercase hexadecimal characters.",
  invalid_signature: "The Noli updater payload signature is not valid base64.",
  // GitHub release JSON; Noli refuses it in the desktop crate.
  release_json: "The Noli release metadata is invalid",
  release_too_large: "The Noli release metadata exceeds the download limit.",
  invalid_version: "The version is not a valid semantic version.",
  // Verification.
  size_mismatch:
    "The download size does not match the release manifest. Download the update again.",
  digest_mismatch:
    "The download checksum does not match the release manifest. Download the update again.",
  public_key: "The configured Noli updater public key is invalid.",
  signature_encoding:
    "The Noli updater signature could not be decoded. Get the update from the official release page.",
  signature:
    "The Noli updater signature did not verify with the configured key. Get the update from the official release page.",
  unsupported_legacy_mode:
    "The Noli updater signature uses legacy minisign mode, which cannot be verified while streaming.",
  signed_version: "The version in the signed payload does not match the offered version.",
  signed_file: "The filename in the signed payload does not match the offered asset.",
  // Package.
  truncated: "The updater payload header is truncated; download the complete file.",
  app_image: "The updater payload is not a 64-bit little-endian AppImage (type 2).",
  architecture: "The AppImage architecture does not match this update target.",
  gzip: "The updater package is not a gzip archive.",
  windows_exe: "The Windows updater package is not an MZ executable.",
} as const;

export type UpdateManifestErrorCode = keyof typeof ERROR_MESSAGES;

export class UpdateManifestError extends Schema.TaggedError<UpdateManifestError>()(
  "UpdateManifestError",
  {
    code: Schema.Literals(
      Object.keys(ERROR_MESSAGES) as [UpdateManifestErrorCode, ...UpdateManifestErrorCode[]],
    ),
    message: Schema.String,
  },
) {}

const fail = (code: UpdateManifestErrorCode, detail?: string): never => {
  const message = ERROR_MESSAGES[code];
  throw new UpdateManifestError({
    code,
    message: detail === undefined ? message : `${message}: ${detail}`,
  });
};

// Semantic versions, parsed as strictly as Rust's `semver` crate.

interface Semver {
  readonly major: bigint;
  readonly minor: bigint;
  readonly patch: bigint;
  readonly pre: ReadonlyArray<string>;
  readonly build: ReadonlyArray<string>;
}

const U64_MAX = (1n << 64n) - 1n;
const NUMERIC = /^(?:0|[1-9][0-9]*)$/;
const IDENTIFIER = /^[0-9A-Za-z-]+$/;

function parseSemver(value: string): Semver | null {
  const match = /^([^.+-]*)\.([^.+-]*)\.([^+-]*)(?:-([^+]*))?(?:\+(.*))?$/.exec(value);
  if (!match) return null;
  const numbers: bigint[] = [];
  for (const part of [match[1]!, match[2]!, match[3]!]) {
    if (!NUMERIC.test(part)) return null;
    const number = BigInt(part);
    if (number > U64_MAX) return null;
    numbers.push(number);
  }
  const identifiers = (text: string | undefined, numericLeadingZero: boolean) => {
    if (text === undefined) return [];
    const parts = text.split(".");
    for (const part of parts) {
      if (!IDENTIFIER.test(part)) return null;
      if (numericLeadingZero && /^[0-9]+$/.test(part) && !NUMERIC.test(part)) return null;
    }
    return parts;
  };
  const pre = identifiers(match[4], true);
  const build = identifiers(match[5], false);
  if (!pre || !build) return null;
  return { major: numbers[0]!, minor: numbers[1]!, patch: numbers[2]!, pre, build };
}

function comparePrerelease(a: ReadonlyArray<string>, b: ReadonlyArray<string>): number {
  // A release (no pre-release identifiers) outranks any pre-release of the same version.
  if (a.length === 0 || b.length === 0) return a.length === b.length ? 0 : a.length === 0 ? 1 : -1;
  for (let index = 0; index < Math.min(a.length, b.length); index++) {
    const left = a[index]!;
    const right = b[index]!;
    if (left === right) continue;
    const leftNumeric = /^[0-9]+$/.test(left);
    const rightNumeric = /^[0-9]+$/.test(right);
    if (leftNumeric && rightNumeric) return BigInt(left) < BigInt(right) ? -1 : 1;
    if (leftNumeric !== rightNumeric) return leftNumeric ? -1 : 1;
    return left < right ? -1 : 1;
  }
  return Math.sign(a.length - b.length);
}

function precedence(a: Semver, b: Semver): number {
  for (const key of ["major", "minor", "patch"] as const) {
    if (a[key] !== b[key]) return a[key] < b[key] ? -1 : 1;
  }
  return comparePrerelease(a.pre, b.pre);
}

function requireSemver(value: string): Semver {
  return parseSemver(value) ?? fail("invalid_version", JSON.stringify(value));
}

/** Semantic-version precedence (build metadata ignored): negative, zero or positive. */
export function compareVersions(a: string, b: string): number {
  return precedence(requireSemver(a), requireSemver(b));
}

function isStableVersion(value: string): boolean {
  const version = parseSemver(value);
  return version !== null && version.pre.length === 0 && version.build.length === 0;
}

/** A QA build's version, `X.Y.Z-nightly.YYYYMMDD.N`, as qa.yml stamps it. */
export function isNightlyVersion(value: string): boolean {
  const version = parseSemver(value);
  return (
    version !== null &&
    version.build.length === 0 &&
    version.pre.length === 3 &&
    version.pre[0] === "nightly" &&
    /^\d{8}$/.test(version.pre[1]!) &&
    /^\d+$/.test(version.pre[2]!)
  );
}

/** The channel a running build updates on: nightly for a QA build, stable for anything else. */
export function updateChannelOf(version: string): UpdateChannel {
  return isNightlyVersion(version) ? "nightly" : "stable";
}

const channelVersion = (version: string, channel: UpdateChannel) =>
  channel === "stable" ? isStableVersion(version) : isNightlyVersion(version);

/**
 * The version a release tag names: `v` and a stable version, or for the nightly channel `qa-` and
 * a nightly version.
 */
export function tagVersion(tag: string, channel: UpdateChannel = "stable"): string {
  const prefix = TAG_PREFIX[channel];
  const version = tag.startsWith(prefix) ? tag.slice(prefix.length) : null;
  if (version === null || !channelVersion(version, channel)) {
    return fail(channel === "stable" ? "invalid_tag" : "nightly_tag");
  }
  return version;
}

/** The channel a release tag belongs to, by its prefix. */
export function tagChannel(tag: string): UpdateChannel {
  return tag.startsWith(TAG_PREFIX.nightly) ? "nightly" : "stable";
}

// RFC3339, as the `time` crate parses it.

function daysInMonth(year: number, month: number): number {
  if (month === 2) return year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0) ? 29 : 28;
  return [4, 6, 9, 11].includes(month) ? 30 : 31;
}

// Howard Hinnant's days_from_civil and civil_from_days, proleptic Gregorian, day 0 = 1970-01-01.
function daysFromCivil(year: number, month: number, day: number): number {
  const y = month <= 2 ? year - 1 : year;
  const era = Math.floor(y / 400);
  const yearOfEra = y - era * 400;
  const dayOfYear = Math.floor((153 * (month > 2 ? month - 3 : month + 9) + 2) / 5) + day - 1;
  const dayOfEra =
    yearOfEra * 365 + Math.floor(yearOfEra / 4) - Math.floor(yearOfEra / 100) + dayOfYear;
  return era * 146097 + dayOfEra - 719468;
}

function dayOfMonth(days: number): number {
  const z = days + 719468;
  const dayOfEra = z - Math.floor(z / 146097) * 146097;
  const yearOfEra = Math.floor(
    (dayOfEra -
      Math.floor(dayOfEra / 1460) +
      Math.floor(dayOfEra / 36524) -
      Math.floor(dayOfEra / 146096)) /
      365,
  );
  const dayOfYear =
    dayOfEra - (365 * yearOfEra + Math.floor(yearOfEra / 4) - Math.floor(yearOfEra / 100));
  const monthIndex = Math.floor((5 * dayOfYear + 2) / 153);
  return dayOfYear - Math.floor((153 * monthIndex + 2) / 5) + 1;
}

/** Milliseconds since the epoch for an RFC3339 timestamp, or null when it is not one. */
export function parseRfc3339Ms(value: string): number | null {
  // The `time` crate accepts any single byte between the date and the time.
  const match =
    /^(\d{4})-(\d{2})-(\d{2})[^\u0080-\uffff](\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?(?:[Zz]|([+-])(\d{2}):(\d{2}))$/.exec(
      value,
    );
  if (!match) return null;
  const [year, month, day, hour, minute, second] = match.slice(1, 7).map(Number) as [
    number,
    number,
    number,
    number,
    number,
    number,
  ];
  if (month < 1 || month > 12 || day < 1 || day > daysInMonth(year, month)) return null;
  if (hour > 23 || minute > 59 || second > 60) return null;
  const offsetHours = match[9] === undefined ? 0 : Number(match[9]);
  const offsetMinutes = match[10] === undefined ? 0 : Number(match[10]);
  if (offsetHours > 23 || offsetMinutes > 59) return null;
  const offsetSeconds = (match[8] === "-" ? -1 : 1) * (offsetHours * 3600 + offsetMinutes * 60);
  const seconds =
    daysFromCivil(year, month, day) * 86400 +
    hour * 3600 +
    minute * 60 +
    Math.min(second, 59) -
    offsetSeconds;
  let nanos = Number((match[7] ?? "").slice(0, 9).padEnd(9, "0"));
  if (second === 60) {
    // A leap second stands in as 23:59:59.999999999 UTC on the last day of a month.
    const secondOfDay = seconds - Math.floor(seconds / 86400) * 86400;
    if (secondOfDay !== 86399 || dayOfMonth(Math.floor(seconds / 86400) + 1) !== 1) return null;
    nanos = 999_999_999;
  }
  return Number((BigInt(seconds) * 1_000_000_000n + BigInt(nanos)) / 1_000_000n);
}

// JSON read as strictly as serde_json reads Noli's structs.

class JsonFloat {
  readonly value: number;
  constructor(value: number) {
    this.value = value;
  }
}

type JsonValue =
  | null
  | boolean
  | number
  | bigint
  | JsonFloat
  | string
  | ReadonlyArray<JsonValue>
  | { readonly [key: string]: JsonValue };

/** A refused JSON document or field; `duplicatePath` names the object holding a repeated key. */
class JsonReadError extends Schema.TaggedError<JsonReadError>()("JsonReadError", {
  message: Schema.String,
  duplicatePath: Schema.optional(Schema.String),
}) {}
const isJsonReadError = Schema.is(JsonReadError);

/** Parses JSON, refusing duplicate object keys and lone surrogates as serde_json does. */
function parseStrictJson(text: string): JsonValue {
  let at = 0;
  const syntax = (what: string): never => {
    throw new JsonReadError({ message: `${what} at character ${at}` });
  };
  const space = () => {
    while (at < text.length && " \t\n\r".includes(text[at]!)) at++;
  };
  const string = (): string => {
    at++;
    let out = "";
    for (;;) {
      if (at >= text.length) syntax("unterminated string");
      const char = text.charCodeAt(at);
      if (char === 0x22) {
        at++;
        return out;
      }
      if (char < 0x20) syntax("control character in string");
      if (char !== 0x5c) {
        out += text[at++];
        continue;
      }
      const escape = text[at + 1];
      at += 2;
      const simple = {
        '"': '"',
        "\\": "\\",
        "/": "/",
        b: "\b",
        f: "\f",
        n: "\n",
        r: "\r",
        t: "\t",
      }[escape ?? ""];
      if (simple !== undefined) {
        out += simple;
        continue;
      }
      if (escape !== "u") syntax("invalid escape");
      const unit = () => {
        const hex = text.slice(at, at + 4);
        if (!/^[0-9a-fA-F]{4}$/.test(hex)) syntax("invalid unicode escape");
        at += 4;
        return Number.parseInt(hex, 16);
      };
      const first = unit();
      if (first >= 0xdc00 && first <= 0xdfff) syntax("lone trailing surrogate");
      if (first >= 0xd800 && first <= 0xdbff) {
        if (text.slice(at, at + 2) !== "\\u") syntax("lone leading surrogate");
        at += 2;
        const second = unit();
        if (second < 0xdc00 || second > 0xdfff) syntax("lone leading surrogate");
        out += String.fromCharCode(first, second);
      } else {
        out += String.fromCharCode(first);
      }
    }
  };
  const value = (path: string): JsonValue => {
    space();
    const char = text[at];
    if (char === "{") {
      at++;
      const object: Record<string, JsonValue> = Object.create(null);
      space();
      if (text[at] === "}") {
        at++;
        return object;
      }
      for (;;) {
        space();
        if (text[at] !== '"') syntax("expected object key");
        const key = string();
        if (Object.hasOwn(object, key)) {
          throw new JsonReadError({ message: `duplicate field \`${key}\``, duplicatePath: path });
        }
        space();
        if (text[at++] !== ":") syntax("expected `:`");
        object[key] = value(`${path}/${key}`);
        space();
        const next = text[at++];
        if (next === "}") return object;
        if (next !== ",") syntax("expected `,` or `}`");
      }
    }
    if (char === "[") {
      at++;
      const array: JsonValue[] = [];
      space();
      if (text[at] === "]") {
        at++;
        return array;
      }
      for (;;) {
        array.push(value(`${path}/${array.length}`));
        space();
        const next = text[at++];
        if (next === "]") return array;
        if (next !== ",") syntax("expected `,` or `]`");
      }
    }
    if (char === '"') return string();
    for (const [word, result] of [
      ["true", true],
      ["false", false],
      ["null", null],
    ] as const) {
      if (text.startsWith(word, at)) {
        at += word.length;
        return result;
      }
    }
    NUMBER.lastIndex = at;
    const number = NUMBER.exec(text);
    if (!number) return syntax("expected value");
    at += number[0].length;
    if (number[1] !== undefined || number[2] !== undefined) {
      return new JsonFloat(Number(number[0]));
    }
    const integer = BigInt(number[0]);
    return Number.isSafeInteger(Number(integer)) ? Number(integer) : integer;
  };
  const result = value("");
  space();
  if (at !== text.length) syntax("trailing characters");
  return result;
}

const NUMBER = /-?(?:0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?/y;

const utf8 = new TextDecoder("utf-8", { fatal: true });

function decodeJsonText(input: string | Uint8Array): string {
  return typeof input === "string" ? input : utf8.decode(input);
}

function byteLength(input: string | Uint8Array): number {
  return typeof input === "string" ? Buffer.byteLength(input, "utf8") : input.byteLength;
}

const refuse = (message: string): never => {
  throw new JsonReadError({ message });
};

type JsonObject = { readonly [key: string]: unknown };

function object(value: unknown, what: string): JsonObject {
  if (
    value === null ||
    typeof value !== "object" ||
    Array.isArray(value) ||
    value instanceof JsonFloat
  ) {
    refuse(`invalid type for ${what}, expected a map`);
  }
  return value as JsonObject;
}

function field(source: JsonObject, key: string): unknown {
  if (!Object.hasOwn(source, key)) refuse(`missing field \`${key}\``);
  return source[key];
}

function stringField(source: JsonObject, key: string): string {
  const value = field(source, key);
  if (typeof value !== "string") return refuse(`invalid type for \`${key}\`, expected a string`);
  return value;
}

function boolField(source: JsonObject, key: string): boolean {
  const value = field(source, key);
  if (typeof value !== "boolean") return refuse(`invalid type for \`${key}\`, expected a boolean`);
  return value;
}

function unsignedField(source: JsonObject, key: string, max: bigint): number {
  const value = field(source, key);
  const integer =
    typeof value === "bigint"
      ? value
      : typeof value === "number" && Number.isSafeInteger(value)
        ? BigInt(value)
        : null;
  if (integer === null) return refuse(`invalid type for \`${key}\`, expected an unsigned integer`);
  if (integer < 0n || integer > max) refuse(`\`${key}\` is out of range`);
  return Number(integer);
}

export interface GithubAsset {
  readonly name: string;
  readonly size: number;
  readonly state: string;
  readonly browserDownloadUrl: string;
}

export interface GithubRelease {
  readonly tagName: string;
  readonly draft: boolean;
  readonly prerelease: boolean;
  readonly htmlUrl: string;
  readonly publishedAt: string | null;
  readonly assets: ReadonlyArray<GithubAsset>;
}

/**
 * Reads the subset of GitHub's release JSON that discovery needs; unknown fields are ignored.
 * Takes the response text or bytes (bounded and parsed strictly) or an already parsed value.
 */
export function parseGithubRelease(json: unknown): GithubRelease {
  try {
    let value = json;
    if (typeof json === "string" || json instanceof Uint8Array) {
      if (byteLength(json) > MAX_RELEASE_JSON_BYTES) return fail("release_too_large");
      value = parseStrictJson(decodeJsonText(json));
    }
    const release = object(value, "release");
    const publishedAt = Object.hasOwn(release, "published_at") ? release.published_at : null;
    if (publishedAt !== null && typeof publishedAt !== "string") {
      refuse("invalid type for `published_at`, expected a string");
    }
    const assets = Object.hasOwn(release, "assets") ? release.assets : [];
    if (!Array.isArray(assets)) return refuse("invalid type for `assets`, expected a sequence");
    return {
      tagName: stringField(release, "tag_name"),
      draft: boolField(release, "draft"),
      prerelease: boolField(release, "prerelease"),
      htmlUrl: stringField(release, "html_url"),
      publishedAt: publishedAt as string | null,
      assets: assets.map((entry): GithubAsset => {
        const asset = object(entry, "asset");
        const state = Object.hasOwn(asset, "state") ? stringField(asset, "state") : "";
        return {
          name: stringField(asset, "name"),
          size: unsignedField(asset, "size", U64_MAX),
          state,
          browserDownloadUrl: stringField(asset, "browser_download_url"),
        };
      }),
    };
  } catch (error) {
    if (isJsonReadError(error) || error instanceof TypeError) {
      return fail("release_json", error.message);
    }
    throw error;
  }
}

/** GitHub's release list, read under one byte limit; each entry is read as `parseGithubRelease` reads one. */
export function parseGithubReleases(json: string | Uint8Array): ReadonlyArray<GithubRelease> {
  if (byteLength(json) > MAX_RELEASE_JSON_BYTES) return fail("release_too_large");
  let value: unknown;
  try {
    value = parseStrictJson(decodeJsonText(json));
  } catch (error) {
    if (isJsonReadError(error) || error instanceof TypeError) {
      return fail("release_json", error.message);
    }
    throw error;
  }
  if (!Array.isArray(value)) return fail("release_json", "expected a sequence of releases");
  // An entry is already parsed; a string in the list must not be read as JSON a second time.
  return value.map((entry) =>
    typeof entry === "string"
      ? fail("release_json", "expected a release")
      : parseGithubRelease(entry),
  );
}

/**
 * The QA build a nightly install may be offered: the highest-versioned published prerelease
 * tagged `qa-<nightly version>` that carries a manifest. A build published without one (a
 * manual run off the `qa` branch, which is not signed) never hides a signed one.
 */
export function pickNightlyRelease(releases: ReadonlyArray<GithubRelease>): GithubRelease | null {
  let best: { readonly release: GithubRelease; readonly version: Semver } | null = null;
  for (const release of releases) {
    if (release.draft || !release.prerelease) continue;
    if (!release.tagName.startsWith(TAG_PREFIX.nightly)) continue;
    const name = release.tagName.slice(TAG_PREFIX.nightly.length);
    if (!isNightlyVersion(name)) continue;
    if (!release.assets.some((asset) => asset.name === MANIFEST_ASSET)) continue;
    const version = requireSemver(name);
    if (best === null || precedence(version, best.version) > 0) best = { release, version };
  }
  return best?.release ?? null;
}

function releaseAsset(release: GithubRelease, name: string): GithubAsset | null {
  const matching = release.assets.filter((asset) => asset.name === name);
  if (matching.length > 1) return fail("duplicate_asset");
  return matching[0] ?? null;
}

function checkReleaseAsset(asset: GithubAsset, expectedUrl: string): void {
  if (asset.state !== "uploaded") fail("asset_not_uploaded");
  if (asset.browserDownloadUrl !== expectedUrl) fail("asset_url");
}

export interface NewerRelease {
  readonly tag: string;
  readonly version: string;
  readonly releaseUrl: string;
  readonly publishedMs: number | null;
  /** Null when the manifest is absent and the release can only be opened as a link. */
  readonly manifestUrl: string | null;
}

/** The release this install may be offered, or null when it is not newer than `currentVersion`. */
export function evaluateRelease(
  release: GithubRelease,
  currentVersion: string,
  bases: FeedBases = DEFAULT_FEED_BASES,
  channel: UpdateChannel = "stable",
): NewerRelease | null {
  const current = requireSemver(currentVersion);
  if (release.draft) fail("draft");
  if (channel === "stable" && release.prerelease) fail("prerelease");
  if (channel === "nightly" && !release.prerelease) fail("not_prerelease");
  const version = tagVersion(release.tagName, channel);
  const urls = feedUrls(bases);
  const releaseUrl = urls.releasePage(release.tagName);
  if (release.htmlUrl !== releaseUrl) fail("release_url");
  if (precedence(requireSemver(version), current) <= 0) return null;

  let manifestUrl: string | null = null;
  const asset = releaseAsset(release, MANIFEST_ASSET);
  if (asset) {
    manifestUrl = urls.asset(release.tagName, MANIFEST_ASSET);
    checkReleaseAsset(asset, manifestUrl);
    if (asset.size > MAX_MANIFEST_BYTES) fail("manifest_too_large");
  }
  return {
    tag: release.tagName,
    version,
    releaseUrl,
    publishedMs: release.publishedAt === null ? null : parseRfc3339Ms(release.publishedAt),
    manifestUrl,
  };
}

export interface UpdatePlatform {
  readonly url: string;
  readonly signature: string;
  readonly name: string;
  readonly size: number;
  readonly sha256: string;
}

export interface UpdateManifestBinding {
  readonly schema: number;
  readonly repository: string;
  readonly tag: string;
  readonly channel: string;
}

/** Tauri's static update manifest plus the binding to Noli's release channel. */
export interface UpdateManifest {
  readonly version: string;
  readonly notes: string;
  readonly pub_date: string;
  readonly platforms: { readonly [target: string]: UpdatePlatform };
  readonly noli: UpdateManifestBinding;
}

const U32_MAX = (1n << 32n) - 1n;

function readPlatform(value: unknown): UpdatePlatform {
  const platform = object(value, "platform");
  return {
    url: stringField(platform, "url"),
    signature: stringField(platform, "signature"),
    name: stringField(platform, "name"),
    size: unsignedField(platform, "size", U64_MAX),
    sha256: stringField(platform, "sha256"),
  };
}

/** Parses the manifest's schema: every field required, platform keys unique, schema known. */
export function parseManifest(text: string | Uint8Array): UpdateManifest {
  if (byteLength(text) > MAX_MANIFEST_BYTES) return fail("manifest_too_large");
  try {
    const manifest = object(parseStrictJson(decodeJsonText(text)), "manifest");
    const version = stringField(manifest, "version");
    const notes = stringField(manifest, "notes");
    const pubDate = stringField(manifest, "pub_date");
    const source = object(field(manifest, "platforms"), "`platforms`");
    const platforms = Object.fromEntries(
      Object.keys(source)
        .sort()
        .map((key) => [key, readPlatform(source[key])]),
    );
    const noli = object(field(manifest, "noli"), "`noli`");
    const schema = unsignedField(noli, "schema", U32_MAX);
    if (schema !== MANIFEST_SCHEMA) refuse("unsupported Noli update manifest schema");
    return {
      version,
      notes,
      pub_date: pubDate,
      platforms,
      noli: {
        schema,
        repository: stringField(noli, "repository"),
        tag: stringField(noli, "tag"),
        channel: stringField(noli, "channel"),
      },
    };
  } catch (error) {
    if (isJsonReadError(error) && error.duplicatePath === "/platforms") {
      return fail("manifest_json", "duplicate updater target");
    }
    if (isJsonReadError(error) || error instanceof TypeError) {
      return fail("manifest_json", error.message);
    }
    throw error;
  }
}

/** The manifest's binding to the release: repository, tag, channel, version and date. */
export function checkManifestBinding(
  manifest: UpdateManifest,
  tag: string,
  version: string,
  channel: UpdateChannel = "stable",
): void {
  if (
    manifest.noli.repository !== UPDATE_REPOSITORY ||
    manifest.noli.tag !== tag ||
    manifest.noli.channel !== channel ||
    !channelVersion(manifest.version, channel) ||
    manifest.version !== version
  ) {
    fail("manifest_binding");
  }
  if (parseRfc3339Ms(manifest.pub_date) === null) fail("publication_date");
}

/** Strict standard base64 with padding and no stray bits, as Rust's `STANDARD` engine decodes. */
function decodeBase64(value: string): Uint8Array | null {
  if (!/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(value)) return null;
  const bytes = Buffer.from(value, "base64");
  return bytes.toString("base64") === value ? bytes : null;
}

export function checkPlatform(
  target: UpdateTarget,
  platform: UpdatePlatform,
  tag: string,
  version: string,
  bases: FeedBases = DEFAULT_FEED_BASES,
): void {
  if (platform.name !== targetAssetName(target, version)) fail("asset_name");
  if (platform.url !== feedUrls(bases).asset(tag, platform.name)) fail("asset_url");
  if (platform.size > MAX_PAYLOAD_BYTES) fail("payload_too_large");
  if (!/^[0-9a-f]{64}$/.test(platform.sha256)) fail("invalid_digest");
  if (platform.signature === "" || decodeBase64(platform.signature) === null) {
    fail("invalid_signature");
  }
}

export interface VerifiedOffer {
  /** First 16 bytes of SHA-256 over the tag, target key, digest and signature, NUL-separated. */
  readonly offerId: string;
  readonly target: UpdateTarget;
  readonly platform: UpdatePlatform;
  /** The validated manifest carrying only the selected platform. */
  readonly rawManifest: UpdateManifest;
}

export function selectPayload(
  manifest: UpdateManifest,
  release: GithubRelease,
  candidate: NewerRelease,
  target: UpdateTarget,
  bases: FeedBases = DEFAULT_FEED_BASES,
  channel: UpdateChannel = "stable",
): VerifiedOffer {
  if (
    candidate.tag !== release.tagName ||
    tagVersion(candidate.tag, channel) !== candidate.version
  ) {
    fail("manifest_binding");
  }
  checkManifestBinding(manifest, candidate.tag, candidate.version, channel);
  const platform = Object.hasOwn(manifest.platforms, target)
    ? manifest.platforms[target]!
    : fail("missing_target");
  checkPlatform(target, platform, candidate.tag, candidate.version, bases);
  const asset = releaseAsset(release, platform.name) ?? fail("missing_asset");
  checkReleaseAsset(asset, platform.url);
  if (asset.size !== platform.size) fail("asset_size_mismatch");

  const offerId = NodeCrypto.createHash("sha256")
    .update(`${candidate.tag}\0${target}\0${platform.sha256}\0${platform.signature}`)
    .digest()
    .subarray(0, 16)
    .toString("hex");
  const selected: UpdatePlatform = {
    url: platform.url,
    signature: platform.signature,
    name: platform.name,
    size: platform.size,
    sha256: platform.sha256,
  };
  return {
    offerId,
    target,
    platform: selected,
    rawManifest: { ...manifest, platforms: { [target]: selected } },
  };
}

/** The manifest as Noli's CLI writes it: pretty JSON with a trailing newline. */
export function serializeManifest(manifest: UpdateManifest): string {
  const platforms = Object.fromEntries(
    Object.keys(manifest.platforms)
      .sort()
      .map((key) => {
        const { url, signature, name, size, sha256 } = manifest.platforms[key]!;
        return [key, { url, signature, name, size, sha256 }];
      }),
  );
  const { schema, repository, tag, channel } = manifest.noli;
  return `${JSON.stringify(
    {
      version: manifest.version,
      notes: manifest.notes,
      pub_date: manifest.pub_date,
      platforms,
      noli: { schema, repository, tag, channel },
    },
    null,
    2,
  )}\n`;
}

// Minisign, as `minisign-verify` decodes and verifies it.

interface MinisignKey {
  readonly keyId: Uint8Array;
  readonly key: NodeCrypto.KeyObject;
}

interface MinisignSignature {
  readonly prehashed: boolean;
  readonly keyId: Uint8Array;
  readonly signature: Uint8Array;
  readonly trustedComment: string;
  readonly globalSignature: Uint8Array;
}

const ED25519_SPKI_PREFIX = Buffer.from("302a300506032b6570032100", "hex");

/** Rust's `str::lines`: split on LF, drop one trailing CR per line, no final empty line. */
function rustLines(text: string): string[] {
  if (text === "") return [];
  const lines = text.split("\n");
  if (lines.at(-1) === "") lines.pop();
  return lines.map((line) => (line.endsWith("\r") ? line.slice(0, -1) : line));
}

function unwrapText(wrapped: string): string | null {
  const bytes = decodeBase64(wrapped);
  if (bytes === null) return null;
  try {
    return utf8.decode(bytes);
  } catch {
    return null;
  }
}

function decodePublicKey(wrapped: string): MinisignKey {
  const lines = rustLines(unwrapText(wrapped) ?? fail("public_key"));
  if (lines.length < 2) return fail("public_key");
  const bytes = decodeBase64(lines[1]!);
  if (bytes === null || bytes.length !== 42) return fail("public_key");
  if (bytes[0] !== 0x45 || (bytes[1] !== 0x64 && bytes[1] !== 0x44)) return fail("public_key");
  return {
    keyId: bytes.subarray(2, 10),
    key: NodeCrypto.createPublicKey({
      key: Buffer.concat([ED25519_SPKI_PREFIX, bytes.subarray(10, 42)]),
      format: "der",
      type: "spki",
    }),
  };
}

function decodeSignature(wrapped: string): MinisignSignature {
  const lines = rustLines(unwrapText(wrapped) ?? fail("signature_encoding"));
  if (lines.length < 4) return fail("signature_encoding");
  const signature = decodeBase64(lines[1]!);
  const globalSignature = decodeBase64(lines[3]!);
  const trusted = lines[2]!;
  if (signature === null || signature.length !== 74) return fail("signature_encoding");
  if (globalSignature === null || globalSignature.length !== 64) return fail("signature_encoding");
  if (!trusted.startsWith("trusted comment: ")) return fail("signature_encoding");
  if (signature[0] !== 0x45 || (signature[1] !== 0x64 && signature[1] !== 0x44)) {
    return fail("signature_encoding");
  }
  return {
    prehashed: signature[1] === 0x44,
    keyId: signature.subarray(2, 10),
    signature: signature.subarray(10, 74),
    trustedComment: trusted.slice("trusted comment: ".length),
    globalSignature,
  };
}

function verifyEd25519(message: Uint8Array, key: MinisignKey, signature: MinisignSignature): void {
  const global = Buffer.concat([
    signature.signature,
    Buffer.from(signature.trustedComment, "utf8"),
  ]);
  if (
    !NodeCrypto.verify(null, message, key.key, signature.signature) ||
    !NodeCrypto.verify(null, global, key.key, signature.globalSignature)
  ) {
    fail("signature");
  }
}

// Call only after the global signature has authenticated this comment.
function checkSignedBinding(signature: MinisignSignature, name: string, version: string): void {
  const fields = signature.trustedComment.split("\t");
  const versions = fields.filter((value) => value.startsWith("version:"));
  const signed = versions[0]?.slice("version:".length);
  const unprefixed = signed?.startsWith("v") ? signed.slice(1) : signed;
  if (
    versions.length !== 1 ||
    unprefixed === undefined ||
    parseSemver(unprefixed) === null ||
    unprefixed !== version
  ) {
    fail("signed_version");
  }
  const files = fields.filter((value) => value.startsWith("file:"));
  if (files.length !== 1 || files[0]!.slice("file:".length) !== name) fail("signed_file");
}

/**
 * Verifies a downloaded payload: size, SHA-256, the minisign signature (prehashed or legacy) and
 * the signed comment's binding to the offered version and file name.
 */
export function verifyPayload(
  bytes: Uint8Array,
  platform: UpdatePlatform,
  version: string,
  publicKeyBase64: string = PRODUCTION_PUBLIC_KEY,
): void {
  requireSemver(version);
  if (bytes.byteLength !== platform.size || platform.size > MAX_PAYLOAD_BYTES)
    fail("size_mismatch");
  if (NodeCrypto.createHash("sha256").update(bytes).digest("hex") !== platform.sha256) {
    fail("digest_mismatch");
  }
  const key = decodePublicKey(publicKeyBase64);
  const signature = decodeSignature(platform.signature);
  if (!Buffer.from(key.keyId).equals(signature.keyId)) fail("signature");
  verifyEd25519(signature.prehashed ? blake2b(bytes) : bytes, key, signature);
  checkSignedBinding(signature, platform.name, version);
}

export interface PayloadVerifier {
  readonly update: (chunk: Uint8Array) => void;
  /** Checks the expected size and digest, then the signature and its binding. */
  readonly finish: () => { readonly size: number; readonly sha256: string };
}

/**
 * Streaming `verifyPayload` for prehashed signatures. Without an expected size and digest it
 * reports them, as the release CLI does when it builds a manifest.
 */
export function createPayloadVerifier(
  expected: Pick<UpdatePlatform, "name" | "signature"> &
    Partial<Pick<UpdatePlatform, "size" | "sha256">>,
  version: string,
  publicKeyBase64: string = PRODUCTION_PUBLIC_KEY,
): PayloadVerifier {
  requireSemver(version);
  const key = decodePublicKey(publicKeyBase64);
  const signature = decodeSignature(expected.signature);
  if (!Buffer.from(key.keyId).equals(signature.keyId)) fail("signature");
  if (!signature.prehashed) fail("unsupported_legacy_mode");
  const sha256 = NodeCrypto.createHash("sha256");
  const blake = blake2b.create({});
  let size = 0;
  return {
    update: (chunk) => {
      size += chunk.byteLength;
      if (expected.size !== undefined && size > expected.size) fail("size_mismatch");
      if (size > MAX_PAYLOAD_BYTES) fail("payload_too_large");
      sha256.update(chunk);
      blake.update(chunk);
    },
    finish: () => {
      if (expected.size !== undefined && size !== expected.size) fail("size_mismatch");
      const digest = sha256.digest("hex");
      if (expected.sha256 !== undefined && digest !== expected.sha256) fail("digest_mismatch");
      verifyEd25519(blake.digest(), key, signature);
      checkSignedBinding(signature, expected.name, version);
      return { size, sha256: digest };
    },
  };
}

const keyLine = (value: string) => {
  const text = unwrapText(value);
  return text === null ? undefined : rustLines(text)[1]?.trim();
};

/** Whether a wrapped key is the production key, compared by its key line. */
export function isProductionPublicKey(wrapped: string): boolean {
  const candidate = keyLine(wrapped);
  return candidate !== undefined && candidate === keyLine(PRODUCTION_PUBLIC_KEY);
}

/** Whether a wrapped key is the nightly key, compared by its key line. */
export function isNightlyPublicKey(wrapped: string): boolean {
  const candidate = keyLine(wrapped);
  return candidate !== undefined && candidate === keyLine(NIGHTLY_PUBLIC_KEY);
}

/** Validates a wrapped minisign public key, throwing `public_key` when it is not one. */
export function checkPublicKey(wrapped: string): void {
  decodePublicKey(wrapped);
}

/** Validates a wrapped minisign signature, throwing `signature_encoding` when it is not one. */
export function checkSignatureEncoding(wrapped: string): void {
  decodeSignature(wrapped);
}

const startsWith = (bytes: Uint8Array, prefix: ReadonlyArray<number>) =>
  prefix.every((byte, index) => bytes[index] === byte);

/** Checks the first 64 bytes of a payload for its package magic and, for AppImages, its CPU. */
export function checkPackage(target: UpdateTarget, prefix: Uint8Array): void {
  if (prefix.byteLength < 64) fail("truncated");
  switch (target) {
    case "linux-x86_64-appimage":
    case "linux-aarch64-appimage": {
      if (
        !startsWith(prefix, [0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01]) ||
        !startsWith(prefix.subarray(8), [0x41, 0x49, 0x02])
      ) {
        fail("app_image");
      }
      const machine = prefix[18]! | (prefix[19]! << 8);
      if (machine !== (target === "linux-x86_64-appimage" ? 62 : 183)) fail("architecture");
      return;
    }
    case "darwin-aarch64-app":
    case "darwin-x86_64-app":
    case "linux-x86_64-server":
    case "linux-aarch64-server":
    case "darwin-aarch64-server":
    case "darwin-x86_64-server":
      if (!startsWith(prefix, [0x1f, 0x8b])) fail("gzip");
      return;
    case "windows-x86_64-nsis":
      if (!startsWith(prefix, [0x4d, 0x5a])) fail("windows_exe");
      return;
  }
}
