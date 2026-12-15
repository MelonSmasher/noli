import * as Effect from "effect/Effect";

/** Two cumulative byte counters of one device: received/transmitted, or read/written. */
export type CounterPair = readonly [number, number];

const SECTOR_BYTES = 512;

/** `/proc/net/dev`: bytes received and transmitted per interface. */
export function parseProcNetDev(text: string): Map<string, CounterPair> {
  const interfaces = new Map<string, CounterPair>();
  for (const line of text.split("\n")) {
    const colon = line.indexOf(":");
    if (colon < 0) continue;
    const name = line.slice(0, colon).trim();
    const fields = line
      .slice(colon + 1)
      .trim()
      .split(/\s+/)
      .map(Number);
    const received = fields[0];
    const transmitted = fields[8];
    if (name === "" || received === undefined || transmitted === undefined) continue;
    if (!Number.isFinite(received) || !Number.isFinite(transmitted)) continue;
    interfaces.set(name, [received, transmitted]);
  }
  return interfaces;
}

/** `/proc/diskstats`: bytes read and written per block device (sectors are always 512 bytes). */
export function parseDiskstats(text: string): Map<string, CounterPair> {
  const devices = new Map<string, CounterPair>();
  for (const line of text.split("\n")) {
    const fields = line.trim().split(/\s+/);
    const name = fields[2];
    const read = Number(fields[5]);
    const written = Number(fields[9]);
    if (name === undefined || !Number.isFinite(read) || !Number.isFinite(written)) continue;
    devices.set(name, [read * SECTOR_BYTES, written * SECTOR_BYTES]);
  }
  return devices;
}

export function parseMeminfo(
  text: string,
): { readonly totalBytes: number; readonly availableBytes: number } | null {
  const total = /^MemTotal:\s+(\d+)\s+kB$/m.exec(text)?.[1];
  const available = /^MemAvailable:\s+(\d+)\s+kB$/m.exec(text)?.[1];
  if (total === undefined || available === undefined) return null;
  return { totalBytes: Number(total) * 1024, availableBytes: Number(available) * 1024 };
}

/**
 * Sums per-device deltas. A device on only one side, or whose counter went backwards (reset,
 * replaced), is skipped; with nothing comparable there is no reading.
 */
export function sumCounterDeltas(
  before: ReadonlyMap<string, CounterPair>,
  after: ReadonlyMap<string, CounterPair>,
): CounterPair | null {
  let sum: [number, number] | null = null;
  for (const [key, [first, second]] of after) {
    const previous = before.get(key);
    if (previous === undefined || first < previous[0] || second < previous[1]) continue;
    sum ??= [0, 0];
    sum[0] += first - previous[0];
    sum[1] += second - previous[1];
  }
  return sum;
}

/** At most this many sysfs lookups run at once, leaving libuv's 4-thread pool headroom. */
const CLASSIFY_CONCURRENCY = 2;

/**
 * Remembers which device names are physical. Only names new since the previous call are looked
 * up, and names that disappear are forgotten, so a host churning hundreds of `veth`s costs one
 * lookup per new interface. A name reused by a different kind of device between two calls keeps
 * its old answer until it next disappears.
 */
export function makeDeviceClassifier<E, R>(
  isPhysical: (name: string) => Effect.Effect<boolean, E, R>,
) {
  const known = new Map<string, boolean>();
  return Effect.fnUntraced(function* (names: Iterable<string>) {
    const present = new Set(names);
    for (const name of known.keys()) if (!present.has(name)) known.delete(name);
    const fresh = [...present].filter((name) => !known.has(name));
    yield* Effect.forEach(
      fresh,
      (name) =>
        isPhysical(name).pipe(
          Effect.orElseSucceed(() => false),
          Effect.tap((physical) => Effect.sync(() => known.set(name, physical))),
        ),
      { concurrency: CLASSIFY_CONCURRENCY, discard: true },
    );
    return new Set([...present].filter((name) => known.get(name) === true));
  });
}

/** Only the named devices, or every device but loopback when none is named (a container netns). */
export function selectDevices(
  devices: ReadonlyMap<string, CounterPair>,
  physical: ReadonlySet<string>,
  fallback: "all-but-loopback" | "none",
): Map<string, CounterPair> {
  if (physical.size === 0) {
    return fallback === "none"
      ? new Map()
      : new Map([...devices].filter(([name]) => name !== "lo"));
  }
  return new Map([...devices].filter(([name]) => physical.has(name)));
}
