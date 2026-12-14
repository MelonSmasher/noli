import type { FleetSyncStatus } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";

import * as FleetSecretSync from "../fleet/FleetSecretSync.ts";
import * as FleetSync from "../fleet/FleetSync.ts";

const SOLO_STATUS: FleetSyncStatus = { group: null, recovering: false, peers: [] };

/** The fleet secrets of a machine that joined none: every account is its own lease. */
export const soloFleetSecretSync = FleetSecretSync.FleetSecretSync.of({
  changes: Stream.empty,
  leases: Effect.succeed(new Map()),
  publish: () => Effect.succeed(false),
  withdraw: () => Effect.void,
  reportNeedsSignIn: () => Effect.void,
  setGrant: () => Effect.void,
  applyReceived: Effect.succeed(0),
  refreshRight: () => Effect.succeed({ _tag: "Local" }),
  sealedCredential: () => Effect.succeedNone,
  takeOver: () => Effect.succeed(false),
});

/** Fleet sync that reports `status` and its changes; nothing else is used. */
export const fleetSyncReporting = (
  status: Effect.Effect<FleetSyncStatus>,
  statusChanges: Stream.Stream<FleetSyncStatus>,
) =>
  FleetSync.FleetSync.of({
    status,
    statusChanges,
    serve: () => Effect.die("unused"),
    view: Stream.empty,
    approveKey: () => Effect.die("unused"),
    setGrant: () => Effect.die("unused"),
    resolveConflict: () => Effect.die("unused"),
    setScope: () => Effect.die("unused"),
    syncNow: Effect.void,
  });

/** The fleet of a machine that joined none: every account is its own lease, and no peer exists. */
export const layerSoloFleet = Layer.mergeAll(
  Layer.succeed(FleetSecretSync.FleetSecretSync, soloFleetSecretSync),
  Layer.succeed(
    FleetSync.FleetSync,
    fleetSyncReporting(Effect.succeed(SOLO_STATUS), Stream.make(SOLO_STATUS)),
  ),
);
