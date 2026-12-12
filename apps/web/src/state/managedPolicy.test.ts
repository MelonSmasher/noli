import { ProviderDriverKind, type ManagedPolicySummary } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { managedInstanceLocks } from "./managedPolicy";

const codex = ProviderDriverKind.make("codex");

const policy: ManagedPolicySummary = {
  organization: "Example Corp",
  lockedSettings: [],
  limits: {
    providers: {
      lockedInstanceFields: {
        [codex]: ["config.launchArgs", "config.setupMode"],
      },
    },
  },
};

describe("managedInstanceLocks", () => {
  it("lists the locked instance config keys", () => {
    const locks = managedInstanceLocks(policy, codex);
    expect(locks && [...locks.configKeys]).toEqual(["launchArgs", "setupMode"]);
    expect(locks?.reason).toBe("Managed by Example Corp.");
  });
});
