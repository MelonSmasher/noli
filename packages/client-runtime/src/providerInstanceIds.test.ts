import { describe, expect, it } from "vite-plus/test";

import { deriveAvailableInstanceId } from "./providerInstanceIds.ts";

describe("deriveAvailableInstanceId", () => {
  it("derives a collision-free instance id without exceeding the slug limit", () => {
    const derive = (label: string) => `localAcp_${label}`;
    const existing = new Set(["localAcp_gemini", "localAcp_gemini_2"]);

    expect(deriveAvailableInstanceId(derive, "gemini", existing)).toBe("localAcp_gemini_3");

    const longBase = `localAcp_${"a".repeat(51)}`;
    expect(deriveAvailableInstanceId(() => longBase, "ignored", new Set([longBase]))).toHaveLength(
      62,
    );
  });
});
