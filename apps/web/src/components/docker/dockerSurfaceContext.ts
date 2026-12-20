import {
  AuthSettingsWriteScope,
  AuthTerminalOperateScope,
  type DockerResourceScope,
  type EnvironmentId,
} from "@noli/contracts";
import { createContext, use, useSyncExternalStore } from "react";

import { getDocumentActivity, subscribeDocumentActivity } from "../../lib/documentActivity";
import { useOwnerWindow } from "../../lib/ownerWindow";
import { useServerConfigs } from "../../state/entities";
import { useEnvironmentScope } from "../../state/session";

/** What every part of a map or thread block shares: one machine, its scope and what you may do. */
export interface DockerSurface {
  readonly environmentId: EnvironmentId;
  readonly scope: DockerResourceScope;
  /** Logs, stop, start, remove, Keep and Revoke (the terminal scope). */
  readonly operate: boolean;
  /** Prune and Clean up (the settings scope). */
  readonly clean: boolean;
  /** The machine serves volume files and you may read them. */
  readonly browse: boolean;
}

export const DockerSurfaceContext = createContext<DockerSurface | null>(null);

export function useDockerSurface(): DockerSurface {
  const surface = use(DockerSurfaceContext);
  if (surface === null) throw new Error("A Docker schematic needs its surface.");
  return surface;
}

export function useDockerSurfaceValue(
  environmentId: EnvironmentId,
  scope: DockerResourceScope,
): DockerSurface {
  const operate = useEnvironmentScope(environmentId, AuthTerminalOperateScope);
  const clean = useEnvironmentScope(environmentId, AuthSettingsWriteScope);
  const volumeFiles =
    useServerConfigs().get(environmentId)?.environment.capabilities.dockerVolumeFiles === true;
  // Volume files need the terminal scope: a volume can hold secrets a terminal could read anyway.
  return { environmentId, scope, operate, clean, browse: volumeFiles && operate };
}

/** Docker's live subscriptions drop while their window is hidden. */
export function useDocumentVisible() {
  const view = useOwnerWindow();
  return useSyncExternalStore(
    (listener) => subscribeDocumentActivity(listener, view),
    () => getDocumentActivity(view).visible,
    () => true,
  );
}
