import { createAccountsEnvironmentAtoms } from "@noli/client-runtime/state/accounts";

import { connectionAtomRuntime } from "../connection/runtime";

import { serverEnvironment } from "./server";

export const accounts = createAccountsEnvironmentAtoms(
  connectionAtomRuntime,
  serverEnvironment.configValueAtom,
);
