import { DEV_DRIVERS, QUALIFIED_DRIVERS } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { providerClients } from "./providerClients.ts";

describe("providerClients", () => {
  it("registers only the qualified drivers and the dev driver", () => {
    expect(
      providerClients.definitions.map((definition) => definition.driverKind).toSorted(),
    ).toEqual([...QUALIFIED_DRIVERS, ...DEV_DRIVERS].toSorted());
  });
});
