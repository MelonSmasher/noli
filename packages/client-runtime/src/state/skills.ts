import { WS_METHODS } from "@noli/contracts";
import type { Atom } from "effect/reactivity";

import type { EnvironmentRegistry } from "../connection/registry.ts";
import {
  createEnvironmentRpcCommand,
  createEnvironmentRpcSubscriptionAtomFamily,
} from "./runtime.ts";

/** One machine's skills: the live list with recent operations, reads on demand, and the changes. */
export function createSkillsEnvironmentAtoms<R, E>(
  runtime: Atom.AtomRuntime<EnvironmentRegistry | R, E>,
) {
  return {
    /** Subscribed only while something shows it. */
    state: createEnvironmentRpcSubscriptionAtomFamily(runtime, {
      label: "environment-data:skills:state",
      tag: WS_METHODS.skillsState,
      idleTtlMs: 0,
    }),
    detail: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:skills:detail",
      tag: WS_METHODS.skillsDetail,
    }),
    file: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:skills:file",
      tag: WS_METHODS.skillsFile,
    }),
    install: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:skills:install",
      tag: WS_METHODS.skillsInstall,
    }),
    remove: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:skills:remove",
      tag: WS_METHODS.skillsRemove,
      concurrency: {
        mode: "singleFlight",
        key: ({ environmentId, input }) => JSON.stringify([environmentId, input.name]),
      },
    }),
  };
}
