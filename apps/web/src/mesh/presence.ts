import { useAtomValue } from "@effect/atom-react";
import { type EnvironmentPresentation, meshInstanceId } from "@noli/client-runtime/connection";
import { createEnvironmentRpcSubscriptionAtomFamily } from "@noli/client-runtime/state/runtime";
import { type EnvironmentId, type MeshPresence, WS_METHODS } from "@noli/contracts";
import { AsyncResult, Atom } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";
import { environmentPresentations } from "../state/presentation";
import { usePrimaryEnvironmentId } from "../state/environments";

/**
 * What this machine's own server saw of its paired devices: the whole snapshot, pushed again
 * only when something shown changed. Host-local, so only the primary environment is asked.
 */
const meshPresenceAtom = createEnvironmentRpcSubscriptionAtomFamily(connectionAtomRuntime, {
  label: "environment-data:mesh:presence",
  tag: WS_METHODS.subscribeMeshPresence,
  idleTtlMs: 5_000,
});

const NO_MESH_PRESENCE = Atom.make<AsyncResult.AsyncResult<MeshPresence, unknown>>(
  AsyncResult.initial(),
).pipe(Atom.withLabel("mesh:presence:none"));

export const meshPresenceAtomFor = (
  primaryEnvironmentId: EnvironmentId | null,
): Atom.Atom<AsyncResult.AsyncResult<MeshPresence, unknown>> =>
  primaryEnvironmentId === null
    ? NO_MESH_PRESENCE
    : meshPresenceAtom({ environmentId: primaryEnvironmentId, input: {} });

/** This machine's presence snapshot, or null until its server sent one. */
export function useMeshPresence(): MeshPresence | null {
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  return AsyncResult.getOrElse(useAtomValue(meshPresenceAtomFor(primaryEnvironmentId)), () => null);
}

/** The registered environment of each paired server, by its Mesh instance id. */
export function useMeshServerEnvironments(): ReadonlyMap<string, EnvironmentPresentation> {
  const presentations = useAtomValue(environmentPresentations.presentationsAtom);
  const byInstance = new Map<string, EnvironmentPresentation>();
  for (const presentation of presentations.values()) {
    const instanceId = meshInstanceId(presentation.entry.target);
    if (instanceId !== null) byInstance.set(instanceId, presentation);
  }
  return byInstance;
}
