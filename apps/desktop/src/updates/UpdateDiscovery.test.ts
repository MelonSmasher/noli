// @effect-diagnostics nodeBuiltinImport:off -- These adapter tests serve a loopback feed to check headers, redirects and limits.
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";

import { DEFAULT_FEED_BASES, PRODUCTION_PUBLIC_KEY } from "@noli/shared/updateManifest";
import { afterEach, describe, expect, it } from "vite-plus/test";

import {
  allowedRedirect,
  CADENCE_MS,
  configuredFeed,
  feedGet,
  qualificationFeed,
  rateLimitDelayMs,
  retryDelayMs,
  type UpdateFeed,
} from "./UpdateDiscovery.ts";

const servers: Array<NodeHttp.Server> = [];
afterEach(async () => {
  for (const server of servers.splice(0)) {
    const { promise, resolve } = Promise.withResolvers<void>();
    server.closeAllConnections();
    server.close(() => resolve());
    await promise;
  }
});

interface Seen {
  readonly path: string;
  readonly headers: NodeHttp.IncomingHttpHeaders;
}

async function serve(
  reply: (path: string, response: NodeHttp.ServerResponse) => void,
): Promise<{ readonly origin: string; readonly feed: UpdateFeed; readonly seen: Array<Seen> }> {
  const seen: Array<Seen> = [];
  const server = NodeHttp.createServer((request, response) => {
    seen.push({ path: request.url ?? "", headers: request.headers });
    reply(request.url ?? "", response);
  });
  servers.push(server);
  const { promise, resolve } = Promise.withResolvers<void>();
  server.listen(0, "127.0.0.1", () => resolve());
  await promise;
  const origin = `http://127.0.0.1:${(server.address() as NodeNet.AddressInfo).port}`;
  return {
    origin,
    feed: qualificationFeed(
      "1.0.0",
      { api: `${origin}/api`, web: `${origin}/web` },
      PRODUCTION_PUBLIC_KEY,
    ),
    seen,
  };
}

describe("retryDelayMs", () => {
  it("starts at 15 minutes, doubles, caps at 6 hours and honours the server's wait", () => {
    const minute = 60 * 1000;
    expect(retryDelayMs(1, null)).toBe(15 * minute);
    expect(retryDelayMs(2, null)).toBe(30 * minute);
    expect(retryDelayMs(4, null)).toBe(120 * minute);
    expect(retryDelayMs(10, null)).toBe(CADENCE_MS);
    expect(retryDelayMs(1, 60 * minute)).toBe(60 * minute);
    expect(retryDelayMs(1, 24 * 60 * minute)).toBe(CADENCE_MS);
  });
});

describe("rateLimitDelayMs", () => {
  it("takes the longer of Retry-After and X-RateLimit-Reset", () => {
    expect(rateLimitDelayMs({ "retry-after": "3600" }, 0)).toBe(3_600_000);
    expect(rateLimitDelayMs({ "retry-after": "Thu, 01 Jan 1970 00:01:00 GMT" }, 0)).toBe(60_000);
    expect(rateLimitDelayMs({ "x-ratelimit-reset": "120" }, 60_000)).toBe(60_000);
    expect(rateLimitDelayMs({ "retry-after": "10", "x-ratelimit-reset": "120" }, 0)).toBe(120_000);
    expect(rateLimitDelayMs({}, 0)).toBeNull();
  });
});

describe("allowedRedirect", () => {
  it("allows only GitHub's release hosts over https on 443, without credentials", () => {
    for (const url of [
      "https://github.com/MelonSmasher/noli/releases/download/v2.0.0/x",
      "https://objects.githubusercontent.com/x",
      "https://release-assets.githubusercontent.com/x",
    ]) {
      expect(allowedRedirect(new URL(url), null)).toBe(true);
    }
    for (const url of [
      "http://github.com/x",
      "https://github.com:8443/x",
      "https://user@github.com/x",
      "https://example.com/x",
      "https://api.github.com.evil.example/x",
    ]) {
      expect(allowedRedirect(new URL(url), null)).toBe(false);
    }
  });

  it("keeps a qualification feed on its loopback origin", () => {
    expect(allowedRedirect(new URL("http://127.0.0.1:4000/web/x"), 4000)).toBe(true);
    expect(allowedRedirect(new URL("http://127.0.0.1:4001/web/x"), 4000)).toBe(false);
    expect(allowedRedirect(new URL("https://github.com/x"), 4000)).toBe(false);
  });
});

describe("configuredFeed", () => {
  const qualification = {
    NOLI_UPDATE_QUALIFICATION_API: "http://127.0.0.1:4000/api",
    NOLI_UPDATE_QUALIFICATION_WEB: "http://127.0.0.1:4000/web",
    NOLI_UPDATE_QUALIFICATION_PUBKEY: "throwaway",
  };

  it("uses the qualification feed only when it is switched on", () => {
    expect(configuredFeed("1.0.0", qualification)).toMatchObject({
      bases: DEFAULT_FEED_BASES,
      publicKey: PRODUCTION_PUBLIC_KEY,
      userAgent: "Noli/1.0.0",
      qualificationPort: null,
    });
    expect(
      configuredFeed("1.0.0", { ...qualification, NOLI_UPDATE_QUALIFICATION: "1" }),
    ).toMatchObject({
      publicKey: "throwaway",
      qualificationPort: 4000,
    });
  });

  it("refuses a partial or non-loopback qualification feed", () => {
    expect(() =>
      configuredFeed("1.0.0", {
        NOLI_UPDATE_QUALIFICATION: "1",
        NOLI_UPDATE_QUALIFICATION_API: "http://127.0.0.1:4000/api",
      }),
    ).toThrow(/API URL, web URL/);
    expect(() =>
      configuredFeed("1.0.0", {
        ...qualification,
        NOLI_UPDATE_QUALIFICATION: "1",
        NOLI_UPDATE_QUALIFICATION_WEB: "http://127.0.0.1:4001/web",
      }),
    ).toThrow(/one http:\/\/127\.0\.0\.1 origin/);
  });
});

describe("feedGet", () => {
  it("sends only the Noli user agent and makes rate limits, redirects and offline actionable", async () => {
    const { origin, feed, seen } = await serve((path, response) => {
      if (path === "/limited") {
        response.writeHead(403, { "retry-after": "3600", "content-length": "0" }).end();
      } else if (path === "/redirect") {
        response.writeHead(302, { location: "https://example.com/", "content-length": "0" }).end();
      } else if (path === "/hop") {
        response.writeHead(302, { location: "/hop", "content-length": "0" }).end();
      } else if (path === "/large") {
        response.writeHead(200, { "content-length": "8" }).end("12345678");
      } else {
        response.writeHead(200, { "content-length": "4" }).end("file");
      }
    });
    const signal = new AbortController().signal;

    const ok = await feedGet(feed, `${origin}/ok`, 4, signal);
    ok.resume();
    expect(seen[0]?.headers["user-agent"]).toBe("Noli/1.0.0");
    expect(seen[0]?.headers.authorization).toBeUndefined();
    expect(seen[0]?.headers.referer).toBeUndefined();

    await expect(feedGet(feed, `${origin}/limited`, 4, signal)).rejects.toMatchObject({
      retryAfterMs: 3_600_000,
    });
    await expect(feedGet(feed, `${origin}/redirect`, 4, signal)).rejects.toThrow(
      /disallowed redirect/,
    );
    // Three redirects are followed; the fourth is refused.
    const before = seen.length;
    await expect(feedGet(feed, `${origin}/hop`, 4, signal)).rejects.toThrow(/disallowed redirect/);
    expect(seen.length - before).toBe(4);
    await expect(feedGet(feed, `${origin}/large`, 4, signal)).rejects.toThrow(
      /allowed download size/,
    );

    const { promise, resolve } = Promise.withResolvers<void>();
    const server = servers.pop()!;
    server.closeAllConnections();
    server.close(() => resolve());
    await promise;
    await expect(feedGet(feed, `${origin}/ok`, 4, signal)).rejects.toThrow(/internet connection/);
  });
});
