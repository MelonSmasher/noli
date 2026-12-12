import { createAccountsEnvironmentAtoms } from "@noli/client-runtime/state/accounts";

import { connectionAtomRuntime } from "../connection/runtime";

export const accounts = createAccountsEnvironmentAtoms(connectionAtomRuntime);
