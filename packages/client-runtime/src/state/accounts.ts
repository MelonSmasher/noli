import { WS_METHODS } from "@noli/contracts";
import type { Atom } from "effect/reactivity";

import type { EnvironmentRegistry } from "../connection/registry.ts";
import {
  createEnvironmentRpcCommand,
  createEnvironmentRpcQueryAtomFamily,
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
    /** A forge account's device sign-in: start returns the code, wait the signed-in account. */
    startSignIn: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:sign-in-start",
      tag: WS_METHODS.accountsSignInStart,
    }),
    waitForSignIn: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:sign-in-wait",
      tag: WS_METHODS.accountsSignInWait,
    }),
    cancelSignIn: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:sign-in-cancel",
      tag: WS_METHODS.accountsSignInCancel,
    }),
    signInWithToken: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:sign-in-token",
      tag: WS_METHODS.accountsSignInWithToken,
    }),
    /** The forge account a write in a checkout acts as, from the server's binding for it. */
    forgeActing: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:accounts:forge-acting",
      tag: WS_METHODS.accountsForgeActing,
      staleTimeMs: 30_000,
    }),
  };
}
