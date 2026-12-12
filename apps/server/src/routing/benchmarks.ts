/**
 * Benchmark measurements for Auto model, decoded from the publisher's signed document. No
 * document ships: the publisher states no terms allowing redistribution, so `layer` has no
 * snapshot until the owner decides, and Auto then uses the default selection.
 */
// oxlint-disable-next-line effecttsgo/node-builtin-import -- Ed25519 verification has no Effect API.
import * as NodeCrypto from "node:crypto";

import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

/** Where Noli's snapshot comes from; recorded so the owner can review its terms. */
export const BENCHMARK_SOURCE_URL =
  "https://raw.githubusercontent.com/MelonSmasher/model-data/refs/heads/main/models.json";
/** The publisher's Ed25519 key, as Noli pins it. */
export const BENCHMARK_PUBLISHER_KEY_HEX =
  "bc0baa31bf03d846f57bdcf8809f14132ca37a4e3680830e2f4f7b1680729cec";

const MAX_DOCUMENT_BYTES = 2 * 1024 * 1024;
const MAX_RECORDS = 2048;

/** Labs whose first-party models a harness runs. Other labs' rows stay excluded. */
export type BenchmarkFamily = "anthropic" | "openai" | "gemini";
const LAB_FAMILIES: Readonly<Record<string, BenchmarkFamily>> = {
  anthropic: "anthropic",
  openai: "openai",
  google: "gemini",
};

export type BenchmarkEffort = "low" | "medium" | "high" | "xhigh";
const EFFORTS: ReadonlyArray<string> = ["low", "medium", "high", "xhigh"];

/** One exact measured configuration. `effort` null is the publisher's nonreasoning `none`. */
export interface BenchmarkRecord {
  readonly id: string;
  readonly family: BenchmarkFamily;
  /** The publisher's model id, with and without dots for version separators. */
  readonly upstreamModels: ReadonlyArray<string>;
  readonly effort: BenchmarkEffort | null;
  /** Intelligence index points times 1000; higher is better. */
  readonly intelligenceMilli: number;
  /** Measured benchmark task cost in USD times 1,000,000; not token prices. */
  readonly costPerTaskMicros: number;
  readonly estimated: boolean;
  readonly deprecated: boolean;
}

export interface BenchmarkSnapshot {
  readonly snapshotId: string;
  readonly records: ReadonlyArray<BenchmarkRecord>;
  /** Rows kept out of `records`, and why. */
  readonly exclusions: ReadonlyArray<{ readonly id: string; readonly reason: string }>;
}

export class BenchmarkDocumentError extends Schema.TaggedError<BenchmarkDocumentError>()(
  "BenchmarkDocumentError",
  { detail: Schema.String },
) {
  override get message(): string {
    return this.detail;
  }
}

const invalid = (detail: string): never => {
  throw new BenchmarkDocumentError({ detail });
};

const isIdentifier = (value: string, max: number) =>
  value.length > 0 && value.length <= max && /^[A-Za-z0-9_.:/-]+$/u.test(value);

type Row = Readonly<Record<string, unknown>>;

const text = (row: Row, key: string, max: number): string => {
  const value = row[key];
  return typeof value === "string" &&
    value.length > 0 &&
    value.length <= max &&
    !/\p{Cc}/u.test(value)
    ? value
    : invalid(`benchmark record has invalid or missing ${key}`);
};

const metric = (row: Row, key: string, max: number): number | null => {
  const value = row[key];
  if (value === null) return null;
  return typeof value === "number" && Number.isFinite(value) && value >= 0 && value <= max
    ? value
    : invalid(`benchmark metric ${key} is missing or out of bounds`);
};

const canonical = (value: unknown): unknown =>
  Array.isArray(value)
    ? value.map(canonical)
    : value !== null && typeof value === "object"
      ? Object.fromEntries(
          Object.keys(value)
            .toSorted()
            .map((key) => [key, canonical((value as Row)[key])]),
        )
      : value;

/** Version separators: `gpt-6-1-terra` is also `gpt-6.1-terra`. Only an exact id ever matches. */
const upstreamModels = (datasetFamily: string): ReadonlyArray<string> => {
  const dotted = datasetFamily.replace(/(?<=\d)-(?=\d)/gu, ".");
  return dotted === datasetFamily ? [datasetFamily] : [datasetFamily, dotted];
};

/** Decodes and authenticates a publisher document; throws `BenchmarkDocumentError`. */
export function decodeBenchmarkDocument(
  bytes: Uint8Array,
  publicKeyHex: string = BENCHMARK_PUBLISHER_KEY_HEX,
): BenchmarkSnapshot {
  if (bytes.length > MAX_DOCUMENT_BYTES) invalid("benchmark document exceeds bounds");
  const parsed: unknown = JSON.parse(new TextDecoder().decode(bytes));
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    return invalid("benchmark document must be an object");
  }
  const document = parsed as Row;
  if (Object.keys(document).length !== 2 || !("models" in document)) {
    invalid("benchmark document has unsupported metadata");
  }
  const signature = document.signature as Row | undefined;
  if (signature?.algorithm !== "Ed25519" || typeof signature.value !== "string") {
    return invalid("benchmark signature is absent or not Ed25519");
  }
  const key = NodeCrypto.createPublicKey({
    key: { kty: "OKP", crv: "Ed25519", x: Buffer.from(publicKeyHex, "hex").toString("base64url") },
    format: "jwk",
  });
  const payload = Buffer.from(JSON.stringify(canonical({ models: document.models })), "utf8");
  if (!NodeCrypto.verify(null, payload, key, Buffer.from(signature.value, "base64"))) {
    invalid("benchmark signature verification failed");
  }
  const rows = document.models;
  if (!Array.isArray(rows) || rows.length === 0 || rows.length > MAX_RECORDS) {
    return invalid("benchmark models are empty or exceed bounds");
  }
  const ids = new Set<string>();
  const records: Array<BenchmarkRecord> = [];
  const exclusions: Array<{ id: string; reason: string }> = [];
  for (const raw of rows as ReadonlyArray<Row>) {
    const id = text(raw, "id", 256);
    if (!isIdentifier(id, 256) || ids.has(id)) invalid("benchmark duplicates or invalidates an id");
    ids.add(id);
    const datasetFamily = text(raw, "family", 256);
    const lab = text(raw, "lab", 128);
    const originalEffort = text(raw, "effort", 64);
    for (const flag of ["estimated", "deprecated", "open"]) {
      if (typeof raw[flag] !== "boolean") invalid("benchmark record has invalid flags");
    }
    const intelligence = metric(raw, "intelligence", 1000);
    const cost = metric(raw, "cost", 1_000_000);
    const estimated = raw.estimated === true;
    const deprecated = raw.deprecated === true;
    const effort =
      originalEffort === "none"
        ? null
        : EFFORTS.includes(originalEffort)
          ? (originalEffort as BenchmarkEffort)
          : undefined;
    const family = isIdentifier(datasetFamily, 256) ? LAB_FAMILIES[lab] : undefined;
    const reason = deprecated
      ? "deprecated"
      : estimated
        ? "estimated_measurement"
        : intelligence === null || cost === null
          ? "missing_measurement"
          : effort === undefined
            ? "unsupported_or_ambiguous_effort"
            : family === undefined
              ? "unmapped_exact_identity"
              : undefined;
    if (
      reason !== undefined ||
      family === undefined ||
      effort === undefined ||
      intelligence === null ||
      cost === null
    ) {
      exclusions.push({ id, reason: reason ?? "unmapped_exact_identity" });
      continue;
    }
    records.push({
      id,
      family,
      upstreamModels: upstreamModels(datasetFamily),
      effort,
      intelligenceMilli: Math.round(intelligence * 1000),
      costPerTaskMicros: Math.round(cost * 1_000_000),
      estimated,
      deprecated,
    });
  }
  return {
    snapshotId: `sha256-${NodeCrypto.createHash("sha256").update(bytes).digest("hex")}`,
    records: records.toSorted((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0)),
    exclusions,
  };
}

export class BenchmarkSnapshots extends Context.Service<
  BenchmarkSnapshots,
  { readonly current: Effect.Effect<BenchmarkSnapshot | undefined> }
>()("noli/routing/benchmarks/BenchmarkSnapshots") {}

/** No bundled snapshot: see the module comment. */
const BUNDLED_SNAPSHOT: BenchmarkSnapshot | undefined = undefined;

/** Whether this build can choose a model for Auto; clients offer Auto only then. */
export const autoModelAvailable = BUNDLED_SNAPSHOT !== undefined;

export const layer = Layer.succeed(BenchmarkSnapshots, {
  current: Effect.succeed(BUNDLED_SNAPSHOT),
});

export const layerSnapshot = (snapshot: BenchmarkSnapshot) =>
  Layer.succeed(BenchmarkSnapshots, { current: Effect.succeed(snapshot) });
