import { createEnvironmentRpcQueryAtomFamily } from "@noli/client-runtime/state/runtime";
import {
  type FleetUsageBucket,
  type FleetUsageGroupBy,
  type FleetUsagePeriod,
  WS_METHODS,
} from "@noli/contracts";
import { Atom } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";

/** One machine's ledger read; asked again only when the period or grouping changes or goes stale. */
export const ledgerUsageOverview = createEnvironmentRpcQueryAtomFamily(connectionAtomRuntime, {
  label: "environment-data:usage-ledger:overview",
  tag: WS_METHODS.usageLedgerOverview,
  staleTimeMs: 60_000,
  idleTtlMs: 5 * 60_000,
});

/** Kept while the Usage page switches metrics, so the Ledger pickers stay where they were. */
export const ledgerUsagePeriodAtom = Atom.make<FleetUsagePeriod>("7d").pipe(
  Atom.keepAlive,
  Atom.withLabel("usage-ledger:period"),
);
export const ledgerUsageGroupByAtom = Atom.make<FleetUsageGroupBy>("account").pipe(
  Atom.keepAlive,
  Atom.withLabel("usage-ledger:group-by"),
);

// Past 90 days only daily rollups remain, and a year of days is too many points.
export const LEDGER_USAGE_BUCKET: Record<FleetUsagePeriod, FleetUsageBucket> = {
  "24h": "hour",
  "7d": "day",
  "30d": "day",
  "90d": "week",
  "365d": "week",
};
