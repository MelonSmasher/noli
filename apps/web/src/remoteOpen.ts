import { type ConnectionTarget, meshInstanceId } from "@noli/client-runtime/connection";
import {
  AuthAccessWriteScope,
  type EditorId,
  type EnvironmentId,
  MESH_SSH_EDITOR_IDS,
} from "@noli/contracts";
import * as Option from "effect/Option";
import { Atom } from "effect/reactivity";
import { useAtomValue } from "@effect/atom-react";

import { isDesktopLocalConnectionTarget } from "~/connection/desktopLocal";
import { isLoopbackHostname } from "~/environments/primary/target";
import { usePrimaryEnvironmentId } from "~/state/environments";
import { environmentPresentations } from "~/state/presentation";
import { hostEnvironmentIdAtom, primaryEnvironmentIdAtom } from "~/state/primaryEnvironment";
import { serverEnvironment } from "~/state/server";
import { useEnvironmentScope } from "~/state/session";

/**
 * `mesh-ssh`: the workspace is on a paired machine. This machine's server opens it in a local
 * editor over that machine's managed OpenSSH alias; the paired machine never launches anything.
 */
export type RemoteOpenState =
  | { readonly mode: "local-exec" }
  | { readonly mode: "mesh-ssh"; readonly instanceId: string }
  | { readonly mode: "remote-unavailable" };

export type RemoteOpenMode = RemoteOpenState["mode"];

export interface RemoteOpenResolution {
  readonly state: RemoteOpenState;
  readonly isResolved: boolean;
}

const LOCAL_EXEC: RemoteOpenState = { mode: "local-exec" };
const REMOTE_UNAVAILABLE: RemoteOpenState = { mode: "remote-unavailable" };
const UNRESOLVED_REMOTE_OPEN: RemoteOpenResolution = {
  state: LOCAL_EXEC,
  isResolved: false,
};

function parseHostname(url: string): string | null {
  try {
    return new URL(url).hostname;
  } catch {
    return null;
  }
}

export function resolveRemoteOpenState(input: {
  readonly target: ConnectionTarget | null;
  readonly isDesktopRenderer: boolean;
  readonly hostEnvironmentId: string | null;
}): RemoteOpenState {
  const { target } = input;
  if (target === null || target.environmentId === input.hostEnvironmentId) {
    return LOCAL_EXEC;
  }
  if (target._tag === "PrimaryConnectionTarget") {
    // Desktop owns its primary even at a non-loopback WSL2 NAT address.
    if (input.isDesktopRenderer) {
      return LOCAL_EXEC;
    }
    const hostname = parseHostname(target.httpBaseUrl);
    if (hostname !== null && isLoopbackHostname(hostname)) {
      return LOCAL_EXEC;
    }
  } else if (isDesktopLocalConnectionTarget(target)) {
    return LOCAL_EXEC;
  }
  // A Mesh route is a loopback port of this machine's own server, so that server is here.
  const instanceId = meshInstanceId(target);
  if (instanceId !== null) return { mode: "mesh-ssh", instanceId };

  return REMOTE_UNAVAILABLE;
}

const sameState = (a: RemoteOpenState, b: RemoteOpenState) =>
  a.mode === b.mode &&
  (a.mode !== "mesh-ssh" || (b.mode === "mesh-ssh" && a.instanceId === b.instanceId));

// Config pushes recreate presentations; preserve equal resolutions to avoid re-rendering file links.
const remoteOpenResolutionAtom = Atom.family((environmentId: EnvironmentId) =>
  Atom.make((get): RemoteOpenResolution => {
    const presentation = get(environmentPresentations.presentationAtom(environmentId));
    const entry = presentation?.entry ?? null;
    if (entry === null) {
      return UNRESOLVED_REMOTE_OPEN;
    }
    const next: RemoteOpenResolution = {
      state: resolveRemoteOpenState({
        target: entry.target,
        isDesktopRenderer: window.desktopBridge !== undefined,
        hostEnvironmentId: get(hostEnvironmentIdAtom),
      }),
      isResolved: true,
    };
    const previous = Option.getOrNull(get.self<RemoteOpenResolution>());
    return previous !== null && previous.isResolved && sameState(previous.state, next.state)
      ? previous
      : next;
  }).pipe(Atom.withLabel(`remote-open-resolution:${environmentId}`)),
);

const UNRESOLVED_REMOTE_OPEN_ATOM = Atom.make(UNRESOLVED_REMOTE_OPEN);

export function useRemoteOpenResolution(environmentId: EnvironmentId | null): RemoteOpenResolution {
  return useAtomValue(
    environmentId === null ? UNRESOLVED_REMOTE_OPEN_ATOM : remoteOpenResolutionAtom(environmentId),
  );
}

export function useRemoteOpenState(environmentId: EnvironmentId | null): RemoteOpenState {
  return useRemoteOpenResolution(environmentId).state;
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
