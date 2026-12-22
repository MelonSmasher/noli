/**
 * The live benchmark snapshot usage prices read (port plan §6.5), after Noli's
 * `noli-gateway/src/benchmarks/mod.rs`. Startup prefers the last good copy saved under the state
 * directory, else the bundled pair. `layerRefresh` checks the publisher every 8 hours plus jitter: a
 * valid document replaces the snapshot and is saved; any failure keeps the current one.
 */
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import type * as PlatformError from "effect/PlatformError";
import * as Random from "effect/Random";
import * as Ref from "effect/Ref";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { FetchHttpClient, HttpClient, HttpClientRequest } from "effect/http";

import * as ServerConfig from "../config.ts";
import * as Benchmarks from "./benchmarks.ts";
import { readBundledBenchmark } from "./benchmarks/bundledDocument.ts";

export const REFRESH_INTERVAL_MS = 8 * 60 * 60_000;
const MAX_JITTER_MS = 5 * 60_000;
const FIRST_RETRY_MS = 5 * 60_000;
const FETCH_TIMEOUT = "30 seconds";
const MAX_CLOCK_SKEW_MS = 5 * 60_000;
// JSON-encoding the document as a string may expand escapes.
const MAX_SAVED_BYTES = Benchmarks.MAX_DOCUMENT_BYTES * 2 + 16 * 1024;

export class BenchmarkRefreshError extends Schema.TaggedError<BenchmarkRefreshError>()(
  "BenchmarkRefreshError",
  { detail: Schema.String },
) {
  override get message(): string {
    return this.detail;
  }
}

const refreshError = (detail: string) => new BenchmarkRefreshError({ detail });
const isRefreshError = Schema.is(BenchmarkRefreshError);

/** The last good copy, bound to the source and key that authenticated it. */
const SavedSnapshot = Schema.Struct({
  version: Schema.Literal(1),
  source: Schema.String,
  publicKey: Schema.String,
  checkedAt: Schema.Number,
  document: Schema.String,
});
const SavedSnapshotJson = Schema.fromJsonString(SavedSnapshot);
const decodeSaved = Schema.decodeUnknownEffect(SavedSnapshotJson);
const encodeSaved = Schema.encodeEffect(SavedSnapshotJson);

export class BenchmarkFeed extends Context.Service<
  BenchmarkFeed,
  {
    /** When the publisher was last checked successfully; undefined while on the bundled copy. */
    readonly checkedAt: Effect.Effect<number | undefined>;
    /** Verifies a fetched document; a valid one is saved, then replaces the live snapshot. */
    readonly adopt: (document: Uint8Array) => Effect.Effect<void, BenchmarkRefreshError>;
  }
>()("noli/routing/BenchmarkFeed") {}

export interface BenchmarkFeedOptions {
  readonly publicKeyHex: string;
  readonly bundled: Effect.Effect<
    { readonly models: Uint8Array; readonly provenance: Uint8Array },
    PlatformError.PlatformError | PlatformError.BadArgument,
    FileSystem.FileSystem | Path.Path
  >;
}

const decode = (document: Uint8Array, publicKeyHex: string) =>
  Effect.try({
    try: () => Benchmarks.decodeBenchmarkDocument(document, publicKeyHex),
    catch: (error) =>
      refreshError(error instanceof Error ? error.message : "benchmark document is invalid"),
  });

/** Provides `BenchmarkSnapshots` and `BenchmarkFeed` over one live snapshot. */
export const make = Effect.fn("BenchmarkFeed.make")(function* (options: BenchmarkFeedOptions) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const { stateDir } = yield* ServerConfig.ServerConfig;
  const savedPath = path.join(stateDir, "benchmarks", "snapshot.json");

  const loadSaved = Effect.gen(function* () {
    const info = yield* fs.stat(savedPath).pipe(
      Effect.catchIf(
        (error) => error.reason._tag === "NotFound",
        () => Effect.undefined,
      ),
    );
    if (info === undefined) return undefined;
    if (info.type !== "File" || Number(info.size) > MAX_SAVED_BYTES) {
      return yield* refreshError("saved benchmark snapshot is not a bounded regular file");
    }
    const saved = yield* decodeSaved(yield* fs.readFileString(savedPath));
    const now = yield* Clock.currentTimeMillis;
    if (
      saved.source !== Benchmarks.BENCHMARK_SOURCE_URL ||
      saved.publicKey !== options.publicKeyHex ||
      saved.checkedAt < 0 ||
      saved.checkedAt > now + MAX_CLOCK_SKEW_MS
    ) {
      return yield* refreshError("saved benchmark snapshot binding or freshness mismatch");
    }
    const snapshot = yield* decode(new TextEncoder().encode(saved.document), options.publicKeyHex);
    return { snapshot, checkedAt: saved.checkedAt as number | undefined };
  }).pipe(
    Effect.catch((error) =>
      Effect.logWarning("Saved benchmark snapshot rejected; using the bundled one", {
        detail: error.message,
      }).pipe(Effect.as(undefined)),
    ),
  );

  const loadBundled = options.bundled.pipe(
    Effect.flatMap(({ models, provenance }) =>
      Effect.try({
        try: () => Benchmarks.decodeBundledBenchmarks(models, provenance, options.publicKeyHex),
        catch: (error) =>
          refreshError(error instanceof Error ? error.message : "bundled benchmark is invalid"),
      }),
    ),
    // The pair is part of the build: one that does not verify is a broken build.
    Effect.orDie,
    Effect.map((snapshot) => ({ snapshot, checkedAt: undefined as number | undefined })),
  );

  const state = yield* Ref.make((yield* loadSaved) ?? (yield* loadBundled));

  const adopt = Effect.fn("BenchmarkFeed.adopt")(function* (document: Uint8Array) {
    const snapshot = yield* decode(document, options.publicKeyHex);
    const text = yield* Effect.try({
      try: () => new TextDecoder("utf-8", { fatal: true }).decode(document),
      catch: () => refreshError("benchmark document is not UTF-8"),
    });
    const checkedAt = yield* Clock.currentTimeMillis;
    const contents = yield* encodeSaved({
      version: 1,
      source: Benchmarks.BENCHMARK_SOURCE_URL,
      publicKey: options.publicKeyHex,
      checkedAt,
      document: text,
    }).pipe(Effect.mapError((error) => refreshError(error.message)));
    yield* writeFileStringAtomically({ filePath: savedPath, contents }).pipe(
      Effect.provideService(FileSystem.FileSystem, fs),
      Effect.provideService(Path.Path, path),
      Effect.mapError((error) =>
        refreshError(`saving the benchmark snapshot failed: ${error.message}`),
      ),
    );
    yield* Ref.set(state, { snapshot, checkedAt });
  });

  return Context.make(
    Benchmarks.BenchmarkSnapshots,
    Benchmarks.BenchmarkSnapshots.of({
      current: Ref.get(state).pipe(Effect.map(({ snapshot }) => snapshot)),
    }),
  ).pipe(
    Context.add(
      BenchmarkFeed,
      BenchmarkFeed.of({
        checkedAt: Ref.get(state).pipe(Effect.map(({ checkedAt }) => checkedAt)),
        adopt,
      }),
    ),
  );
});

export const layer = Layer.effectContext(
  make({
    publicKeyHex: Benchmarks.BENCHMARK_PUBLISHER_KEY_HEX,
    bundled: Effect.all({
      models: readBundledBenchmark("models.json"),
      provenance: readBundledBenchmark("provenance.json"),
    }),
  }),
);

const readBounded = <E>(body: Stream.Stream<Uint8Array, E>) =>
  Effect.suspend(() => {
    const chunks: Array<Uint8Array> = [];
    let size = 0;
    return body.pipe(
      Stream.runForEach((chunk) => {
        size += chunk.byteLength;
        if (size > Benchmarks.MAX_DOCUMENT_BYTES) {
          return Effect.fail(refreshError("benchmark response exceeds bounds"));
        }
        chunks.push(chunk);
        return Effect.void;
      }),
      Effect.map(() => Buffer.concat(chunks, size)),
    );
  });

/** One check of the publisher: fetch within bounds, then `adopt`. Failures change nothing. */
export const refresh = Effect.fn("BenchmarkFeed.refresh")(function* () {
  const feed = yield* BenchmarkFeed;
  const http = yield* HttpClient.HttpClient;
  const document = yield* Effect.gen(function* () {
    const response = yield* http.execute(
      HttpClientRequest.get(Benchmarks.BENCHMARK_SOURCE_URL, {
        headers: { accept: "application/json" },
      }),
    );
    if (response.status !== 200) {
      return yield* refreshError(`benchmark fetch returned status ${response.status}`);
    }
    const length = response.headers["content-length"];
    if (length !== undefined && !(Number(length) <= Benchmarks.MAX_DOCUMENT_BYTES)) {
      return yield* refreshError("benchmark response exceeds bounds");
    }
    return yield* readBounded(response.stream);
  }).pipe(
    Effect.provideService(FetchHttpClient.RequestInit, { redirect: "error" }),
    Effect.provideService(HttpClient.TracerPropagationEnabled, false),
    Effect.timeout(FETCH_TIMEOUT),
    Effect.mapError((error) =>
      isRefreshError(error) ? error : refreshError(`benchmark fetch failed: ${error.message}`),
    ),
  );
  yield* feed.adopt(document);
});

/**
 * Checks the publisher once the last good check is 8 hours old, plus a per-process jitter; with
 * none yet, after the jitter alone. Retries back off from 5 minutes, and a run of failures logs once.
 */
export const layerRefresh = Layer.effectDiscard(
  Effect.gen(function* () {
    const feed = yield* BenchmarkFeed;
    const http = yield* HttpClient.HttpClient;
    const jitter = yield* Random.nextIntBetween(0, MAX_JITTER_MS);
    yield* Effect.gen(function* () {
      let failures = 0;
      for (;;) {
        const checkedAt = yield* feed.checkedAt;
        const now = yield* Clock.currentTimeMillis;
        const wait =
          failures > 0
            ? Math.min(FIRST_RETRY_MS * 2 ** (failures - 1), REFRESH_INTERVAL_MS) + jitter
            : checkedAt === undefined
              ? jitter
              : Math.max(0, checkedAt + REFRESH_INTERVAL_MS + jitter - now);
        yield* Effect.sleep(Duration.millis(wait));
        const result = yield* Effect.result(
          refresh().pipe(
            Effect.provideService(BenchmarkFeed, feed),
            Effect.provideService(HttpClient.HttpClient, http),
          ),
        );
        if (Result.isSuccess(result)) {
          failures = 0;
          continue;
        }
        if (failures === 0) {
          yield* Effect.logWarning("Benchmark refresh failed; keeping the current snapshot", {
            detail: result.failure.detail,
          });
        }
        failures += 1;
      }
    }).pipe(Effect.forkScoped);
  }),
);
