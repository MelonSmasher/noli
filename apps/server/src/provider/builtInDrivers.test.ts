import { DEV_DRIVERS, QUALIFIED_DRIVERS } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { BUILT_IN_DRIVERS, BUILT_IN_USAGE_DRIVERS } from "./builtInDrivers.ts";
import { TEST_DRIVERS } from "./testDrivers.ts";

describe("builtInDrivers", () => {
  it("registers exactly the qualified drivers", () => {
    expect(BUILT_IN_DRIVERS.map((driver) => driver.driverKind).toSorted()).toEqual(
      [...QUALIFIED_DRIVERS].toSorted(),
    );
  });

  it("reads usage only for qualified drivers", () => {
    for (const driver of BUILT_IN_USAGE_DRIVERS) {
      expect(QUALIFIED_DRIVERS).toContain(driver.driverKind);
    }
  });

  it("builds only the dev drivers as test drivers", () => {
    expect(TEST_DRIVERS.map((driver) => driver.driverKind)).toEqual([...DEV_DRIVERS]);
  });
});
