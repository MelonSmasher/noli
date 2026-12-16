// oxlint-disable effecttsgo/node-builtin-import -- the tests read the bundled pair and damage the saved copy on disk.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { afterEach, describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import { HttpClient, HttpClientResponse } from "effect/http";

import * as ServerConfig from "../config.ts";
import * as BenchmarkFeed from "./BenchmarkFeed.ts";
import * as Benchmarks from "./benchmarks.ts";
import { benchmarkRow, makeBenchmarkSigner } from "./benchmarks.testkit.ts";

const bundledDir = NodePath.join(import.meta.dirname, "benchmarks/bundled");
const { publicKeyHex, signed } = makeBenchmarkSigner();
const firstDocument = signed([benchmarkRow({})]);
const newerDocument = signed([benchmarkRow({}), benchmarkRow({ id: "claude-opus-5-5-low" })]);
const snapshotIdOf = (document: Uint8Array) =>
  Benchmarks.decodeBenchmarkDocument(document, publicKeyHex).snapshotId;

const baseDirs: Array<string> = [];
afterEach(() => {
  for (const dir of baseDirs.splice(0)) NodeFS.rmSync(dir, { recursive: true, force: true });
});
const makeBaseDir = () => {
  const dir = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-benchmarks-"));
  baseDirs.push(dir);
  return dir;
};
const savedPath = (baseDir: string) =>
  NodePath.join(baseDir, "userdata", "benchmarks", "snapshot.json");

const provide = (baseDir: string) =>
  Layer.provideMerge(
    Layer.provideMerge(ServerConfig.layerTest(baseDir, baseDir), NodeServices.layer),
  );

/** The feed over a synthetic bundled pair signed by the test's own key. */
const layerFeed = (baseDir: string) =>
  Layer.effectContext(
    BenchmarkFeed.make({
      publicKeyHex,
      bundled: Effect.succeed({
        models: firstDocument,
        provenance: new TextEncoder().encode(
          JSON.stringify(
            Benchmarks.benchmarkProvenance(
              Benchmarks.decodeBenchmarkDocument(firstDocument, publicKeyHex),
              publicKeyHex,
            ),
          ),
        ),
      }),
    }),
  ).pipe(provide(baseDir));

const serving = (body: Uint8Array, status = 200) =>
  HttpClient.make((request) =>
    Effect.succeed(
      HttpClientResponse.fromWeb(request, new Response(body.slice().buffer, { status })),
    ),
  );

const current = Effect.gen(function* () {
  const snapshots = yield* Benchmarks.BenchmarkSnapshots;
  const feed = yield* BenchmarkFeed.BenchmarkFeed;
  return {
    snapshotId: (yield* snapshots.current).snapshotId,
    checkedAt: yield* feed.checkedAt,
  };
});

const refreshWith = (http: HttpClient.HttpClient) =>
  BenchmarkFeed.refresh().pipe(
    Effect.provideService(HttpClient.HttpClient, http),
    Effect.flip,
    Effect.map((error) => error.detail),
  );

describe("BenchmarkFeed", () => {
  it.effect("loads Noli's bundled pair, verified against its provenance and the pinned key", () =>
    Effect.gen(function* () {
      const baseDir = makeBaseDir();
      const provenance = JSON.parse(
        NodeFS.readFileSync(NodePath.join(bundledDir, "provenance.json"), "utf8"),
      ) as Benchmarks.BenchmarkProvenance;
      const loaded = yield* Effect.gen(function* () {
        const snapshot = yield* (yield* Benchmarks.BenchmarkSnapshots).current;
        return { snapshot, checkedAt: yield* (yield* BenchmarkFeed.BenchmarkFeed).checkedAt };
      }).pipe(Effect.provide(BenchmarkFeed.layer.pipe(provide(baseDir))));
      expect(loaded.snapshot.snapshotId).toBe(provenance.snapshot_id);
      expect(loaded.snapshot.records.length + loaded.snapshot.exclusions.length).toBe(
        provenance.records,
      );
      expect(loaded.snapshot.records.length).toBeGreaterThan(0);
      expect(loaded.checkedAt).toBeUndefined();
      expect(NodeFS.existsSync(savedPath(baseDir))).toBe(false);
    }),
  );

  it("refuses a bundled pair whose provenance pins another digest", () => {
    const models = NodeFS.readFileSync(NodePath.join(bundledDir, "models.json"));
    const provenance = JSON.parse(
      NodeFS.readFileSync(NodePath.join(bundledDir, "provenance.json"), "utf8"),
    ) as Benchmarks.BenchmarkProvenance;
    const wrong = { ...provenance, sha256: "0".repeat(64) };
    expect(() =>
      Benchmarks.decodeBundledBenchmarks(models, new TextEncoder().encode(JSON.stringify(wrong))),
    ).toThrow("bundled benchmark provenance does not match its document");
  });

  it.effect("keeps the current snapshot when a refresh is badly signed or fails", () =>
    Effect.gen(function* () {
      const baseDir = makeBaseDir();
      const forged = makeBenchmarkSigner().signed([benchmarkRow({ id: "forged" })]);
      const results = yield* Effect.gen(function* () {
        const badSignature = yield* refreshWith(serving(forged));
        const unavailable = yield* refreshWith(serving(new Uint8Array(), 503));
        return { badSignature, unavailable, after: yield* current };
      }).pipe(Effect.provide(layerFeed(baseDir)));
      expect(results.badSignature).toBe("benchmark signature verification failed");
      expect(results.unavailable).toBe("benchmark fetch returned status 503");
      expect(results.after).toEqual({
        snapshotId: snapshotIdOf(firstDocument),
        checkedAt: undefined,
      });
      expect(NodeFS.existsSync(savedPath(baseDir))).toBe(false);
    }),
  );

  it.effect("adopts and saves a valid newer document, which the next start prefers", () =>
    Effect.gen(function* () {
      const baseDir = makeBaseDir();
      const refreshed = yield* Effect.gen(function* () {
        yield* BenchmarkFeed.refresh().pipe(
          Effect.provideService(HttpClient.HttpClient, serving(newerDocument)),
        );
        return yield* current;
      }).pipe(Effect.provide(layerFeed(baseDir)));
      expect(refreshed.snapshotId).toBe(snapshotIdOf(newerDocument));
      expect(refreshed.checkedAt).toBeTypeOf("number");
      expect(NodeFS.existsSync(savedPath(baseDir))).toBe(true);

      const restarted = yield* current.pipe(Effect.provide(layerFeed(baseDir)));
      expect(restarted).toEqual(refreshed);
    }),
  );

  it.effect("starts from the bundled pair when the saved copy does not verify", () =>
    Effect.gen(function* () {
      const baseDir = makeBaseDir();
      yield* BenchmarkFeed.refresh().pipe(
        Effect.provideService(HttpClient.HttpClient, serving(newerDocument)),
        Effect.provide(layerFeed(baseDir)),
      );
      const saved = JSON.parse(NodeFS.readFileSync(savedPath(baseDir), "utf8")) as {
        document: string;
      };
      NodeFS.writeFileSync(
        savedPath(baseDir),
        JSON.stringify({ ...saved, document: saved.document.replace("61.25", "99.25") }),
      );
      const restarted = yield* current.pipe(Effect.provide(layerFeed(baseDir)));
      expect(restarted).toEqual({ snapshotId: snapshotIdOf(firstDocument), checkedAt: undefined });
    }),
  );
});
