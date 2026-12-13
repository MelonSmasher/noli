import { type ConnectionTarget, meshInstanceId } from "@noli/client-runtime/connection";
import { AuthAccessWriteScope, type EditorId, MESH_SSH_EDITOR_IDS } from "@noli/contracts";
import * as Option from "effect/Option";
import { Atom } from "effect/reactivity";
import { useAtomValue } from "@effect/atom-react";

import type { RemoteOpenResolution, RemoteOpenState } from "~/remoteOpen";
import { usePrimaryEnvironmentId } from "~/state/environments";
import { primaryEnvironmentIdAtom } from "~/state/primaryEnvironment";
import { serverEnvironment } from "~/state/server";
import { useEnvironmentScope } from "~/state/session";

/**
 * A workspace on a paired machine, or null. A Mesh route is a loopback port of this machine's own
 * server, so that server is here and opens the workspace over the paired machine's SSH alias.
 */
export function meshRemoteOpenState(target: ConnectionTarget): RemoteOpenState | null {
  const instanceId = meshInstanceId(target);
  return instanceId === null ? null : { mode: "mesh-ssh", instanceId };
}

const NO_EDITORS: ReadonlyArray<EditorId> = [];

// Config pushes recreate the list; keep an equal one so file links in every message stay rendered.
const meshSshEditorsAtom = Atom.make((get): ReadonlyArray<EditorId> => {
  const editors =
    get(serverEnvironment.configValueAtom(get(primaryEnvironmentIdAtom)))?.availableEditors.filter(
      (editor) => MESH_SSH_EDITOR_IDS.includes(editor),
    ) ?? NO_EDITORS;
  const previous = Option.getOrNull(get.self<ReadonlyArray<EditorId>>());
  return previous !== null &&
    previous.length === editors.length &&
    previous.every((editor, index) => editor === editors[index])
    ? previous
    : editors;
}).pipe(Atom.withLabel("mesh-ssh-editors"));

/**
 * The editors to offer: the environment's own, or for a workspace on a paired machine, this
 * machine's editors that open a folder over SSH. No other editor is offered for it.
 */
export function useOpenInEditors(
  remote: RemoteOpenState,
  availableEditors: ReadonlyArray<EditorId>,
): ReadonlyArray<EditorId> {
  const meshEditors = useAtomValue(meshSshEditorsAtom);
  return remote.mode === "mesh-ssh" ? meshEditors : availableEditors;
}

/** A workspace on a paired machine opens through this machine's server, which Mesh access governs. */
export function useCanOpenOverMesh(resolution: RemoteOpenResolution): boolean {
  const canUseMesh = useEnvironmentScope(usePrimaryEnvironmentId(), AuthAccessWriteScope);
  return resolution.isResolved && resolution.state.mode === "mesh-ssh" && canUseMesh;
}
