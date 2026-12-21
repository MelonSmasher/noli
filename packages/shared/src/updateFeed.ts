// oxlint-disable effecttsgo/node-builtin-import -- The feed needs exact control of proxies, redirects, headers and byte limits that only node:http exposes.
// oxlint-disable effecttsgo/global-timers, effecttsgo/global-date -- Socket deadlines and rate-limit arithmetic run in node:http callbacks outside Effect fibers.
/**
 * Qualification feed: `NOLI_UPDATE_QUALIFICATION_API`, `_WEB` and `_PUBKEY` take effect only with
 * `NOLI_UPDATE_QUALIFICATION=1`, which replaces Noli's `qualification` build feature (the fork has
 * none). Both bases must share one `http://127.0.0.1:<port>` origin; redirects stay on it.
 */
import * as NodeHttp from "node:http";
import * as NodeHttps from "node:https";

import * as Schema from "effect/Schema";

import {
  DEFAULT_FEED_BASES,
  evaluateRelease,
  type FeedBases,
  feedUrls,
  MAX_MANIFEST_BYTES,
  MAX_RELEASE_JSON_BYTES,
  type NewerRelease,
  NIGHTLY_PUBLIC_KEY,
  parseGithubRelease,
  parseGithubReleases,
  parseManifest,
  pickNightlyRelease,
  PRODUCTION_PUBLIC_KEY,
  selectPayload,
  type UpdateChannel,
  updateChannelOf,
  UpdateManifestError,
  type UpdateTarget,
  type VerifiedOffer,
} from "./updateManifest.ts";

const CONNECT_TIMEOUT_MS = 10_000;
const READ_TIMEOUT_MS = 30_000;
const METADATA_TIMEOUT_MS = 40_000;
const MAX_REDIRECTS = 3;
const GITHUB_HOSTS: ReadonlyArray<string> = [
  "github.com",
  "objects.githubusercontent.com",
  "release-assets.githubusercontent.com",
];

export const UpdateFeedErrorCode = Schema.Literals([
  /** Qualification is on but its API URL, web URL or public key is missing. */
  "qualification_incomplete",
  /** The qualification bases are not one `http://127.0.0.1:<port>` origin. */
  "qualification_origin",
  /** The request never got a response: offline, DNS, TLS or a timeout. */
  "unreachable",
  "redirect",
  "rate_limited",
  /** Any other non-2xx status; `status` names it. */
  "http_status",
  "over_limit",
  /** The response stopped before its body was read. */
  "interrupted",
]);
type UpdateFeedErrorCode = typeof UpdateFeedErrorCode.Type;

export class UpdateFeedError extends Schema.TaggedError<UpdateFeedError>()("UpdateFeedError", {
  code: UpdateFeedErrorCode,
  /** The HTTP status for `http_status`. */
  status: Schema.NullOr(Schema.Number),
  /** The server asked to wait this long before checking again. */
  retryAfterMs: Schema.NullOr(Schema.Number),
}) {
  override get message(): string {
    return this.status === null
      ? `Update feed failure: ${this.code}`
      : `Update feed failure: ${this.code} ${this.status}`;
  }
}

export const isUpdateFeedError = Schema.is(UpdateFeedError);
const isUpdateManifestError = Schema.is(UpdateManifestError);

const feedError = (
  code: UpdateFeedErrorCode,
  extra: { readonly status?: number; readonly retryAfterMs?: number | null } = {},
) =>
  new UpdateFeedError({
    code,
    status: extra.status ?? null,
    retryAfterMs: extra.retryAfterMs ?? null,
  });

/** The longer of `Retry-After` (seconds or HTTP date) and `X-RateLimit-Reset` (epoch seconds). */
export function rateLimitDelayMs(
  headers: NodeHttp.IncomingHttpHeaders,
  nowMs: number,
): number | null {
  const header = (name: string) => {
    const value = headers[name];
    return typeof value === "string" ? value.trim() : undefined;
  };
  const retry = header("retry-after");
  let retryMs: number | null = null;
  if (retry !== undefined) {
    if (/^\d+$/.test(retry)) retryMs = Number(retry) * 1000;
    else {
      const then = Date.parse(retry);
      if (!Number.isNaN(then)) retryMs = Math.max(then - nowMs, 0);
    }
  }
  const reset = header("x-ratelimit-reset");
  const resetMs =
    reset !== undefined && /^\d+$/.test(reset) ? Math.max(Number(reset) * 1000 - nowMs, 0) : null;
  if (retryMs === null) return resetMs;
  return resetMs === null ? retryMs : Math.max(retryMs, resetMs);
}

/** Production redirects stay on GitHub's release hosts; a qualification feed stays on its origin. */
export function allowedRedirect(url: URL, qualificationPort: number | null): boolean {
  if (url.username !== "" || url.password !== "") return false;
  if (qualificationPort !== null) {
    return (
      url.protocol === "http:" &&
      url.hostname === "127.0.0.1" &&
      effectivePort(url) === qualificationPort
    );
  }
  return (
    url.protocol === "https:" && effectivePort(url) === 443 && GITHUB_HOSTS.includes(url.hostname)
  );
}

const effectivePort = (url: URL) =>
  url.port === ""
    ? url.protocol === "https:"
      ? 443
      : url.protocol === "http:"
        ? 80
        : -1
    : Number(url.port);

export interface UpdateFeed {
  readonly bases: FeedBases;
  /** Decided with `publicKey`, so a nightly install trusts only the nightly key, and the reverse. */
  readonly channel: UpdateChannel;
  readonly publicKey: string;
  readonly userAgent: string;
  /** Set only for an isolated qualification feed. */
  readonly qualificationPort: number | null;
}

function loopbackPort(value: string): number | null {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return null;
  }
  if (
    url.protocol !== "http:" ||
    url.hostname !== "127.0.0.1" ||
    url.username !== "" ||
    url.password !== "" ||
    url.search !== "" ||
    url.hash !== ""
  ) {
    return null;
  }
  return effectivePort(url);
}

export function qualificationFeed(
  currentVersion: string,
  bases: FeedBases,
  publicKey: string,
  channel: UpdateChannel = "stable",
): UpdateFeed {
  const port = loopbackPort(bases.api);
  if (port === null || port !== loopbackPort(bases.web)) throw feedError("qualification_origin");
  return {
    bases,
    channel,
    publicKey,
    userAgent: `Noli/${currentVersion}`,
    qualificationPort: port,
  };
}

/**
 * The production feed for the running build's channel, or the qualification feed when explicitly
 * enabled. A QA build (`X.Y.Z-nightly.YYYYMMDD.N`) updates only from signed QA builds.
 */
export function configuredFeed(
  currentVersion: string,
  env: Readonly<Record<string, string | undefined>>,
): UpdateFeed {
  if (env.NOLI_UPDATE_QUALIFICATION === "1") {
    const api = env.NOLI_UPDATE_QUALIFICATION_API;
    const web = env.NOLI_UPDATE_QUALIFICATION_WEB;
    const key = env.NOLI_UPDATE_QUALIFICATION_PUBKEY;
    if (api === undefined || web === undefined || key === undefined) {
      throw feedError("qualification_incomplete");
    }
    return qualificationFeed(currentVersion, { api, web }, key);
  }
  const channel = updateChannelOf(currentVersion);
  return {
    bases: DEFAULT_FEED_BASES,
    channel,
    publicKey: channel === "nightly" ? NIGHTLY_PUBLIC_KEY : PRODUCTION_PUBLIC_KEY,
    userAgent: `Noli/${currentVersion}`,
    qualificationPort: null,
  };
}

// Dedicated agents: never the global agent, which Node may route through an environment proxy.
const httpsAgent = new NodeHttps.Agent({ keepAlive: false });
const httpAgent = new NodeHttp.Agent({ keepAlive: false });

function requestOnce(
  feed: UpdateFeed,
  url: URL,
  signal: AbortSignal,
  accept: string,
): Promise<NodeHttp.IncomingMessage> {
  const { promise, resolve, reject } = Promise.withResolvers<NodeHttp.IncomingMessage>();
  const secure = url.protocol === "https:";
  const request = (secure ? NodeHttps : NodeHttp).request(url, {
    method: "GET",
    agent: secure ? httpsAgent : httpAgent,
    headers: { "user-agent": feed.userAgent, accept },
    signal,
  });
  const connect = setTimeout(
    () => request.destroy(new Error("connect timeout")),
    CONNECT_TIMEOUT_MS,
  );
  request.once("socket", (socket) => {
    socket.once(secure ? "secureConnect" : "connect", () => clearTimeout(connect));
  });
  request.setTimeout(READ_TIMEOUT_MS, () => request.destroy(new Error("read timeout")));
  request.once("response", (response) => {
    clearTimeout(connect);
    resolve(response);
  });
  request.once("error", (error) => {
    clearTimeout(connect);
    reject(error);
  });
  request.end();
  return promise;
}

export interface FeedGetOptions {
  /** Three by default; with none, any redirect is refused. */
  readonly maxRedirects?: number;
  /** `*\/*` by default. */
  readonly accept?: string;
}

/**
 * GETs `url` without credentials, proxy or referer, following at most `maxRedirects` allowed
 * redirects. Throws `UpdateFeedError` on rate limits, errors and a declared length over `limit`.
 */
export async function feedGet(
  feed: UpdateFeed,
  rawUrl: string,
  limit: number,
  signal: AbortSignal,
  options: FeedGetOptions = {},
): Promise<NodeHttp.IncomingMessage> {
  const maxRedirects = options.maxRedirects ?? MAX_REDIRECTS;
  let url = new URL(rawUrl);
  for (let redirects = 0; ; redirects++) {
    let response: NodeHttp.IncomingMessage;
    try {
      response = await requestOnce(feed, url, signal, options.accept ?? "*/*");
    } catch {
      throw feedError("unreachable");
    }
    const status = response.statusCode ?? 0;
    if ([301, 302, 303, 307, 308].includes(status)) {
      response.resume();
      const location = response.headers.location;
      const next = location === undefined ? null : URL.parse(location, url.href);
      if (
        next === null ||
        redirects >= maxRedirects ||
        !allowedRedirect(next, feed.qualificationPort)
      ) {
        throw feedError("redirect");
      }
      url = next;
      continue;
    }
    if (status === 429 || status === 403) {
      const retryAfterMs = rateLimitDelayMs(response.headers, Date.now());
      if (status === 429 || retryAfterMs !== null) {
        response.resume();
        throw feedError("rate_limited", { retryAfterMs });
      }
    }
    if (status < 200 || status >= 300) {
      response.resume();
      throw feedError("http_status", { status });
    }
    const declared = Number(response.headers["content-length"] ?? 0);
    if (declared > limit) {
      response.destroy();
      throw feedError("over_limit");
    }
    return response;
  }
}

/** A whole response body of at most `limit` bytes. */
export async function feedRead(feed: UpdateFeed, url: string, limit: number): Promise<Uint8Array> {
  const signal = AbortSignal.timeout(METADATA_TIMEOUT_MS);
  const response = await feedGet(feed, url, limit, signal);
  const chunks: Array<Buffer> = [];
  let size = 0;
  try {
    for await (const chunk of response as AsyncIterable<Buffer>) {
      size += chunk.byteLength;
      if (size > limit) throw feedError("over_limit");
      chunks.push(chunk);
    }
  } catch (error) {
    response.destroy();
    if (isUpdateFeedError(error)) throw error;
    throw feedError("interrupted");
  }
  return Buffer.concat(chunks, size);
}

interface DiscoveredRelease {
  readonly release: NewerRelease;
  /** Null when the release has no manifest, or no payload for `target`: a link-only offer. */
  readonly payload: VerifiedOffer | null;
}

/**
 * Reads release metadata only; returns null when nothing newer is published. Throws
 * `UpdateFeedError` for the feed and `UpdateManifestError` for a release that fails the checks.
 */
export async function discoverRelease(
  feed: UpdateFeed,
  currentVersion: string,
  target: UpdateTarget | null,
): Promise<DiscoveredRelease | null> {
  const urls = feedUrls(feed.bases);
  const github =
    feed.channel === "stable"
      ? parseGithubRelease(await feedRead(feed, urls.latestRelease, MAX_RELEASE_JSON_BYTES))
      : pickNightlyRelease(
          parseGithubReleases(await feedRead(feed, urls.releases, MAX_RELEASE_JSON_BYTES)),
        );
  if (github === null) return null;
  const release = evaluateRelease(github, currentVersion, feed.bases, feed.channel);
  if (release === null) return null;
  let payload: VerifiedOffer | null = null;
  if (release.manifestUrl !== null && target !== null) {
    const manifest = parseManifest(await feedRead(feed, release.manifestUrl, MAX_MANIFEST_BYTES));
    try {
      payload = selectPayload(manifest, github, release, target, feed.bases, feed.channel);
    } catch (error) {
      if (!(isUpdateManifestError(error) && error.code === "missing_target")) throw error;
    }
  }
  return { release, payload };
}
