import { meshInstanceId } from "@noli/client-runtime/connection";
import type { EnvironmentId } from "@noli/contracts";
import { Atom } from "effect/reactivity";

import { environmentCatalog } from "../connection/catalog";
import { appAtomRegistry } from "../rpc/atomRegistry";
import { environmentShellsBootstrapped } from "../state/shell";
import {
  pairedMachinesShown,
  skippedAtLaunch,
  waitsForLaunchServers,
  waitUntilShown,
} from "./launch.logic";
import { launchMeshServersAtom, readLaunchMeshServers } from "./launchServers";

/** The longest a launch holds the splash for paired machines. */
const LAUNCH_WAIT_MS = 5_000;

const pairedMachinesShownAtom = (openedEnvironmentId: string | undefined) =>
  Atom.make((get) => {
    const launchServers = get(launchMeshServersAtom);
    const meshEnvironments: Array<readonly [EnvironmentId, string]> = [];
    for (const [environmentId, entry] of get(environmentCatalog.catalogValueAtom).entries) {
      const instanceId = meshInstanceId(entry.target);
      if (instanceId !== null) meshEnvironments.push([environmentId, instanceId]);
    }
    const skipped = skippedAtLaunch(meshEnvironments, launchServers, openedEnvironmentId);
    return pairedMachinesShown({
      launchServers,
      registered: new Set(meshEnvironments.map(([, instanceId]) => instanceId)),
      shellsBootstrapped: environmentShellsBootstrapped(get, (environmentId) =>
        skipped.has(environmentId),
      ),
    });
  }).pipe(Atom.withLabel("mesh:paired-machines-shown"));

/**
 * Resolves once this machine's threads and those of every paired machine it reached last time
 * can show (cached or live), or after `LAUNCH_WAIT_MS`. A device that reached no paired machine,
 * or that is offline, does not wait. The caller renders, then calls the returned release.
 */
export function whenPairedMachinesShown(
  openedEnvironmentId: string | undefined,
): Promise<() => void> {
  if (navigator.onLine === false || !waitsForLaunchServers(readLaunchMeshServers())) {
    return Promise.resolve(() => {});
  }
  return waitUntilShown(
    (onChange) =>
      appAtomRegistry.subscribe(pairedMachinesShownAtom(openedEnvironmentId), onChange, {
        immediate: true,
      }),
    LAUNCH_WAIT_MS,
  );
}
