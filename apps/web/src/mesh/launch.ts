import { meshInstanceId } from "@noli/client-runtime/connection";
import { Atom } from "effect/reactivity";

import { environmentCatalog } from "../connection/catalog";
import { appAtomRegistry } from "../rpc/atomRegistry";
import { allEnvironmentShellsBootstrappedAtom } from "../state/shell";
import { pairedMachinesShown, waitsForLaunchServers } from "./launch.logic";
import { launchMeshServersAtom, readLaunchMeshServers } from "./launchServers";

/** The longest a launch holds the splash for paired machines. */
const LAUNCH_WAIT_MS = 5_000;

const pairedMachinesShownAtom = Atom.make((get) => {
  const registered = new Set<string>();
  for (const entry of get(environmentCatalog.catalogValueAtom).entries.values()) {
    const instanceId = meshInstanceId(entry.target);
    if (instanceId !== null) registered.add(instanceId);
  }
  return pairedMachinesShown({
    launchServers: get(launchMeshServersAtom),
    registered,
    // Also waits for a reachable `alwaysOn: false` machine once it is registered; the cap
    // bounds that.
    shellsBootstrapped: get(allEnvironmentShellsBootstrappedAtom),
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
  return new Promise((resolve) => {
    let unsubscribe: (() => void) | undefined;
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      resolve(() => unsubscribe?.());
    };
    const timer = setTimeout(finish, LAUNCH_WAIT_MS);
    unsubscribe = appAtomRegistry.subscribe(
      pairedMachinesShownAtom,
      (shown) => {
        if (shown) finish();
      },
      { immediate: true },
    );
  });
}
