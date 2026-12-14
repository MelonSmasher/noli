import { assert, it } from "@effect/vitest";
import {
  WINDOWS_POLICY_GROUPS,
  WINDOWS_POLICY_LISTS,
  WINDOWS_POLICY_VALUES,
} from "@noli/shared/managedPolicyFile";

import { windowsAdmx } from "./policyTemplates.ts";

// The reader still accepts the keys of removed features so an installed policy keeps loading,
// but the template no longer offers them (port plan 5.1: Connect, telemetry and updates are inert).
const INERT: Record<string, true> = {
  Connect: true,
  Telemetry: true,
  UpdatesMode: true,
  UpdatesFeedUrl: true,
  AllowNightly: true,
  Updates: true,
};

it("gives every registry value the Windows reader accepts a Group Policy control", () => {
  const admx = windowsAdmx();
  for (const name of Object.keys(WINDOWS_POLICY_VALUES)) {
    if (Object.hasOwn(INERT, name)) continue;
    assert.include(admx, `valueName="${name}"`);
  }
  for (const key of Object.keys(WINDOWS_POLICY_LISTS)) {
    assert.include(admx, `key="SOFTWARE\\Policies\\Noli\\Noli\\${key}"`);
  }
  for (const name of Object.keys(WINDOWS_POLICY_GROUPS)) {
    if (Object.hasOwn(INERT, name)) continue;
    assert.include(admx, `valueName="${name}"`);
  }
});
