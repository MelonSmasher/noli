import type { EnvironmentPresentation } from "@noli/client-runtime/connection";
import { createEnvironmentRpcCommand } from "@noli/client-runtime/state/runtime";
import { type EnvironmentId, WS_METHODS } from "@noli/contracts";
import * as Option from "effect/Option";
import { Atom } from "effect/reactivity";
import { shallow } from "zustand/shallow";

import { connectionAtomRuntime } from "../connection/runtime";
import { environmentPresentations } from "../state/presentation";

export const threadReferenceCommands = {
  prepare: createEnvironmentRpcCommand(connectionAtomRuntime, {
    label: "environment-data:thread-references:prepare",
    tag: WS_METHODS.threadReferencesPrepare,
  }),
  delegate: createEnvironmentRpcCommand(connectionAtomRuntime, {
    label: "environment-data:thread-references:delegate",
    tag: WS_METHODS.threadReferencesDelegate,
  }),
  activate: createEnvironmentRpcCommand(connectionAtomRuntime, {
    label: "environment-data:thread-references:activate",
    tag: WS_METHODS.threadReferencesActivate,
  }),
  revoke: createEnvironmentRpcCommand(connectionAtomRuntime, {
    label: "environment-data:thread-references:revoke",
    tag: WS_METHODS.threadReferencesRevoke,
  }),
  status: createEnvironmentRpcCommand(connectionAtomRuntime, {
    label: "environment-data:thread-references:status",
    tag: WS_METHODS.threadReferencesStatus,
  }),
};

/** Whether a machine serves `threadReferences.*`; no reference call goes to one that does not. */
export const servesThreadReferences = (presentation: EnvironmentPresentation | undefined) =>
  presentation?.serverConfig?.environment.capabilities.threadReferences === true;

/**
 * The other machines whose threads a thread on `environmentId` can reference live, by name:
 * both ends must serve references. None for `null`.
 */
export const referenceableEnvironmentsAtom = Atom.family((environmentId: EnvironmentId | null) =>
  Atom.make((get) => {
    const presentations = get(environmentPresentations.presentationsAtom);
    const next = new Map<EnvironmentId, string>();
    if (environmentId !== null && servesThreadReferences(presentations.get(environmentId))) {
      for (const [id, presentation] of presentations) {
        if (id !== environmentId && servesThreadReferences(presentation)) {
          next.set(id, presentation.entry.target.label);
        }
      }
    }
    const previous = Option.getOrNull(get.self<ReadonlyMap<EnvironmentId, string>>());
    return previous !== null && shallow(previous, next) ? previous : next;
  }).pipe(Atom.withLabel(`thread-references:referenceable:${environmentId}`)),
);
