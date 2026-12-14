// oxlint-disable effecttsgo/node-builtin-import -- These tests serve redirects and payloads from a loopback HTTP server.
import * as NodeFSP from "node:fs/promises";
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { afterEach, describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";

import { fetchSkillLink, type SkillFetchOptions } from "./SkillFetch.ts";

const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).toReversed()) await cleanup();
});

async function serve(reply: (path: string, response: NodeHttp.ServerResponse) => void) {
  const requests: Array<string> = [];
  const server = NodeHttp.createServer((request, response) => {
    requests.push(request.url ?? "");
    reply(request.url ?? "", response);
  });
  const listening = Promise.withResolvers<void>();
  server.listen(0, "127.0.0.1", () => listening.resolve());
  await listening.promise;
  cleanups.push(async () => {
    const closed = Promise.withResolvers<void>();
    server.closeAllConnections();
    server.close(() => closed.resolve());
    await closed.promise;
  });
  const dir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-skill-fetch-"));
  cleanups.push(() => NodeFSP.rm(dir, { recursive: true, force: true }));
  const port = (server.address() as NodeNet.AddressInfo).port;
  return { port, requests, destination: NodePath.join(dir, "download") };
}

// Only the test server counts as public; `private.test` resolves to a private address.
const testNetwork: Pick<SkillFetchOptions, "resolve" | "isPublic"> = {
  resolve: async (host) =>
    host === "public.test"
      ? [{ address: "127.0.0.1", family: 4 }]
      : host === "private.test"
        ? [{ address: "10.1.2.3", family: 4 }]
        : [],
  isPublic: (address) => address === "127.0.0.1",
};

const fetchFailure = (url: string, destination: string, options: SkillFetchOptions) =>
  fetchSkillLink(url, destination, options).pipe(
    Effect.flip,
    Effect.map((error) => error.reason),
  );

describe("fetchSkillLink", () => {
  it.effect("follows public redirects to the address it checked, and re-checks every hop", () =>
    Effect.gen(function* () {
      const server = yield* Effect.promise(() =>
        serve((path, response) => {
          if (path === "/start") {
            response.writeHead(302, { location: "/payload" }).end();
          } else if (path === "/to-private") {
            response.writeHead(301, { location: `http://private.test:${port()}/payload` }).end();
          } else if (path === "/payload") {
            response
              .writeHead(200, { "content-disposition": 'attachment; filename="my-skill.zip"' })
              .end("skill bytes");
          } else response.writeHead(404).end();
        }),
      );
      const port = () => server.port;
      const options = { maxBytes: 1024, ...testNetwork };
      // `public.test` exists only in the injected resolver, so reaching it proves the pinning.
      const fetched = yield* fetchSkillLink(
        `http://public.test:${server.port}/start`,
        server.destination,
        options,
      );
      expect(fetched.chain).toEqual([
        `http://public.test:${server.port}/start`,
        `http://public.test:${server.port}/payload`,
      ]);
      expect(fetched.contentDisposition).toBe('attachment; filename="my-skill.zip"');
      expect(yield* Effect.promise(() => NodeFSP.readFile(server.destination, "utf8"))).toBe(
        "skill bytes",
      );

      expect(
        yield* fetchFailure(
          `http://public.test:${server.port}/to-private`,
          `${server.destination}-2`,
          options,
        ),
      ).toBe("address");
      expect(server.requests).toEqual(["/start", "/payload", "/to-private"]);
    }),
  );

  it.effect("refuses private, loopback, link-local and credentialed links before connecting", () =>
    Effect.gen(function* () {
      const server = yield* Effect.promise(() =>
        serve((_path, response) => response.writeHead(200).end("never")),
      );
      const options = { maxBytes: 1024 };
      const refusals = [
        [`http://127.0.0.1:${server.port}/`, "address"],
        [`http://[::1]:${server.port}/`, "address"],
        ["http://10.0.0.8/skill.zip", "address"],
        ["http://192.168.1.4/skill.zip", "address"],
        ["http://169.254.169.254/latest", "address"],
        ["http://[fe80::1]/skill.zip", "address"],
        ["https://user:secret@example.invalid/skill.zip", "credentials"],
        ["ftp://example.invalid/skill.zip", "url"],
      ] as const;
      for (const [url, reason] of refusals) {
        expect(yield* fetchFailure(url, server.destination, options)).toBe(reason);
      }
      expect(server.requests).toEqual([]);
    }),
  );

  it.effect("stops after five redirects and at the size cap", () =>
    Effect.gen(function* () {
      const server = yield* Effect.promise(() =>
        serve((path, response) => {
          const hop = /^\/hop\/(\d+)$/u.exec(path);
          if (hop !== null) {
            response.writeHead(302, { location: `/hop/${Number(hop[1]) + 1}` }).end();
          } else if (path === "/declared") {
            response.writeHead(200, { "content-length": "100" }).end(Buffer.alloc(100));
          } else if (path === "/streamed") {
            response.writeHead(200);
            response.write(Buffer.alloc(8));
            response.end(Buffer.alloc(8));
          } else response.writeHead(404).end();
        }),
      );
      const options = { maxBytes: 10, ...testNetwork };
      const base = `http://public.test:${server.port}`;
      expect(yield* fetchFailure(`${base}/hop/0`, server.destination, options)).toBe("redirects");
      expect(server.requests).toHaveLength(6);
      expect(yield* fetchFailure(`${base}/declared`, `${server.destination}-1`, options)).toBe(
        "too_large",
      );
      expect(yield* fetchFailure(`${base}/streamed`, `${server.destination}-2`, options)).toBe(
        "too_large",
      );
    }),
  );
});
