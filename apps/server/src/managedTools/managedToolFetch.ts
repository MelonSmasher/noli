// oxlint-disable effecttsgo/node-builtin-import -- Downloads stream from node:http through node:crypto into a file handle, so the digest is checked before the file is kept.
/**
 * Managed-tool downloads, ported from Noli's `provider_cli_updates.rs` and `release_http.rs`.
 * npm and other direct sources follow no redirect, so the final URL is always the one asked for;
 * GitHub release assets follow `@noli/shared/updateFeed`'s host allowlist. Every byte count is
 * capped and a download is kept only once its digest matches.
 */
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";

import {
  allowedRedirect,
  feedGet,
  isUpdateFeedError,
  type UpdateFeed,
  UpdateFeedErrorCode,
} from "@noli/shared/updateFeed";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

/** `none` for npm and other direct sources; `github` for GitHub release assets. */
export type ManagedToolRedirects = "none" | "github";

export interface ManagedToolDigest {
  readonly algorithm: "sha256" | "sha512";
  readonly value: Uint8Array;
}

const DIGEST_BYTES = { sha256: 32, sha512: 64 } as const;
const MAX_REDIRECTS: Record<ManagedToolRedirects, number> = { none: 0, github: 3 };

/** npm's `dist.integrity`; only SHA-512 is accepted, as in Noli's `archive_identity`. */
export function digestFromNpmIntegrity(integrity: string): ManagedToolDigest | null {
  if (!integrity.startsWith("sha512-")) return null;
  const encoded = integrity.slice("sha512-".length);
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(encoded)) return null;
  const value = Buffer.from(encoded, "base64");
  return value.length === DIGEST_BYTES.sha512 && value.toString("base64") === encoded
    ? { algorithm: "sha512", value }
    : null;
}

/** A hex digest from a release checksum file or a manifest. */
export function digestFromHex(
  algorithm: ManagedToolDigest["algorithm"],
  hex: string,
): ManagedToolDigest | null {
  return hex.length === DIGEST_BYTES[algorithm] * 2 && /^[0-9a-fA-F]+$/.test(hex)
    ? { algorithm, value: Buffer.from(hex, "hex") }
    : null;
}

/** Subresource-integrity form (`sha512-<base64>`), as provenance records it. */
export const formatDigest = (digest: ManagedToolDigest): string =>
  `${digest.algorithm}-${Buffer.from(digest.value).toString("base64")}`;

const ManagedToolFetchErrorCode = Schema.Union([
  UpdateFeedErrorCode,
  Schema.Literals([
    /** The URL is not one this source may fetch from. */
    "source_refused",
    "digest_mismatch",
    /** The verified download could not be written. */
    "write",
  ]),
]);
type ManagedToolFetchErrorCode = typeof ManagedToolFetchErrorCode.Type;

export class ManagedToolFetchError extends Schema.TaggedError<ManagedToolFetchError>()(
  "ManagedToolFetchError",
  {
    code: ManagedToolFetchErrorCode,
    host: Schema.String,
    status: Schema.NullOr(Schema.Number),
    retryAfterMs: Schema.NullOr(Schema.Number),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return this.status === null
      ? `Managed tool download from ${this.host} failed: ${this.code}`
      : `Managed tool download from ${this.host} failed: ${this.code} ${this.status}`;
  }
}

const isManagedToolFetchError = Schema.is(ManagedToolFetchError);

const fetchError = (
  code: ManagedToolFetchErrorCode,
  host: string,
  extra: { readonly cause?: unknown } = {},
) =>
  new ManagedToolFetchError({
    code,
    host,
    status: null,
    retryAfterMs: null,
    ...(extra.cause === undefined ? {} : { cause: extra.cause }),
  });

const toFetchError = (host: string) => (error: unknown) => {
  if (isManagedToolFetchError(error)) return error;
  if (isUpdateFeedError(error)) {
    return new ManagedToolFetchError({
      code: error.code,
      host,
      status: error.status,
      retryAfterMs: error.retryAfterMs,
      cause: error,
    });
  }
  return fetchError("interrupted", host, { cause: error });
};

const isDirectHttps = (url: URL) =>
  url.protocol === "https:" &&
  (url.port === "" || url.port === "443") &&
  url.username === "" &&
  url.password === "";

/**
 * A direct source is HTTPS on port 443 without credentials; a GitHub source starts on GitHub's
 * API or release hosts; a qualification feed stays on loopback.
 */
function permitted(url: URL, feed: UpdateFeed, redirects: ManagedToolRedirects): boolean {
  if (feed.qualificationPort !== null) return allowedRedirect(url, feed.qualificationPort);
  if (redirects === "github") {
    return allowedRedirect(url, null) || (isDirectHttps(url) && url.hostname === "api.github.com");
  }
  return isDirectHttps(url);
}

const sourceUrl = (feed: UpdateFeed, raw: string, redirects: ManagedToolRedirects) => {
  const url = URL.parse(raw);
  return url !== null && permitted(url, feed, redirects)
    ? Effect.succeed(url)
    : Effect.fail(fetchError("source_refused", url?.host ?? "invalid"));
};

/** A whole metadata body of at most `limit` bytes. */
export const fetchManagedToolMetadata = Effect.fn("ManagedToolFetch.metadata")(function* (input: {
  readonly feed: UpdateFeed;
  readonly url: string;
  readonly redirects: ManagedToolRedirects;
  readonly limit: number;
  readonly accept?: string;
}) {
  const url = yield* sourceUrl(input.feed, input.url, input.redirects);
  return yield* Effect.tryPromise({
    try: async (signal) => {
      const response = await feedGet(input.feed, url.href, input.limit, signal, {
        maxRedirects: MAX_REDIRECTS[input.redirects],
        ...(input.accept === undefined ? {} : { accept: input.accept }),
      });
      const chunks: Array<Buffer> = [];
      let size = 0;
      try {
        for await (const chunk of response as AsyncIterable<Buffer>) {
          size += chunk.byteLength;
          if (size > input.limit) throw fetchError("over_limit", url.host);
          chunks.push(chunk);
        }
      } finally {
        response.destroy();
      }
      return new Uint8Array(Buffer.concat(chunks, size));
    },
    catch: toFetchError(url.host),
  });
});

/**
 * Streams `url` into `destination` (which must not exist) through the digest and a byte cap. The
 * bytes land in `<destination>.partial` and are renamed into place only after the digest matched
 * and the file was fsynced; any failure removes the partial file.
 */
export const downloadManagedTool = Effect.fn("ManagedToolFetch.download")(function* (input: {
  readonly feed: UpdateFeed;
  readonly url: string;
  readonly redirects: ManagedToolRedirects;
  readonly digest: ManagedToolDigest;
  readonly maxBytes: number;
  readonly destination: string;
}) {
  const url = yield* sourceUrl(input.feed, input.url, input.redirects);
  const partial = `${input.destination}.partial`;
  yield* Effect.tryPromise({
    try: async (signal) => {
      const response = await feedGet(input.feed, url.href, input.maxBytes, signal, {
        maxRedirects: MAX_REDIRECTS[input.redirects],
      });
      const hash = NodeCrypto.createHash(input.digest.algorithm);
      let handle: NodeFSP.FileHandle;
      try {
        handle = await NodeFSP.open(partial, "wx", 0o600);
      } catch (cause) {
        response.destroy();
        throw fetchError("write", url.host, { cause });
      }
      try {
        let size = 0;
        try {
          for await (const chunk of response as AsyncIterable<Buffer>) {
            size += chunk.byteLength;
            if (size > input.maxBytes) throw fetchError("over_limit", url.host);
            hash.update(chunk);
            await handle.write(chunk);
          }
        } finally {
          response.destroy();
        }
        const actual = hash.digest();
        const expected = Buffer.from(input.digest.value);
        if (actual.length !== expected.length || !NodeCrypto.timingSafeEqual(actual, expected)) {
          throw fetchError("digest_mismatch", url.host);
        }
        await handle.sync().catch((cause: unknown) => {
          throw fetchError("write", url.host, { cause });
        });
      } finally {
        await handle.close();
      }
      await NodeFSP.rename(partial, input.destination).catch((cause: unknown) => {
        throw fetchError("write", url.host, { cause });
      });
    },
    catch: toFetchError(url.host),
  }).pipe(
    Effect.onError(() =>
      Effect.promise(() => NodeFSP.rm(partial, { force: true }).catch(() => undefined)),
    ),
  );
});
