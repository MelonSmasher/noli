import { DOCKER_LOG_BYTES_MAX, type DockerLogsChunk } from "@noli/contracts";
import * as Stream from "effect/Stream";

/** Followed output is sent at most this often, so a chatty container costs one message per window. */
const LOG_COALESCE_MS = 250;
/** Raw pieces gathered per message before the window ends. */
const LOG_COALESCE_PIECES = 4096;

/**
 * Splits Docker's multiplexed log framing (an 8-byte header per frame: stream, three zero bytes,
 * big-endian length) into payloads. A frame cut across reads waits in `pending`.
 */
export function demuxDockerLogFrames(
  pending: Uint8Array,
  chunk: Uint8Array,
): { readonly pending: Uint8Array; readonly payloads: ReadonlyArray<Uint8Array> } {
  const bytes = pending.length === 0 ? chunk : Buffer.concat([pending, chunk]);
  const view = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const payloads: Array<Uint8Array> = [];
  let offset = 0;
  while (offset + 8 <= view.length) {
    const size = view.readUInt32BE(offset + 4);
    if (offset + 8 + size > view.length) break;
    if (size > 0) payloads.push(view.subarray(offset + 8, offset + 8 + size));
    offset += 8 + size;
  }
  return { pending: view.subarray(offset), payloads };
}

/** Keeps the end of `text` within `maxBytes`, starting at a line where one is near. */
export function keepDockerLogTail(
  text: string,
  maxBytes: number,
): { readonly text: string; readonly truncated: boolean } {
  const bytes = Buffer.from(text, "utf8");
  if (bytes.length <= maxBytes) return { text, truncated: false };
  const cut = bytes.length - maxBytes;
  const line = bytes.indexOf(0x0a, cut);
  const start = line === -1 || line + 1 >= bytes.length ? cut : line + 1;
  // A start inside a multi-byte character decodes to a replacement character; skip to the next.
  let from = start;
  while (from < bytes.length && (bytes[from]! & 0xc0) === 0x80) from += 1;
  return { text: bytes.subarray(from).toString("utf8"), truncated: true };
}

/** A logs body as text messages: de-framed unless the container has a TTY, coalesced and capped. */
export function dockerLogChunks<E, R>(
  body: Stream.Stream<Uint8Array, E, R>,
  tty: boolean,
): Stream.Stream<DockerLogsChunk, E, R> {
  const decoder = new TextDecoder("utf-8");
  const payloads = tty
    ? body
    : body.pipe(
        Stream.mapAccum(
          (): Uint8Array => new Uint8Array(0),
          (pending, chunk) => {
            const next = demuxDockerLogFrames(pending, chunk);
            return [next.pending, next.payloads] as const;
          },
        ),
      );
  return payloads.pipe(
    Stream.map((bytes) => decoder.decode(bytes, { stream: true })),
    Stream.groupedWithin(LOG_COALESCE_PIECES, `${LOG_COALESCE_MS} millis`),
    Stream.map((pieces) => keepDockerLogTail(pieces.join(""), DOCKER_LOG_BYTES_MAX)),
    Stream.filter((chunk) => chunk.text !== ""),
  );
}
