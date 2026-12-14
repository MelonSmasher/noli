import type { FleetUsageReading } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { mergeReading, readingVersion } from "./fleetUsageReadingMerge.ts";

const accountId = "6f1d3c2b-8a4e-4f5d-9c7b-0e1a2b3c4d5e";
const limits = (usedPercent: number) => ({
  checkedAt: "2026-12-14T23:00:00.000Z",
  windows: [{ id: "five_hour", kind: "session" as const, label: "Session", usedPercent }],
});

describe("mergeReading", () => {
  it("keeps each part's newest and converges whatever the order", () => {
    const fromA: FleetUsageReading = {
      accountId,
      observation: { author: "a", at: 100, limits: limits(40), answered: { c: 2 } },
      attempt: { author: "a", at: 100, status: "ok" },
      demand: { c: { seq: 3, urgent: 0 } },
    };
    // B took the account over and then failed: its later failure must not hide A's reading.
    const fromB: FleetUsageReading = {
      accountId,
      reader: { holder: "b", epoch: 1 },
      attempt: { author: "b", at: 200, status: "failed" },
      demand: { c: { seq: 2, urgent: 2 } },
    };
    const merged = mergeReading(fromA, fromB);
    expect(merged).toEqual({
      accountId,
      reader: { holder: "b", epoch: 1 },
      observation: fromA.observation,
      attempt: fromB.attempt,
      // c's urgent 2 is answered; its ordinary 3 still waits.
      demand: { c: { seq: 3, urgent: 2 } },
    });
    expect(readingVersion(mergeReading(fromB, fromA))).toBe(readingVersion(merged));
    expect(mergeReading(merged, merged)).toEqual(merged);
  });

  it("drops demand once answered, and breaks ties by epoch, then holder or author", () => {
    const answered = mergeReading(
      { accountId, demand: { c: { seq: 2, urgent: 2 } } },
      {
        accountId,
        reader: { holder: "z", epoch: 2 },
        observation: { author: "a", at: 5, limits: limits(10), answered: { c: 2 } },
      },
    );
    expect(answered.demand).toBeUndefined();

    const tie = mergeReading(
      { ...answered, reader: { holder: "m", epoch: 2 } },
      {
        accountId,
        reader: { holder: "z", epoch: 2 },
        observation: { author: "b", at: 5, limits: limits(20), answered: {} },
      },
    );
    expect(tie.reader).toEqual({ holder: "m", epoch: 2 });
    expect(tie.observation?.author).toBe("b");
  });
});
