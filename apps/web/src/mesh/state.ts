import { createEnvironmentRpcSubscriptionAtomFamily } from "@noli/client-runtime/state/runtime";
import { type EnvironmentId, type MeshStatus, WS_METHODS } from "@noli/contracts";
import { AsyncResult, Atom } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";
import * as MeshApi from "./api";

/**
 * This machine's Mesh status, pushed by its own server as the helper reports changes; an
 * incoming pairing request appears without anything here asking for it. Subscribed only while
 * something shows it.
 */
const meshStatusAtom = createEnvironmentRpcSubscriptionAtomFamily(connectionAtomRuntime, {
  label: "environment-data:mesh:status",
  tag: WS_METHODS.subscribeMeshStatus,
  idleTtlMs: 5_000,
});

const NO_MESH_STATUS = Atom.make<AsyncResult.AsyncResult<MeshStatus, unknown>>(
  AsyncResult.initial(),
).pipe(Atom.withLabel("mesh:status:none"));

/** The status from this machine's own server, the primary environment. */
export const meshStatusAtomFor = (
  primaryEnvironmentId: EnvironmentId | null,
): Atom.Atom<AsyncResult.AsyncResult<MeshStatus, unknown>> =>
  primaryEnvironmentId === null
    ? NO_MESH_STATUS
    : meshStatusAtom({ environmentId: primaryEnvironmentId, input: {} });

/**
 * Incoming pairing requests the user closed without deciding: they stay pending, and their
 * prompt opens again only when something clears them here.
 */
export const meshPairingsSetAsideAtom = Atom.make<ReadonlySet<string>>(new Set<string>()).pipe(
  Atom.keepAlive,
  Atom.withLabel("mesh:pairings:set-aside"),
);

/**
 * This machine's OpenSSH aliases for its paired machines, read again whenever the paired
 * machines change (keyed by their ids), and after writing them.
 */
export const meshSshStatusAtom = Atom.family((_pairedInstanceIds: string) =>
  Atom.make(MeshApi.sshStatus).pipe(Atom.withLabel("mesh:ssh")),
);
