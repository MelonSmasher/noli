import { expect, it } from "@effect/vitest";

import { approvalRole } from "./mesh.ts";

it("approves chat only or fleet sync, never both", () => {
  expect(approvalRole({ chatOnly: false, fleetSync: false })).toBe("control");
  expect(approvalRole({ chatOnly: true, fleetSync: false })).toBe("control_no_ssh");
  expect(approvalRole({ chatOnly: false, fleetSync: true })).toBe("control_fleet_sync");
  expect(approvalRole({ chatOnly: true, fleetSync: true })).toEqual({
    conflict: "--chat-only and --fleet-sync cannot be combined: chat only never syncs.",
  });
});
