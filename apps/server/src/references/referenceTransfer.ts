import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

/**
 * Mesh Core relays at most 128 KiB per answer, so a history read crosses machines in chunks of
 * one serialized, SHA-256-named body. The source keeps each body briefly, keyed by its digest.
 */

export const TRANSFER_CHUNK_BYTES = 72 * 1024;
/** The bound on one read's history, as on a prompt. */
export const MAX_TRANSFER_BYTES = 30 * 1024 * 1024;
const MAX_CURSOR_BYTES = 4096;
const CURSOR_PREFIX = "noli-history-transfer-v1:";
const MAX_TRANSFERS = 16;
const TRANSFER_LIFETIME_MS = 120_000;

const ChunkCursor = Schema.fromJsonString(
  Schema.Struct({
    before: Schema.NullOr(Schema.String),
    offset: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
    digest: Schema.NullOr(Schema.String.check(Schema.isPattern(/^[0-9a-f]{64}$/))),
  }),
);
export type ChunkCursor = typeof ChunkCursor.Type;
const decodeCursor = Schema.decodeUnknownOption(ChunkCursor, { onExcessProperty: "error" });
const encodeCursor = Schema.encodeSync(ChunkCursor);

/** The chunk cursor, or none when it would not fit the helper's bound on `before`. */
export const chunkCursor = (cursor: ChunkCursor): Option.Option<string> => {
  const text = `${CURSOR_PREFIX}${encodeCursor(cursor)}`;
  return Buffer.byteLength(text) > MAX_CURSOR_BYTES ? Option.none() : Option.some(text);
};

/** None for an ordinary `before`; some for a chunk cursor, which must then decode and align. */
export const parseChunkCursor = (
  before: string | null | undefined,
): Option.Option<Option.Option<ChunkCursor>> => {
  if (before === null || before === undefined || !before.startsWith(CURSOR_PREFIX)) {
    return Option.none();
  }
  return Option.some(
    decodeCursor(before.slice(CURSOR_PREFIX.length)).pipe(
      Option.filter(
        (cursor) =>
          cursor.offset < MAX_TRANSFER_BYTES &&
          cursor.offset % TRANSFER_CHUNK_BYTES === 0 &&
          (cursor.offset === 0 || cursor.digest !== null),
      ),
    ),
  );
};

export const ReadChunk = Schema.Struct({
  digest: Schema.String.check(Schema.isPattern(/^[0-9a-f]{64}$/)),
  offset: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
  total: Schema.Int.check(
    Schema.isGreaterThanOrEqualTo(1),
    Schema.isLessThanOrEqualTo(MAX_TRANSFER_BYTES),
  ),
  data: Schema.String,
});
export type ReadChunk = typeof ReadChunk.Type;

export const sha256Hex = async (bytes: Uint8Array) =>
  Buffer.from(await globalThis.crypto.subtle.digest("SHA-256", bytes)).toString("hex");

export const chunkOf = (bytes: Uint8Array, digest: string, offset: number): ReadChunk => ({
  digest,
  offset,
  total: bytes.length,
  data: Buffer.from(
    bytes.subarray(offset, Math.min(offset + TRANSFER_CHUNK_BYTES, bytes.length)),
  ).toString("base64"),
});

interface Transfer {
  readonly peer: string;
  readonly before: string | null;
  readonly limit: number | null;
  readonly bytes: Uint8Array;
  readonly expiresAtMs: number;
}

/** Serialized history bodies a destination is fetching in chunks, bounded in count and bytes. */
export class TransferCache {
  readonly #transfers = new Map<string, Transfer & { readonly referenceId: string }>();

  #prune(nowMs: number) {
    for (const [key, transfer] of this.#transfers) {
      if (transfer.expiresAtMs <= nowMs) this.#transfers.delete(key);
    }
  }

  /** False when the cache is full: too many transfers, or too many bytes held. */
  put(referenceId: string, digest: string, transfer: Omit<Transfer, "expiresAtMs">, nowMs: number) {
    this.#prune(nowMs);
    let held = transfer.bytes.length;
    for (const entry of this.#transfers.values()) held += entry.bytes.length;
    if (this.#transfers.size >= MAX_TRANSFERS || held > 2 * MAX_TRANSFER_BYTES) return false;
    this.#transfers.set(`${referenceId}:${digest}`, {
      ...transfer,
      referenceId,
      expiresAtMs: nowMs + TRANSFER_LIFETIME_MS,
    });
    return true;
  }

  get(referenceId: string, digest: string, nowMs: number): Transfer | undefined {
    this.#prune(nowMs);
    return this.#transfers.get(`${referenceId}:${digest}`);
  }

  delete(referenceId: string, digest: string) {
    this.#transfers.delete(`${referenceId}:${digest}`);
  }

  /** A revoked reference's bodies go at once. */
  drop(referenceId: string) {
    for (const [key, transfer] of this.#transfers) {
      if (transfer.referenceId === referenceId) this.#transfers.delete(key);
    }
  }
}
