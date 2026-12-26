import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as NodeNet from "node:net";
import * as NodeTls from "node:tls";

import { WindowsTool } from "../ownerOnlyDirectory.ts";
import {
  claimEndpointFolder,
  openLoopbackEndpoint,
  type ThreadEndpoint,
} from "./DockerThreadEndpoint.ts";

const portOf = (endpoint: ThreadEndpoint) => Number(new URL(endpoint.address).port);

/** Echoes what it hears once the client has ended its side: what `docker run -i` rests on. */
const echoAtEnd = (socket: NodeNet.Socket) => {
  let heard = "";
  socket.on("data", (chunk: Buffer) => (heard += chunk.toString()));
  socket.on("end", () => socket.end(`heard ${heard}`));
  socket.on("error", () => socket.destroy());
};

const open = Effect.fnUntraced(function* (name: string) {
  const fs = yield* FileSystem.FileSystem;
  const base = yield* fs.makeTempDirectoryScoped({ prefix: "noli-docker-endpoint-" });
  return yield* Effect.acquireRelease(
    openLoopbackEndpoint(`${base}/${name}`, echoAtEnd),
    (endpoint) => endpoint.close,
  );
});

const keysOf = Effect.fnUntraced(function* (endpoint: ThreadEndpoint) {
  const fs = yield* FileSystem.FileSystem;
  const folder = endpoint.credentials.DOCKER_CERT_PATH!;
  return {
    ca: yield* fs.readFileString(`${folder}/ca.pem`),
    cert: yield* fs.readFileString(`${folder}/cert.pem`),
    key: yield* fs.readFileString(`${folder}/key.pem`),
  };
});

/** Says hello, ends its side and answers all it is told, or the error that ended it. */
const hello = (port: number, given: NodeTls.ConnectionOptions) =>
  Effect.callback<string>((resume) => {
    const socket = NodeTls.connect({ host: "127.0.0.1", port, ...given });
    let told = "";
    socket.on("data", (chunk: Buffer) => (told += chunk.toString()));
    socket.once("error", (error) => (told += `refused: ${error.message}`));
    socket.once("close", () => resume(Effect.sync(() => told)));
    socket.end("hello");
    return Effect.sync(() => socket.destroy());
  });

describe("a thread's loopback endpoint", () => {
  it.live.each(["TLSv1.2", "TLSv1.3"] as const)(
    "hears its client's input end over %s and still answers",
    (version) =>
      Effect.gen(function* () {
        const endpoint = yield* open("a");
        const keys = yield* keysOf(endpoint);
        // The client checks the server too, so nothing else on the port can pose as Noli.
        const told = yield* hello(portOf(endpoint), {
          ...keys,
          minVersion: version,
          maxVersion: version,
        });
        expect(told).toBe("heard hello");
      }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.live("lets in no client without this thread's key", () =>
    Effect.gen(function* () {
      const endpoint = yield* open("a");
      const own = yield* keysOf(endpoint);
      const other = yield* keysOf(yield* open("b"));
      const port = portOf(endpoint);
      for (const version of ["TLSv1.2", "TLSv1.3"] as const) {
        const only = { rejectUnauthorized: false, minVersion: version, maxVersion: version };
        const withKey = ({ cert, key }: typeof own) => hello(port, { ...only, cert, key });
        expect(yield* withKey(own)).toBe("heard hello");
        expect(yield* withKey(other)).not.toContain("heard");
        expect(yield* hello(port, only)).not.toContain("heard");
      }
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.live("serves nobody whose handshake ends after it closed, and leaves no key behind", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const endpoint = yield* open("a");
      const keys = yield* keysOf(endpoint);
      const raw = NodeNet.connect({ host: "127.0.0.1", port: portOf(endpoint) });
      yield* Effect.promise(() => new Promise<void>((resolve) => raw.once("connect", resolve)));
      // A first handshake: once it has answered, the server has accepted `raw`'s connection too.
      yield* hello(portOf(endpoint), keys);
      yield* endpoint.close;
      const told = yield* hello(0, { ...keys, socket: raw });
      expect(told).not.toContain("heard");
      expect(yield* fs.exists(endpoint.credentials.DOCKER_CERT_PATH!)).toBe(false);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );
});

describe("claimEndpointFolder", () => {
  it.effect("fails when Windows can't make the folder private, so no key is written there", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const base = yield* fs.makeTempDirectoryScoped({ prefix: "noli-docker-endpoint-" });
      // `icacls` fails on a disk with no access lists.
      const claimed = yield* claimEndpointFolder(`${base}/keys`).pipe(
        Effect.provideService(HostProcess.Platform, "win32"),
        Effect.provideService(HostProcess.Environment, { SystemRoot: `${base}/none` }),
        Effect.provideService(WindowsTool, (tool) =>
          tool === "whoami.exe"
            ? Effect.succeed('"box\\user","S-1-5-21-1"')
            : Effect.die(new Error("no access lists here")),
        ),
        Effect.exit,
      );
      expect(Exit.isFailure(claimed)).toBe(true);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );
});
