import { createFleetEnvironmentAtoms } from "@noli/client-runtime/state/fleet";
import type { EnvironmentId, FleetView } from "@noli/contracts";
import { AsyncResult, Atom } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";

export const fleet = createFleetEnvironmentAtoms(connectionAtomRuntime);

const NO_FLEET_VIEW = Atom.make<AsyncResult.AsyncResult<FleetView, unknown>>(
  AsyncResult.initial(),
).pipe(Atom.withLabel("fleet:view:none"));

/** Fleet sync as this machine's own server sees it. */
export const fleetViewAtomFor = (
  primaryEnvironmentId: EnvironmentId | null,
): Atom.Atom<AsyncResult.AsyncResult<FleetView, unknown>> =>
  primaryEnvironmentId === null
    ? NO_FLEET_VIEW
    : fleet.view({ environmentId: primaryEnvironmentId, input: {} });
