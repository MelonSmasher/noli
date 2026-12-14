/**
 * Noli's bundled benchmark pair in `bundled/`, kept byte for byte because provenance pins the
 * document's SHA-256. From source the files are read beside this module; the server build replaces
 * the module with their bytes inlined (`noli:benchmark-bundle` in apps/server/vite.config.ts), so
 * dist, the single executable and the desktop app carry them.
 */
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

export type BundledBenchmarkFile = "models.json" | "provenance.json";

export const readBundledBenchmark = Effect.fn("BenchmarkFeed.readBundled")(function* (
  name: BundledBenchmarkFile,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  return yield* fs.readFile(yield* path.fromFileUrl(new URL(`bundled/${name}`, import.meta.url)));
});
