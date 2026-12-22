/**
 * Model list prices from the publisher's signed benchmark document (port plan §6.5), which usage
 * reads. The build bundles Noli's pinned copy; `BenchmarkFeed.ts` keeps it fresh.
 */
// oxlint-disable-next-line effecttsgo/node-builtin-import -- Ed25519 verification has no Effect API.
import * as NodeCrypto from "node:crypto";

import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

/** Where the publisher's document is fetched from, by the server and by the release build. */
export const BENCHMARK_SOURCE_URL =
  "https://raw.githubusercontent.com/MelonSmasher/model-data/refs/heads/main/models.json";
/** The publisher's Ed25519 key, as Noli pins it. */
export const BENCHMARK_PUBLISHER_KEY_HEX =
  "bc0baa31bf03d846f57bdcf8809f14132ca37a4e3680830e2f4f7b1680729cec";

export const MAX_DOCUMENT_BYTES = 2 * 1024 * 1024;
const MAX_RECORDS = 2048;

/** Labs whose first-party models a harness runs; no other lab's price is read. */
const PRICED_LABS: ReadonlyArray<string> = ["anthropic", "openai", "google"];

/** A first-party model's published list prices in USD per million tokens; null when unpublished. */
export interface FeedPrice {
  readonly model: string;
  readonly inputPerMillion: number | null;
  readonly outputPerMillion: number | null;
  readonly cacheReadPerMillion: number | null;
  readonly cacheWritePerMillion: number | null;
}

export interface BenchmarkSnapshot {
  readonly snapshotId: string;
  /** Every row in the document, priced or not. */
  readonly rowCount: number;
  /** Sorted by model; a model whose rows disagree on price is left out. */
  readonly prices: ReadonlyArray<FeedPrice>;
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

const MAX_PRICE_PER_MILLION = 100_000;

const price = (row: Row, key: string): number | null =>
  row[key] === undefined ? null : metric(row, key, MAX_PRICE_PER_MILLION);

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

/** A model slug without its release date: `claude-opus-4-5-20251101` is `claude-opus-4-5`. */
export const undatedModelOf = (slug: string): string => slug.toLowerCase().replace(/-\d{8}$/u, "");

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
  // null marks a model whose rows disagree on price.
  const prices = new Map<string, FeedPrice | null>();
  for (const raw of rows as ReadonlyArray<Row>) {
    const id = text(raw, "id", 256);
    if (!isIdentifier(id, 256) || ids.has(id)) invalid("benchmark duplicates or invalidates an id");
    ids.add(id);
    const datasetFamily = text(raw, "family", 256);
    const lab = text(raw, "lab", 128);
    const inputPerMillion = price(raw, "inputPrice");
    const outputPerMillion = price(raw, "outputPrice");
    const cacheReadPerMillion = price(raw, "cacheReadPrice");
    const cacheWritePerMillion = price(raw, "cacheWritePrice");
    if (
      PRICED_LABS.includes(lab) &&
      isIdentifier(datasetFamily, 256) &&
      (inputPerMillion !== null || outputPerMillion !== null)
    ) {
      for (const model of upstreamModels(datasetFamily)) {
        const held = prices.get(model);
        prices.set(
          model,
          held === undefined
            ? {
                model,
                inputPerMillion,
                outputPerMillion,
                cacheReadPerMillion,
                cacheWritePerMillion,
              }
            : held?.inputPerMillion === inputPerMillion &&
                held.outputPerMillion === outputPerMillion &&
                held.cacheReadPerMillion === cacheReadPerMillion &&
                held.cacheWritePerMillion === cacheWritePerMillion
              ? held
              : null,
        );
      }
    }
  }
  return {
    snapshotId: `sha256-${NodeCrypto.createHash("sha256").update(bytes).digest("hex")}`,
    rowCount: rows.length,
    prices: [...prices.values()]
      .filter((entry): entry is FeedPrice => entry !== null)
      .toSorted((a, b) => (a.model < b.model ? -1 : a.model > b.model ? 1 : 0)),
  };
}

/** What the release build records beside the bundled document; Noli's `provenance.json`. */
export interface BenchmarkProvenance {
  readonly version: 1;
  readonly source_url: string;
  readonly sha256: string;
  readonly snapshot_id: string;
  readonly public_key_sha256: string;
  readonly signature_algorithm: "Ed25519";
  readonly canonicalization: "js-sorted-keys-v1";
  readonly published_ms: null;
  readonly records: number;
}

export const benchmarkProvenance = (
  snapshot: BenchmarkSnapshot,
  publicKeyHex: string = BENCHMARK_PUBLISHER_KEY_HEX,
): BenchmarkProvenance => ({
  version: 1,
  source_url: BENCHMARK_SOURCE_URL,
  sha256: snapshot.snapshotId.slice("sha256-".length),
  snapshot_id: snapshot.snapshotId,
  public_key_sha256: NodeCrypto.createHash("sha256")
    .update(Buffer.from(publicKeyHex, "hex"))
    .digest("hex"),
  signature_algorithm: "Ed25519",
  canonicalization: "js-sorted-keys-v1",
  published_ms: null,
  records: snapshot.rowCount,
});

/** Decodes the bundled pair: the signed document, and the provenance that pins its SHA-256. */
export function decodeBundledBenchmarks(
  models: Uint8Array,
  provenance: Uint8Array,
  publicKeyHex: string = BENCHMARK_PUBLISHER_KEY_HEX,
): BenchmarkSnapshot {
  const snapshot = decodeBenchmarkDocument(models, publicKeyHex);
  const recorded: unknown = JSON.parse(new TextDecoder().decode(provenance));
  const expected = benchmarkProvenance(snapshot, publicKeyHex);
  if (JSON.stringify(canonical(recorded)) !== JSON.stringify(canonical(expected))) {
    invalid("bundled benchmark provenance does not match its document");
  }
  return snapshot;
}

export class BenchmarkSnapshots extends Context.Service<
  BenchmarkSnapshots,
  { readonly current: Effect.Effect<BenchmarkSnapshot> }
>()("noli/routing/benchmarks/BenchmarkSnapshots") {}

export const layerSnapshot = (snapshot: BenchmarkSnapshot) =>
  Layer.succeed(BenchmarkSnapshots, { current: Effect.succeed(snapshot) });
