// oxlint-disable effecttsgo/node-builtin-import -- These tests serve payloads from a loopback HTTP server and inspect the files left on disk.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { afterEach, describe, expect, it } from "@effect/vitest";
import { configuredFeed, qualificationFeed, type UpdateFeed } from "@noli/shared/updateFeed";
import { PRODUCTION_PUBLIC_KEY } from "@noli/shared/updateManifest";
import * as Effect from "effect/Effect";

import {
  digestFromHex,
  digestFromNpmIntegrity,
  downloadManagedTool,
  fetchManagedToolMetadata,
  formatDigest,
  type ManagedToolDigest,
} from "./managedToolFetch.ts";

const PAYLOAD = Buffer.from("verified managed tool payload");
const sha512 = NodeCrypto.createHash("sha512").update(PAYLOAD).digest();
const sha256 = NodeCrypto.createHash("sha256").update(PAYLOAD).digest("hex");

const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).toReversed()) await cleanup();
});

async function serve(reply: (path: string, response: NodeHttp.ServerResponse) => void) {
  const server = NodeHttp.createServer((request, response) => reply(request.url ?? "", response));
  const { promise, resolve } = Promise.withResolvers<void>();
  server.listen(0, "127.0.0.1", () => resolve());
  await promise;
  cleanups.push(async () => {
    const closed = Promise.withResolvers<void>();
    server.closeAllConnections();
    server.close(() => closed.resolve());
    await closed.promise;
  });
  const origin = `http://127.0.0.1:${(server.address() as NodeNet.AddressInfo).port}`;
  const feed = qualificationFeed(
    "1.0.0",
    { api: `${origin}/api`, web: `${origin}/web` },
    PRODUCTION_PUBLIC_KEY,
  );
  const dir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-managed-fetch-"));
  cleanups.push(() => NodeFSP.rm(dir, { recursive: true, force: true }));
  return { origin, feed, dir };
}

const payloadServer = () =>
  serve((path, response) => {
    if (path === "/payload") response.writeHead(200).end(PAYLOAD);
    else if (path === "/moved") response.writeHead(302, { location: "/payload" }).end();
    else if (path === "/declared-large") {
      response.writeHead(200, { "content-length": "1000" }).end(Buffer.alloc(1000));
    } else response.writeHead(404).end();
  });

const npmDigest = digestFromNpmIntegrity(`sha512-${sha512.toString("base64")}`)!;

describe("digests", () => {
  it("parses npm SHA-512 integrity and hex checksums strictly", () => {
    expect(npmDigest.algorithm).toBe("sha512");
    expect(formatDigest(npmDigest)).toBe(`sha512-${sha512.toString("base64")}`);
    expect(digestFromNpmIntegrity(`sha256-${Buffer.from(sha256, "hex").toString("base64")}`)).toBe(
      null,
    );
    expect(digestFromNpmIntegrity("sha512-not base64")).toBe(null);
    expect(digestFromHex("sha256", sha256)?.algorithm).toBe("sha256");
    expect(digestFromHex("sha256", sha256.slice(2))).toBe(null);
    expect(digestFromHex("sha512", sha256)).toBe(null);
  });
});

describe("downloadManagedTool", () => {
  const download = (input: {
    readonly feed: UpdateFeed;
    readonly url: string;
    readonly destination: string;
    readonly digest?: ManagedToolDigest;
    readonly redirects?: "none" | "github";
    readonly maxBytes?: number;
  }) =>
    downloadManagedTool({
      feed: input.feed,
      url: input.url,
      redirects: input.redirects ?? "none",
      digest: input.digest ?? npmDigest,
      maxBytes: input.maxBytes ?? 1024,
      destination: input.destination,
    });

  it.live("keeps a payload only once its SHA-512 or SHA-256 digest matches", () =>
    Effect.gen(function* () {
      const { origin, feed, dir } = yield* Effect.promise(payloadServer);
      const kept = NodePath.join(dir, "kept");
      yield* download({ feed, url: `${origin}/payload`, destination: kept });
      expect(NodeFS.readFileSync(kept)).toStrictEqual(PAYLOAD);
      const hex = NodePath.join(dir, "hex");
      yield* download({
        feed,
        url: `${origin}/payload`,
        destination: hex,
        digest: digestFromHex("sha256", sha256)!,
      });
      expect(NodeFS.readFileSync(hex)).toStrictEqual(PAYLOAD);
      expect(NodeFS.readdirSync(dir).toSorted()).toStrictEqual(["hex", "kept"]);
    }),
  );

  it.live("leaves nothing behind on a digest mismatch or an oversized body", () =>
    Effect.gen(function* () {
      const { origin, feed, dir } = yield* Effect.promise(payloadServer);
      const destination = NodePath.join(dir, "payload");
      const wrong = yield* download({
        feed,
        url: `${origin}/payload`,
        destination,
        digest: digestFromHex("sha256", "0".repeat(64))!,
      }).pipe(Effect.flip);
      expect(wrong.code).toBe("digest_mismatch");
      const streamed = yield* download({
        feed,
        url: `${origin}/payload`,
        destination,
        maxBytes: 4,
      }).pipe(Effect.flip);
      expect(streamed.code).toBe("over_limit");
      const declared = yield* download({
        feed,
        url: `${origin}/declared-large`,
        destination,
        maxBytes: 100,
      }).pipe(Effect.flip);
      expect(declared.code).toBe("over_limit");
      expect(NodeFS.readdirSync(dir)).toStrictEqual([]);
    }),
  );

  it.live("a direct (npm) source follows no redirect", () =>
    Effect.gen(function* () {
      const { origin, feed, dir } = yield* Effect.promise(payloadServer);
      const destination = NodePath.join(dir, "payload");
      const refused = yield* download({ feed, url: `${origin}/moved`, destination }).pipe(
        Effect.flip,
      );
      expect(refused.code).toBe("redirect");
      yield* download({ feed, url: `${origin}/moved`, destination, redirects: "github" });
      expect(NodeFS.readFileSync(destination)).toStrictEqual(PAYLOAD);
    }),
  );

  it.live("refuses sources outside the allowlist before any request", () =>
    Effect.gen(function* () {
      const production = configuredFeed("1.0.0", {});
      const destination = NodePath.join(NodeOS.tmpdir(), `noli-unused-${NodeCrypto.randomUUID()}`);
      for (const [url, redirects] of [
        ["http://registry.npmjs.org/pkg.tgz", "none"],
        ["https://user:secret@registry.npmjs.org/pkg.tgz", "none"],
        ["https://example.com/asset.tar.gz", "github"],
        ["not a url", "none"],
      ] as const) {
        const refused = yield* download({ feed: production, url, destination, redirects }).pipe(
          Effect.flip,
        );
        expect(refused.code).toBe("source_refused");
      }
      expect(NodeFS.existsSync(destination)).toBe(false);
    }),
  );
});

describe("fetchManagedToolMetadata", () => {
  it.live("reads a bounded body and refuses one over the limit", () =>
    Effect.gen(function* () {
      const { origin, feed } = yield* Effect.promise(payloadServer);
      const body = yield* fetchManagedToolMetadata({
        feed,
        url: `${origin}/payload`,
        redirects: "none",
        limit: 1024,
      });
      expect(Buffer.from(body)).toStrictEqual(PAYLOAD);
      const over = yield* fetchManagedToolMetadata({
        feed,
        url: `${origin}/payload`,
        redirects: "none",
        limit: 4,
      }).pipe(Effect.flip);
      expect(over.code).toBe("over_limit");
    }),
  );
});
