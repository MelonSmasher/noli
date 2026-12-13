import { createSkillsEnvironmentAtoms } from "@noli/client-runtime/state/skills";

import { connectionAtomRuntime } from "../connection/runtime";

export const skillsEnvironment = createSkillsEnvironmentAtoms(connectionAtomRuntime);
