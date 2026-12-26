import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as NetService from "@noli/shared/Net";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import { Command } from "effect/cli";
import * as HttpClient from "effect/http/HttpClient";
import * as HttpClientResponse from "effect/http/HttpClientResponse";
import * as TestConsole from "effect/testing/TestConsole";

import {
  makePersistedServerRuntimeState,
  persistServerRuntimeState,
} from "../serverRuntimeState.ts";
import { mcpCommand } from "./mcp.ts";

/** Runs the command against a server that answers with `status`, and returns what it printed. */
const mcpUrl = Effect.fnUntraced(function* (args: ReadonlyArray<string>, status = 200) {
  const asked: Array<string> = [];
  yield* Command.runWith(mcpCommand, { version: "0.0.0" })(["url", ...args]).pipe(
    Effect.provideService(
      HttpClient.HttpClient,
      HttpClient.make((request) => {
        asked.push(request.url);
        return Effect.succeed(HttpClientResponse.fromWeb(request, new Response("{}", { status })));
      }),
    ),
  );
  return { asked, out: yield* TestConsole.logLines, err: yield* TestConsole.errorLines };
});

const runningServer = Effect.fnUntraced(function* () {
  const path = yield* Path.Path;
  const baseDir = yield* (yield* FileSystem.FileSystem).makeTempDirectoryScoped({
    prefix: "noli-mcp-url-",
  });
  yield* persistServerRuntimeState({
    path: path.join(baseDir, "userdata", "server-runtime.json"),
    state: yield* makePersistedServerRuntimeState({ config: { devUrl: undefined }, port: 4_321 }),
  });
  return baseDir;
});

const layer = Layer.mergeAll(NodeServices.layer, NodeCrypto.layer, NetService.layer);

describe("noli mcp url", () => {
  it.effect("prints only the URL on standard output, bare or as JSON", () =>
    Effect.gen(function* () {
      const baseDir = yield* runningServer();
      const plain = yield* mcpUrl(["--base-dir", baseDir]);
      expect(plain.out).toEqual(["http://127.0.0.1:4321/mcp"]);
      expect(plain.asked).toEqual(["http://127.0.0.1:4321/.well-known/noli/environment"]);
      expect(plain.err.join("\n")).toContain("Only agents on this machine");
      const json = yield* mcpUrl(["--base-dir", baseDir, "--json"]);
      expect(json.out.at(-1)).toBe('{"url":"http://127.0.0.1:4321/mcp"}');
    }).pipe(Effect.scoped, Effect.provide(layer)),
  );

  it.effect("prints no URL when the server does not answer", () =>
    Effect.gen(function* () {
      const baseDir = yield* runningServer();
      const error = yield* Effect.flip(mcpUrl(["--base-dir", baseDir], 503));
      expect(String(error)).toContain("did not answer");
      expect(yield* TestConsole.logLines).toEqual([]);
    }).pipe(Effect.scoped, Effect.provide(layer)),
  );

  it.effect("says no server runs, and creates no Noli home to say it", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const parent = yield* fs.makeTempDirectoryScoped({ prefix: "noli-mcp-url-" });
      const missing = `${parent}/home`;
      const error = yield* Effect.flip(mcpUrl(["--base-dir", missing]));
      expect(String(error)).toContain("No running Noli server uses");
      expect(yield* fs.exists(missing)).toBe(false);
    }).pipe(Effect.scoped, Effect.provide(layer)),
  );
});
