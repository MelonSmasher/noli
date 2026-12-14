import { meshInstanceId } from "@noli/client-runtime/connection";
import type { EnvironmentId } from "@noli/contracts";
import { Atom } from "effect/reactivity";

import { environmentCatalog } from "../connection/catalog";
import { appAtomRegistry } from "../rpc/atomRegistry";
import { environmentShellsBootstrapped } from "../state/shell";
import { pairedMachinesShown, waitsForLaunchServers, waitUntilShown } from "./launch.logic";
import { launchMeshServersAtom, readLaunchMeshServers } from "./launchServers";

/** The longest a launch holds the splash for paired machines. */
const LAUNCH_WAIT_MS = 5_000;

const pairedMachinesShownAtom = Atom.make((get) => {
  const launchServers = get(launchMeshServersAtom);
  const registered = new Set<string>();
  // A machine often offline is not waited for once registered either (09_connection-runtime.md).
  const oftenOffline = new Set<EnvironmentId>();
  for (const [environmentId, entry] of get(environmentCatalog.catalogValueAtom).entries) {
    const instanceId = meshInstanceId(entry.target);
    if (instanceId === null) continue;
    registered.add(instanceId);
    if (launchServers[instanceId]?.alwaysOn === false) oftenOffline.add(environmentId);
  }
  return pairedMachinesShown({
    launchServers,
    registered,
    shellsBootstrapped: environmentShellsBootstrapped(get, (environmentId) =>
      oftenOffline.has(environmentId),
    ),
  });
}).pipe(Atom.withLabel("mesh:paired-machines-shown"));

/**
 * Resolves once this machine's threads and those of every paired machine it reached last time
 * can show (cached or live), or after `LAUNCH_WAIT_MS`. A device that reached no paired machine,
 * or that is offline, does not wait. The caller renders, then calls the returned release.
 */
export function whenPairedMachinesShown(): Promise<() => void> {
  if (navigator.onLine === false || !waitsForLaunchServers(readLaunchMeshServers())) {
    return Promise.resolve(() => {});
  }
  return waitUntilShown(
    (onChange) => appAtomRegistry.subscribe(pairedMachinesShownAtom, onChange, { immediate: true }),
    LAUNCH_WAIT_MS,
  );
}
