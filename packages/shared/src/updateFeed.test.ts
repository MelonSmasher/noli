// oxlint-disable effecttsgo/node-builtin-import -- These adapter tests serve a loopback feed to check headers, redirects and limits.
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";

import { afterEach, describe, expect, it } from "@effect/vitest";

import {
  allowedRedirect,
  configuredFeed,
  discoverRelease,
  feedGet,
  feedRead,
  qualificationFeed,
  rateLimitDelayMs,
  type UpdateFeed,
} from "./updateFeed.ts";
import {
  DEFAULT_FEED_BASES,
  feedUrls,
  MANIFEST_ASSET,
  NIGHTLY_PUBLIC_KEY,
  PRODUCTION_PUBLIC_KEY,
  type UpdateChannel,
} from "./updateManifest.ts";

const servers: Array<NodeHttp.Server> = [];
afterEach(async () => {
  for (const server of servers.splice(0)) await close(server);
});

async function close(server: NodeHttp.Server): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  server.closeAllConnections();
  server.close(() => resolve());
  await promise;
}

interface Seen {
  readonly path: string;
  readonly headers: NodeHttp.IncomingHttpHeaders;
}

async function serve(
  reply: (path: string, response: NodeHttp.ServerResponse) => void,
  channel: UpdateChannel = "stable",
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
      channel,
    ),
    seen,
  };
}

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
    ).toMatchObject({ publicKey: "throwaway", qualificationPort: 4000 });
  });

  it("gives a QA build the nightly channel and key, and any other build the stable ones", () => {
    expect(configuredFeed("2.0.0-nightly.20261221.4", {})).toMatchObject({
      channel: "nightly",
      publicKey: NIGHTLY_PUBLIC_KEY,
    });
    for (const version of ["2.0.0", "2.0.0-rc.1", "2.0.0-preview.20261221.4"]) {
      expect(configuredFeed(version, {})).toMatchObject({
        channel: "stable",
        publicKey: PRODUCTION_PUBLIC_KEY,
      });
    }
  });

  it("refuses a partial or non-loopback qualification feed by code", () => {
    expect(() =>
      configuredFeed("1.0.0", {
        NOLI_UPDATE_QUALIFICATION: "1",
        NOLI_UPDATE_QUALIFICATION_API: "http://127.0.0.1:4000/api",
      }),
    ).toThrow(expect.objectContaining({ code: "qualification_incomplete" }));
    expect(() =>
      configuredFeed("1.0.0", {
        ...qualification,
        NOLI_UPDATE_QUALIFICATION: "1",
        NOLI_UPDATE_QUALIFICATION_WEB: "http://127.0.0.1:4001/web",
      }),
    ).toThrow(expect.objectContaining({ code: "qualification_origin" }));
  });
});

describe("feedGet", () => {
  it("sends only the Noli user agent and names rate limits, redirects, limits and offline", async () => {
    const { origin, feed, seen } = await serve((path, response) => {
      if (path === "/limited") {
        response.writeHead(403, { "retry-after": "3600", "content-length": "0" }).end();
      } else if (path === "/missing") {
        response.writeHead(404, { "content-length": "0" }).end();
      } else if (path === "/redirect") {
        response.writeHead(302, { location: "https://example.com/", "content-length": "0" }).end();
      } else if (path === "/hop") {
        response.writeHead(302, { location: "/hop", "content-length": "0" }).end();
      } else if (path === "/large") {
        response.writeHead(200, { "content-length": "8" }).end("12345678");
      } else if (path === "/chunked") {
        response.writeHead(200);
        response.end("12345678");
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
    expect(new TextDecoder().decode(await feedRead(feed, `${origin}/ok`, 4))).toBe("file");

    await expect(feedGet(feed, `${origin}/limited`, 4, signal)).rejects.toMatchObject({
      code: "rate_limited",
      retryAfterMs: 3_600_000,
    });
    await expect(feedGet(feed, `${origin}/missing`, 4, signal)).rejects.toMatchObject({
      code: "http_status",
      status: 404,
    });
    await expect(feedGet(feed, `${origin}/redirect`, 4, signal)).rejects.toMatchObject({
      code: "redirect",
    });
    // Three redirects are followed; the fourth is refused.
    const before = seen.length;
    await expect(feedGet(feed, `${origin}/hop`, 4, signal)).rejects.toMatchObject({
      code: "redirect",
    });
    expect(seen.length - before).toBe(4);
    await expect(feedGet(feed, `${origin}/large`, 4, signal)).rejects.toMatchObject({
      code: "over_limit",
    });
    // Without a declared length the bound applies while reading.
    await expect(feedRead(feed, `${origin}/chunked`, 4)).rejects.toMatchObject({
      code: "over_limit",
    });

    await close(servers.pop()!);
    await expect(feedGet(feed, `${origin}/ok`, 4, signal)).rejects.toMatchObject({
      code: "unreachable",
    });
  });
});

describe("discoverRelease", () => {
  it("returns null when the latest release is not newer", async () => {
    const { feed, seen } = await serve((_, response) => {
      const body = JSON.stringify({
        tag_name: "v1.0.0",
        draft: false,
        prerelease: false,
        html_url: feedUrls(feed.bases).releasePage("v1.0.0"),
        assets: [],
      });
      response.writeHead(200, { "content-type": "application/json" }).end(body);
    });
    await expect(discoverRelease(feed, "1.0.0", "linux-x86_64-server")).resolves.toBeNull();
    expect(seen.map((request) => request.path)).toEqual([
      "/api/repos/MelonSmasher/noli/releases/latest",
    ]);
  });

  it("finds a nightly install's update in the release list, never a stable release", async () => {
    const { feed, seen } = await serve((_, response) => {
      const urls = feedUrls(feed.bases);
      const release = (tag: string, prerelease: boolean, signed: boolean) => ({
        tag_name: tag,
        draft: false,
        prerelease,
        html_url: urls.releasePage(tag),
        assets: signed
          ? [
              {
                name: MANIFEST_ASSET,
                size: 42,
                state: "uploaded",
                browser_download_url: urls.asset(tag, MANIFEST_ASSET),
              },
            ]
          : [],
      });
      const body = JSON.stringify([
        release("qa-2.0.0-nightly.20261221.11", true, false),
        release("v3.0.0", false, true),
        release("qa-2.0.0-nightly.20261221.10", true, true),
        release("qa-2.0.0-nightly.20261221.9", true, true),
      ]);
      response.writeHead(200, { "content-type": "application/json" }).end(body);
    }, "nightly");
    const found = await discoverRelease(feed, "2.0.0-nightly.20261220.1", null);
    expect(found?.release.tag).toBe("qa-2.0.0-nightly.20261221.10");
    expect(seen.map((request) => request.path)).toEqual([
      "/api/repos/MelonSmasher/noli/releases?per_page=100",
    ]);
    await expect(discoverRelease(feed, "2.0.0-nightly.20261221.10", null)).resolves.toBeNull();
  });
});
