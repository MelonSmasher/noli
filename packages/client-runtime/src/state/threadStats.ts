import {
  type FleetUsageCost,
  type FleetUsageCostKind,
  type ThreadStats,
  threadThroughputRate,
  WS_METHODS,
} from "@noli/contracts";
import type { Atom } from "effect/reactivity";

import type * as EnvironmentRegistry from "../connection/registry.ts";
import { createEnvironmentRpcSubscriptionAtomFamily } from "./runtime.ts";

/**
 * The open thread's cost and output rate, from the environment that runs it. Subscribed only
 * while a status bar shows the thread; a reconnect resubscribes and starts from a snapshot.
 */
export function createThreadStatsAtomFamily<R, ER>(
  runtime: Atom.AtomRuntime<EnvironmentRegistry.EnvironmentRegistry | R, ER>,
) {
  return createEnvironmentRpcSubscriptionAtomFamily(runtime, {
    label: "environment-data:thread-stats",
    tag: WS_METHODS.threadStatsSubscribe,
    idleTtlMs: 0,
  });
}

export interface ThreadCostAmount {
  /** In millionths of a US dollar; null when none of these turns has a known cost. */
  readonly micros: number | null;
  /** Some of these turns are unpriced or priced from incomplete counts. */
  readonly partial: boolean;
}

export interface ThreadStatsDisplay {
  /** Output tokens per second of the latest measured response; null until one is measured. */
  readonly tokensPerSecond: number | null;
  /** Null until some turn has a known cost: an unpriced thread shows none. */
  readonly cost: {
    /** Everything known, settled and provisional, of every kind. */
    readonly total: { readonly micros: number; readonly partial: boolean };
    /** Some counted work is unpriced, partly counted or uncounted, so the true cost is higher. */
    readonly workPartial: boolean;
    /** Some turns were priced from partial counts or not at all (uncounted turns aside). */
    readonly pricePartial: boolean;
    readonly apiEstimate: ThreadCostAmount | null;
    readonly subscriptionValue: ThreadCostAmount | null;
    readonly unclassified: ThreadCostAmount | null;
    /** The part of `total` from turns still waiting to settle; it can still move. */
    readonly provisionalMicros: number | null;
    /** Some turns are still waiting to settle, priced or not. */
    readonly settling: boolean;
    readonly historyFromMs: number | null;
    readonly unaccountedTurns: number;
    readonly lateUsageTurns: number;
  } | null;
}

const sumOf = (costs: ReadonlyArray<FleetUsageCost>): ThreadCostAmount | null => {
  if (costs.length === 0) return null;
  let micros: number | null = null;
  let partial = false;
  for (const cost of costs) {
    if (cost.costMicros !== null) micros = (micros ?? 0) + cost.costMicros;
    // A kind with no known cost at all is unpriced work the total leaves out.
    if (cost.partial || cost.costMicros === null) partial = true;
  }
  return { micros, partial };
};

const ofKind = (stats: ThreadStats, kind: FleetUsageCostKind | null) =>
  sumOf([
    ...stats.cost.settled.filter((cost) => cost.kind === kind),
    ...stats.cost.provisional.filter((cost) => cost.kind === kind),
  ]);

/** What the status bar shows of a thread's statistics; null fields are not shown. */
export function deriveThreadStatsDisplay(stats: ThreadStats | null): ThreadStatsDisplay {
  if (stats === null) return { tokensPerSecond: null, cost: null };
  const total = sumOf([...stats.cost.settled, ...stats.cost.provisional]);
  const provisional = sumOf(stats.cost.provisional);
  const workPartial = (total?.partial ?? false) || stats.cost.unaccountedTurns > 0;
  return {
    tokensPerSecond: stats.throughput === null ? null : threadThroughputRate(stats.throughput),
    cost:
      total === null || total.micros === null
        ? null
        : {
            total: {
              micros: total.micros,
              // Turns before per-thread history may be missing too, so the total is a lower bound.
              partial: workPartial || stats.cost.historyFromMs !== null,
            },
            workPartial,
            pricePartial: total.partial,
            apiEstimate: ofKind(stats, "api_estimate"),
            subscriptionValue: ofKind(stats, "subscription_equiv"),
            unclassified: ofKind(stats, null),
            provisionalMicros: provisional?.micros ?? null,
            settling: provisional !== null,
            historyFromMs: stats.cost.historyFromMs,
            unaccountedTurns: stats.cost.unaccountedTurns,
            lateUsageTurns: stats.cost.lateUsageTurns,
          },
  };
}
