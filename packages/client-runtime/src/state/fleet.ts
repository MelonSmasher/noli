import { WS_METHODS } from "@noli/contracts";
import type { Atom } from "effect/reactivity";

import type { EnvironmentRegistry } from "../connection/registry.ts";
import {
  createEnvironmentRpcCommand,
  createEnvironmentRpcSubscriptionAtomFamily,
} from "./runtime.ts";

/** Fleet sync on one environment's own server: its view, and the changes a client may ask for. */
export function createFleetEnvironmentAtoms<R, E>(
  runtime: Atom.AtomRuntime<EnvironmentRegistry | R, E>,
) {
  return {
    /** Subscribed only while something shows it. */
    view: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:fleet:view",
      tag: WS_METHODS.subscribeFleet,
      idleTtlMs: 5_000,
    }),
    setGrant: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:fleet:set-grant",
      tag: WS_METHODS.fleetSetGrant,
    }),
    resolveConflict: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:fleet:resolve-conflict",
      tag: WS_METHODS.fleetResolveConflict,
    }),
    approveKey: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:fleet:approve-key",
      tag: WS_METHODS.fleetApproveKey,
    }),
    setScope: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:fleet:set-scope",
      tag: WS_METHODS.fleetSetScope,
    }),
    setTargets: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:fleet:set-targets",
      tag: WS_METHODS.fleetSetTargets,
    }),
    setClientSettings: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:fleet:set-client-settings",
      tag: WS_METHODS.fleetSetClientSettings,
    }),
  };
}
