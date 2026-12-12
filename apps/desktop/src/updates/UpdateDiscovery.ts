// @effect-diagnostics nodeBuiltinImport:off -- Discovery needs exact control of proxies, redirects, headers and byte limits that only node:http exposes.
// @effect-diagnostics globalTimers:off globalDate:off -- Socket deadlines and rate-limit arithmetic run in node:http callbacks outside Effect fibers.
/**
 * Qualification feed: `NOLI_UPDATE_QUALIFICATION_API`, `_WEB` and `_PUBKEY` take effect only with
 * `NOLI_UPDATE_QUALIFICATION=1`, which replaces Noli's `qualification` build feature (the fork has
 * none). Both bases must share one `http://127.0.0.1:<port>` origin; redirects stay on it.
 */
import * as NodeHttp from "node:http";
import * as NodeHttps from "node:https";

import * as Schema from "effect/Schema";
import { msg } from "gt-i18n";

import type { DesktopUpdateOffer } from "@noli/contracts";
import {
  DEFAULT_FEED_BASES,
  evaluateRelease,
  feedUrls,
  MAX_MANIFEST_BYTES,
  MAX_RELEASE_JSON_BYTES,
  parseGithubRelease,
  parseManifest,
  PRODUCTION_PUBLIC_KEY,
  selectPayload,
  UpdateManifestError,
  type FeedBases,
  type UpdateTarget,
  type VerifiedOffer,
} from "@noli/shared/updateManifest";

import { m } from "../i18n/messages.ts";

export const CADENCE_MS = 6 * 60 * 60 * 1000;
const FIRST_RETRY_MS = 15 * 60 * 1000;
const CONNECT_TIMEOUT_MS = 10_000;
const READ_TIMEOUT_MS = 30_000;
const METADATA_TIMEOUT_MS = 40_000;
const MAX_REDIRECTS = 3;
const GITHUB_HOSTS: ReadonlyArray<string> = [
  "github.com",
  "objects.githubusercontent.com",
  "release-assets.githubusercontent.com",
];

export class UpdateFetchError extends Schema.TaggedError<UpdateFetchError>()("UpdateFetchError", {
  message: Schema.String,
  /** The server asked to wait this long before checking again. */
  retryAfterMs: Schema.NullOr(Schema.Number),
}) {}

export const isUpdateFetchError = Schema.is(UpdateFetchError);
const isUpdateManifestError = Schema.is(UpdateManifestError);

export const fetchError = (message: string, retryAfterMs: number | null = null) =>
  new UpdateFetchError({ message, retryAfterMs });

export const overLimitMessage = () => m(msg("The update feed exceeded the allowed download size."));

/** A refusal from the release checks, named by its stable code. */
export const refusedReleaseMessage = (code: string) =>
  m(msg`The latest release did not pass Noli's checks (${{ code }}).`);

/** 15 minutes doubling per failure, capped at 6 hours and never shorter than the server asked. */
export function retryDelayMs(failures: number, retryAfterMs: number | null): number {
  const backoff = FIRST_RETRY_MS * 2 ** Math.min(Math.max(failures - 1, 0), 5);
  return Math.max(Math.min(backoff, CADENCE_MS), Math.min(retryAfterMs ?? 0, CADENCE_MS));
}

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
): UpdateFeed {
  const port = loopbackPort(bases.api);
  if (port === null || port !== loopbackPort(bases.web)) {
    throw fetchError(
      m(msg`The qualification feed must use one ${{ origin: "http://127.0.0.1" }} origin.`),
    );
  }
  return { bases, publicKey, userAgent: `Noli/${currentVersion}`, qualificationPort: port };
}

/** The production feed, or the qualification feed when explicitly enabled. */
export function configuredFeed(
  currentVersion: string,
  env: Readonly<Record<string, string | undefined>>,
): UpdateFeed {
  if (env.NOLI_UPDATE_QUALIFICATION === "1") {
    const api = env.NOLI_UPDATE_QUALIFICATION_API;
    const web = env.NOLI_UPDATE_QUALIFICATION_WEB;
    const key = env.NOLI_UPDATE_QUALIFICATION_PUBKEY;
    if (api === undefined || web === undefined || key === undefined) {
      throw fetchError(m(msg("Qualification needs an API URL, web URL and throwaway public key.")));
    }
    return qualificationFeed(currentVersion, { api, web }, key);
  }
  return {
    bases: DEFAULT_FEED_BASES,
    publicKey: PRODUCTION_PUBLIC_KEY,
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
): Promise<NodeHttp.IncomingMessage> {
  const { promise, resolve, reject } = Promise.withResolvers<NodeHttp.IncomingMessage>();
  const secure = url.protocol === "https:";
  const request = (secure ? NodeHttps : NodeHttp).request(url, {
    method: "GET",
    agent: secure ? httpsAgent : httpAgent,
    headers: { "user-agent": feed.userAgent, accept: "*/*" },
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

/**
 * GETs `url` without credentials, proxy or referer, following at most three allowed redirects.
 * Fails on rate limits, errors and a declared length over `limit`.
 */
export async function feedGet(
  feed: UpdateFeed,
  rawUrl: string,
  limit: number,
  signal: AbortSignal,
): Promise<NodeHttp.IncomingMessage> {
  let url = new URL(rawUrl);
  for (let redirects = 0; ; redirects++) {
    let response: NodeHttp.IncomingMessage;
    try {
      response = await requestOnce(feed, url, signal);
    } catch {
      throw fetchError(
        m(
          msg(
            "Could not reach the desktop update feed. Check your internet connection and try again.",
          ),
        ),
      );
    }
    const status = response.statusCode ?? 0;
    if ([301, 302, 303, 307, 308].includes(status)) {
      response.resume();
      const location = response.headers.location;
      const next = location === undefined ? null : URL.parse(location, url);
      if (
        next === null ||
        redirects >= MAX_REDIRECTS ||
        !allowedRedirect(next, feed.qualificationPort)
      ) {
        throw fetchError(m(msg("The update feed returned a disallowed redirect.")));
      }
      url = next;
      continue;
    }
    if (status === 429 || status === 403) {
      const retry = rateLimitDelayMs(response.headers, Date.now());
      if (status === 429 || retry !== null) {
        response.resume();
        throw fetchError(
          m(msg("GitHub has rate-limited desktop update checks. Try again later.")),
          retry,
        );
      }
    }
    if (status < 200 || status >= 300) {
      response.resume();
      throw fetchError(
        m(msg`The desktop update feed returned HTTP ${{ status: String(status) }}.`),
      );
    }
    const declared = Number(response.headers["content-length"] ?? 0);
    if (declared > limit) {
      response.destroy();
      throw fetchError(overLimitMessage());
    }
    return response;
  }
}

async function readMetadata(feed: UpdateFeed, url: string, limit: number): Promise<Uint8Array> {
  const signal = AbortSignal.timeout(METADATA_TIMEOUT_MS);
  const response = await feedGet(feed, url, limit, signal);
  const chunks: Array<Buffer> = [];
  let size = 0;
  try {
    for await (const chunk of response as AsyncIterable<Buffer>) {
      size += chunk.byteLength;
      if (size > limit) throw fetchError(overLimitMessage());
      chunks.push(chunk);
    }
  } catch (error) {
    response.destroy();
    if (isUpdateFetchError(error)) throw error;
    throw fetchError(m(msg("The update download was interrupted. Try again.")));
  }
  return Buffer.concat(chunks, size);
}

export interface DiscoveredOffer {
  readonly view: DesktopUpdateOffer;
  /** Null for a link-only offer. */
  readonly payload: VerifiedOffer | null;
}

/** Reads release metadata only; returns null when nothing newer is published. */
export async function discover(
  feed: UpdateFeed,
  currentVersion: string,
  target: UpdateTarget | null,
  canInstall: boolean,
): Promise<DiscoveredOffer | null> {
  const urls = feedUrls(feed.bases);
  try {
    const github = parseGithubRelease(
      await readMetadata(feed, urls.latestRelease, MAX_RELEASE_JSON_BYTES),
    );
    const release = evaluateRelease(github, currentVersion, feed.bases);
    if (release === null) return null;
    let payload: VerifiedOffer | null = null;
    if (release.manifestUrl !== null && target !== null) {
      const manifest = parseManifest(
        await readMetadata(feed, release.manifestUrl, MAX_MANIFEST_BYTES),
      );
      try {
        payload = selectPayload(manifest, github, release, target, feed.bases);
      } catch (error) {
        if (!(isUpdateManifestError(error) && error.code === "missing_target")) throw error;
      }
    }
    return {
      view: {
        id: payload?.offerId ?? `release:${release.tag}`,
        version: release.version,
        tag: release.tag,
        releaseUrl: release.releaseUrl,
        publishedMs: release.publishedMs,
        selfInstall: canInstall && payload !== null,
      },
      payload,
    };
  } catch (error) {
    if (isUpdateFetchError(error)) throw error;
    if (isUpdateManifestError(error)) throw fetchError(refusedReleaseMessage(error.code));
    throw fetchError(error instanceof Error ? error.message : String(error));
  }
}
