import { createSourceControlEnvironmentAtoms } from "@noli/client-runtime/state/source-control";

import { connectionAtomRuntime } from "../connection/runtime";

export function settingsDiscoveryInput(profiles: boolean | undefined) {
  return profiles ? { includeSettingsStatus: true } : {};
}

export const sourceControlEnvironment = createSourceControlEnvironmentAtoms(connectionAtomRuntime);
