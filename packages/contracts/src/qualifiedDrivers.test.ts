import { describe, expect, it } from "vite-plus/test";

import { isQualifiedDriver, qualifiedOnly } from "./qualifiedDrivers.ts";

describe("qualifiedOnly", () => {
  it("drops drivers that are not qualified, including ones it has never seen, and keeps order", () => {
    expect(
      qualifiedOnly([
        { driverKind: "codex", id: 1 },
        { driverKind: "cursor", id: 2 },
        { driverKind: "antigravity", id: 3 },
        { driverKind: "someFutureDriver", id: 4 },
        { driverKind: "claudeAgent", id: 5 },
        { driverKind: "localAcp", id: 6 },
      ]).map((entry) => entry.id),
    ).toEqual([1, 3, 5]);
    expect(
      qualifiedOnly([
        { kind: "pi" },
        { kind: "claudeAgent" },
        { kind: "codex" },
        { kind: "opencode" },
      ]).map((entry) => entry.kind),
    ).toEqual(["claudeAgent", "codex", "opencode"]);
    expect(isQualifiedDriver("acpRegistry")).toBe(false);
  });
});
