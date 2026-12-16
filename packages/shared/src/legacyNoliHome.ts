/** Noli 0.1.x (a different app) keeps its data in ~/.noli, this app's default home; never open or change it. */

import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";

export const LEGACY_NOLI_HOME_PROBES = [
  "server/server.lock",
  "server/server.sock",
  "server/server.pid",
  "server/secrets",
  "server/noli.db",
  "app-server",
  "managed-omp",
] as const;

export type LegacyNoliHomeProbe = (typeof LEGACY_NOLI_HOME_PROBES)[number];
export type LegacyNoliHomeEntry = "directory" | "other" | "missing";

/** The first Noli 0.1.x marker among the `lstat` results for each probe, as shown to the user. */
export function findLegacyNoliHomeMarker(
  entryOf: (probe: LegacyNoliHomeProbe) => LegacyNoliHomeEntry,
): string | undefined {
  for (const probe of LEGACY_NOLI_HOME_PROBES) {
    const entry = entryOf(probe);
    const directoryMarker = !probe.startsWith("server/");
    if (directoryMarker ? entry === "directory" : entry !== "missing") {
      return directoryMarker ? `${probe}/` : probe;
    }
  }
  return undefined;
}

export const legacyNoliHomeMessage = (marker: string) =>
  `This folder belongs to Noli 0.1 (${marker}). Noli will not open or change it. Start with --base-dir <another folder>, or set NOLI_HOME.`;

/** Decides by `lstat` alone: reads, lists and creates nothing in `home`. */
export const inspectLegacyNoliHome = Effect.fn("legacyNoliHome.inspect")(function* (
  home: string,
): Effect.fn.Return<Option.Option<string>, never, FileSystem.FileSystem | Path.Path> {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const entries = new Map(
    yield* Effect.forEach(
      LEGACY_NOLI_HOME_PROBES,
      (probe) =>
        fileSystem.lstat(path.join(home, ...probe.split("/"))).pipe(
          Effect.map((info): LegacyNoliHomeEntry =>
            info.type === "Directory" ? "directory" : "other",
          ),
          Effect.orElseSucceed((): LegacyNoliHomeEntry => "missing"),
          Effect.map((entry) => [probe, entry] as const),
        ),
      { concurrency: "unbounded" },
    ),
  );
  return Option.fromUndefinedOr(
    findLegacyNoliHomeMarker((probe) => entries.get(probe) ?? "missing"),
  );
});
