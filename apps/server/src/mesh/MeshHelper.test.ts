import { describe, expect, it } from "@effect/vitest";

import { reportsForwardedMark } from "./MeshHelper.ts";

describe("reportsForwardedMark", () => {
  it.each([
    ["noli-mesh 0.2.0-rc.8\n", true],
    // Pre-releases compare by number, and a release outranks its candidates.
    ["noli-mesh 0.2.0-rc.10", true],
    ["noli-mesh 0.2.0", true],
    ["noli-mesh 0.3.1", true],
    ["noli-mesh 0.2.0-rc.7", false],
    // A source build is never stamped.
    ["noli-mesh 0.1.0", false],
    ["", false],
    ["noli-mesh", false],
    ["noli-mesh dev", false],
    ["tailscale 1.80.0", false],
    ["noli-mesh 0.2.0-rc.9 extra", false],
    // Malformed versions fail closed rather than read as a release.
    ["noli-mesh 0.2", false],
    ["noli-mesh 0.2.0-", false],
    ["noli-mesh v0.2.0", false],
    ["noli-mesh 0.2.0-rc.08", false],
    // Build metadata is valid SemVer and does not change precedence.
    ["noli-mesh 0.2.0-rc.9+build.42", true],
  ])("%j → %s", (output, expected) => {
    expect(reportsForwardedMark(output)).toBe(expected);
  });
});
