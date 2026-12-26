import { createDockerEnvironmentAtoms } from "@noli/client-runtime/state/docker";

import { connectionAtomRuntime } from "../connection/runtime";

export const dockerEnvironment = createDockerEnvironmentAtoms(connectionAtomRuntime);
