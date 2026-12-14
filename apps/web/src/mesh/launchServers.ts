import { Atom } from "effect/reactivity";

import {
  readLocalStorageValue,
  subscribeLocalStorageKey,
  writeLocalStorageValue,
} from "../hooks/useLocalStorage";
import { LaunchMeshServers, NO_LAUNCH_MESH_SERVERS } from "./launch.logic";

const LAUNCH_MESH_SERVERS_KEY = "noli:mesh-launch-servers:v1";

/** The paired servers the next launch waits for. The route follower keeps them. */
export const readLaunchMeshServers = () =>
  readLocalStorageValue(LAUNCH_MESH_SERVERS_KEY, NO_LAUNCH_MESH_SERVERS, LaunchMeshServers);

/** Writes only when `update` returns a different value. */
export function updateLaunchMeshServers(
  update: (current: LaunchMeshServers) => LaunchMeshServers,
): void {
  const current = readLaunchMeshServers();
  const next = update(current);
  if (next !== current) {
    writeLocalStorageValue(
      LAUNCH_MESH_SERVERS_KEY,
      next,
      NO_LAUNCH_MESH_SERVERS,
      LaunchMeshServers,
    );
  }
}

/** `readLaunchMeshServers`, following writes from this tab and others. */
export const launchMeshServersAtom = Atom.make((get) => {
  get.addFinalizer(
    subscribeLocalStorageKey(LAUNCH_MESH_SERVERS_KEY, () => get.setSelf(readLaunchMeshServers())),
  );
  return readLaunchMeshServers();
}).pipe(Atom.withLabel("mesh:launch-servers"));
