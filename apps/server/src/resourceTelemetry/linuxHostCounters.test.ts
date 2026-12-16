import { assert, describe, it } from "@effect/vitest";
import * as Effect from "effect/Effect";

import {
  makeDeviceClassifier,
  parseDiskstats,
  parseMeminfo,
  parseProcNetDev,
  selectDevices,
  sumCounterDeltas,
} from "./linuxHostCounters.ts";

const NET_DEV = `Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:    5000      10    0    0    0     0          0         0     5000      10    0    0    0     0       0          0
  eth0: 1048576    900    0    0    0     0          0         0   65536     400    0    0    0     0       0          0
veth12ab:  777       3    0    0    0     0          0         0      888       4    0    0    0     0       0          0
`;

const DISKSTATS = `   7       0 loop0 50 0 400 10 0 0 0 0 0 10 10 0 0 0 0 0 0
 259       0 nvme0n1 1000 0 2048 300 500 0 4096 200 0 400 500 0 0 0 0 0 0
 259       1 nvme0n1p1 990 0 2000 290 490 0 4000 190 0 390 480 0 0 0 0 0 0
 253       0 dm-0 900 0 1800 250 450 0 3600 180 0 350 430 0 0 0 0 0 0
`;

describe("Linux host counters", () => {
  it("reads bytes received and transmitted per interface", () => {
    const interfaces = parseProcNetDev(NET_DEV);
    assert.deepStrictEqual(
      [...interfaces],
      [
        ["lo", [5000, 5000]],
        ["eth0", [1048576, 65536]],
        ["veth12ab", [777, 888]],
      ],
    );
  });

  it("reads bytes from 512-byte sectors per block device", () => {
    const devices = parseDiskstats(DISKSTATS);
    assert.deepStrictEqual(devices.get("nvme0n1"), [2048 * 512, 4096 * 512]);
    assert.strictEqual(devices.size, 4);
  });

  it("reads total and available memory", () => {
    assert.deepStrictEqual(parseMeminfo("MemTotal: 8 kB\nMemFree: 1 kB\nMemAvailable: 6 kB\n"), {
      totalBytes: 8 * 1024,
      availableBytes: 6 * 1024,
    });
    assert.strictEqual(parseMeminfo("MemTotal: 8 kB\n"), null);
  });

  it("sums deltas of devices on both sides, skipping new, gone and reset ones", () => {
    const before = new Map([
      ["a", [100, 10] as const],
      ["b", [50, 5] as const],
      ["reset", [900, 900] as const],
      ["gone", [1, 1] as const],
    ]);
    const after = new Map([
      ["a", [160, 12] as const],
      ["b", [70, 5] as const],
      ["reset", [3, 3] as const],
      ["new", [500, 500] as const],
    ]);
    assert.deepStrictEqual(sumCounterDeltas(before, after), [80, 2]);
    assert.strictEqual(sumCounterDeltas(new Map([["a", [1, 1]]]), new Map([["b", [2, 2]]])), null);
  });

  it("keeps only physical devices, or every interface but loopback in a container", () => {
    const interfaces = parseProcNetDev(NET_DEV);
    assert.deepStrictEqual(
      [...selectDevices(interfaces, new Set(["eth0"]), "all-but-loopback").keys()],
      ["eth0"],
    );
    assert.deepStrictEqual(
      [...selectDevices(interfaces, new Set(), "all-but-loopback").keys()],
      ["eth0", "veth12ab"],
    );
    assert.strictEqual(selectDevices(parseDiskstats(DISKSTATS), new Set(), "none").size, 0);
  });

  it.effect("looks up only names it has not seen, and forgets names that disappear", () =>
    Effect.gen(function* () {
      const lookups: Array<string> = [];
      const classify = makeDeviceClassifier((name) =>
        Effect.sync(() => {
          lookups.push(name);
          return name.startsWith("eth");
        }),
      );
      const veths = Array.from({ length: 300 }, (_, index) => `veth${index}`);

      const physical = yield* classify(["lo", "eth0", ...veths]);
      assert.deepStrictEqual([...physical], ["eth0"]);
      assert.strictEqual(lookups.length, 302);

      // One more interface on a host with hundreds costs one lookup.
      lookups.length = 0;
      yield* classify(["lo", "eth0", ...veths, "veth300"]);
      assert.deepStrictEqual(lookups, ["veth300"]);

      // A removed name is forgotten, so it is looked up again if it comes back.
      lookups.length = 0;
      yield* classify(["lo", "eth0"]);
      assert.deepStrictEqual(lookups, []);
      yield* classify(["lo", "eth0", "veth0"]);
      assert.deepStrictEqual(lookups, ["veth0"]);
    }),
  );
});
