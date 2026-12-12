import { WS_METHODS } from "@noli/contracts";
import type { Atom } from "effect/reactivity";

import type { EnvironmentRegistry } from "../connection/registry.ts";
import {
  createEnvironmentRpcCommand,
  createEnvironmentRpcSubscriptionAtomFamily,
} from "./runtime.ts";

/** One environment's accounts: the list, and the changes a client may ask for. */
export function createAccountsEnvironmentAtoms<R, E>(
  runtime: Atom.AtomRuntime<EnvironmentRegistry | R, E>,
) {
  return {
    /** Subscribed only while something shows it. */
    list: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:accounts:list",
      tag: WS_METHODS.accountsList,
      idleTtlMs: 5_000,
    }),
    add: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:add",
      tag: WS_METHODS.accountsAdd,
    }),
    update: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:update",
      tag: WS_METHODS.accountsUpdate,
    }),
    remove: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:remove",
      tag: WS_METHODS.accountsRemove,
    }),
  };
}
