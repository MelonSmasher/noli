// oxlint-disable effecttsgo/node-builtin-import -- A pinned-address download needs node:http's `lookup` hook, node:dns and a file handle.
/**
 * Fetches a skill from a link the user typed. Every hop, redirects included, must name only
 * public addresses; the connection goes to exactly the addresses that were checked, so DNS
 * rebinding cannot reach a private one. No proxy, at most five redirects, a byte cap while
 * streaming, 10 seconds to connect and 60 in total.
 */
import * as NodeDns from "node:dns";
import * as NodeFSP from "node:fs/promises";
import * as NodeHttp from "node:http";
import * as NodeHttps from "node:https";
import * as NodeNet from "node:net";

import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { isGloballyRoutable } from "../mcp/McpWebhookTransport.ts";

const MAX_REDIRECTS = 5;
const CONNECT_TIMEOUT_MS = 10_000;
const TOTAL_TIMEOUT_MS = 60_000;

export interface ResolvedAddress {
  readonly address: string;
  readonly family: number;
}

export interface SkillFetchOptions {
  readonly maxBytes: number;
  /** Tests answer with fixed addresses; the default asks the system resolver. */
  readonly resolve?: (host: string) => Promise<ReadonlyArray<ResolvedAddress>>;
  /** Tests admit their loopback server; the default admits globally routable addresses only. */
  readonly isPublic?: (address: string) => boolean;
}

export interface FetchedSkill {
  /** Every URL fetched, the first one first. */
  readonly chain: ReadonlyArray<string>;
  readonly contentDisposition: string | null;
}

export class SkillFetchError extends Schema.TaggedError<SkillFetchError>()("SkillFetchError", {
  reason: Schema.Literals([
    "url",
    "credentials",
    "address",
    "redirects",
    "status",
    "too_large",
    "timeout",
    "network",
  ]),
  host: Schema.String,
  status: Schema.NullOr(Schema.Number),
}) {
  override get message(): string {
    switch (this.reason) {
      case "url":
        return "The link must be an http or https address.";
      case "credentials":
        return "The link must not contain a user name or password.";
      case "address":
        return `${this.host} is not a public address.`;
      case "redirects":
        return `${this.host} redirected too many times.`;
      case "status":
        return `${this.host} answered with status ${this.status ?? "unknown"}.`;
      case "too_large":
        return "The download is larger than a skill may be.";
      case "timeout":
        return `${this.host} took too long to answer.`;
      case "network":
        return `${this.host} could not be reached.`;
    }
  }
}

const isSkillFetchError = Schema.is(SkillFetchError);

const failure = (reason: SkillFetchError["reason"], host: string, status: number | null = null) =>
  new SkillFetchError({ reason, host, status });

const systemResolve = (host: string) =>
  NodeDns.promises.lookup(host, { all: true, verbatim: true });

const bareHost = (url: URL) => url.hostname.replace(/^\[(.*)\]$/u, "$1");

/** The checked addresses of one hop, or a refusal before anything connects. */
async function checkedAddresses(
  url: URL,
  resolve: NonNullable<SkillFetchOptions["resolve"]>,
  isPublic: NonNullable<SkillFetchOptions["isPublic"]>,
): Promise<ReadonlyArray<ResolvedAddress>> {
  if (url.protocol !== "http:" && url.protocol !== "https:") throw failure("url", url.host);
  if (url.username !== "" || url.password !== "") throw failure("credentials", url.host);
  const host = bareHost(url);
  const family = NodeNet.isIP(host);
  const addresses =
    family !== 0
      ? [{ address: host, family }]
      : await resolve(host).catch(() => {
          throw failure("network", url.host);
        });
  if (addresses.length === 0 || !addresses.every((entry) => isPublic(entry.address))) {
    throw failure("address", url.host);
  }
  return addresses;
}

/** One request whose connection may only reach `addresses`. */
function request(
  url: URL,
  addresses: ReadonlyArray<ResolvedAddress>,
  signal: AbortSignal,
): Promise<NodeHttp.IncomingMessage> {
  const pinned: NodeNet.LookupFunction = (_hostname, options, callback) => {
    if (options.all === true) {
      callback(
        null,
        addresses.map((entry) => ({ ...entry })),
      );
      return;
    }
    const first = addresses.find((entry) => !options.family || entry.family === options.family);
    if (first === undefined) {
      callback(Object.assign(new Error("No checked address"), { code: "ENOTFOUND" }), "");
      return;
    }
    callback(null, first.address, first.family);
  };
  const { promise, resolve, reject } = Promise.withResolvers<NodeHttp.IncomingMessage>();
  const client = url.protocol === "https:" ? NodeHttps : NodeHttp;
  const outgoing = client.request(url, {
    method: "GET",
    agent: false,
    lookup: pinned,
    signal,
    headers: { "user-agent": "Noli", accept: "*/*", "accept-encoding": "identity" },
  });
  const connectDeadline = AbortSignal.timeout(CONNECT_TIMEOUT_MS);
  const onDeadline = () => outgoing.destroy(failure("timeout", url.host));
  const connected = () => connectDeadline.removeEventListener("abort", onDeadline);
  connectDeadline.addEventListener("abort", onDeadline, { once: true });
  outgoing.on("socket", (socket) => {
    if (!socket.connecting) connected();
    else socket.once("connect", connected);
  });
  outgoing.on("response", (response) => {
    connected();
    resolve(response);
  });
  outgoing.on("error", (error) => {
    connected();
    reject(error);
  });
  outgoing.end();
  return promise;
}

async function download(
  link: string,
  destination: string,
  options: SkillFetchOptions,
  signal: AbortSignal,
): Promise<FetchedSkill> {
  const resolve = options.resolve ?? systemResolve;
  const isPublic = options.isPublic ?? isGloballyRoutable;
  const chain: Array<string> = [];
  let url = URL.parse(link);
  if (url === null) throw failure("url", "the link");
  for (;;) {
    chain.push(url.href);
    const addresses = await checkedAddresses(url, resolve, isPublic);
    const response = await request(url, addresses, signal).catch((error: unknown) => {
      if (isSkillFetchError(error)) throw error;
      throw failure(signal.aborted ? "timeout" : "network", url!.host);
    });
    const status = response.statusCode ?? 0;
    if (status >= 300 && status < 400 && response.headers.location !== undefined) {
      response.destroy();
      if (chain.length > MAX_REDIRECTS) throw failure("redirects", url.host);
      const next = URL.parse(response.headers.location, url.href);
      if (next === null) throw failure("url", url.host);
      url = next;
      continue;
    }
    if (status < 200 || status >= 300) {
      response.destroy();
      throw failure("status", url.host, status);
    }
    const declared = Number(response.headers["content-length"]);
    if (Number.isFinite(declared) && declared > options.maxBytes) {
      response.destroy();
      throw failure("too_large", url.host);
    }
    const handle = await NodeFSP.open(destination, "wx", 0o600);
    try {
      let size = 0;
      for await (const chunk of response as AsyncIterable<Buffer>) {
        size += chunk.byteLength;
        if (size > options.maxBytes) throw failure("too_large", url.host);
        await handle.write(chunk);
      }
    } catch (error) {
      if (isSkillFetchError(error)) throw error;
      throw failure(signal.aborted ? "timeout" : "network", url.host);
    } finally {
      response.destroy();
      await handle.close();
    }
    const disposition = response.headers["content-disposition"];
    return { chain, contentDisposition: disposition ?? null };
  }
}

/** Downloads `link` into `destination`, which must not exist yet. */
export const fetchSkillLink = Effect.fn("SkillFetch.fetch")(function* (
  link: string,
  destination: string,
  options: SkillFetchOptions,
) {
  return yield* Effect.tryPromise({
    try: (signal) =>
      download(
        link,
        destination,
        options,
        AbortSignal.any([signal, AbortSignal.timeout(TOTAL_TIMEOUT_MS)]),
      ),
    catch: (error) =>
      isSkillFetchError(error) ? error : failure("network", URL.parse(link)?.host ?? "the link"),
  });
});
