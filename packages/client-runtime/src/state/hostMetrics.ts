import { type HostMetricsSample, WS_METHODS } from "@noli/contracts";
import * as Stream from "effect/Stream";
import type { Atom } from "effect/reactivity";

import type * as EnvironmentRegistry from "../connection/registry.ts";
import { createEnvironmentRpcSubscriptionAtomFamily } from "./runtime.ts";

/** Samples a trace holds, newest last. */
export const HOST_TRACE_SAMPLES = 16;
/**
 * A wider gap between samples than this many cadences starts the traces over, so a trace never
 * joins samples from either side of a dropped connection. One missed tick is not a gap.
 */
export const HOST_TRACE_GAP_CADENCES = 2.5;

export interface HostMetricsHistory {
  readonly latest: HostMetricsSample;
  /** Total bytes per second (received + transmitted), oldest first. */
  readonly network: ReadonlyArray<number>;
  /** Total bytes per second (read + written), oldest first. */
  readonly disk: ReadonlyArray<number>;
}

const appendTrace = (trace: ReadonlyArray<number>, value: number | null) =>
  value === null ? [] : [...trace, value].slice(-HOST_TRACE_SAMPLES);

/**
 * The traces after one more sample. A gap, or a change of cadence (AC and battery), starts both
 * over; a metric that is not measured clears only its own trace.
 */
export function appendHostMetricsHistory(
  history: HostMetricsHistory | null,
  sample: HostMetricsSample,
): HostMetricsHistory {
  const continuous =
    history !== null &&
    history.latest.cadenceMs === sample.cadenceMs &&
    sample.sampledAt > history.latest.sampledAt &&
    sample.sampledAt - history.latest.sampledAt <= HOST_TRACE_GAP_CADENCES * sample.cadenceMs;
  return {
    latest: sample,
    network: appendTrace(
      continuous ? history.network : [],
      sample.network === null
        ? null
        : sample.network.receivedBytesPerSecond + sample.network.transmittedBytesPerSecond,
    ),
    disk: appendTrace(
      continuous ? history.disk : [],
      sample.disk === null
        ? null
        : sample.disk.readBytesPerSecond + sample.disk.writtenBytesPerSecond,
    ),
  };
}

/**
 * Load on an environment's machine, from that environment's own server, with the network and disk
 * traces. One subscription per environment serves every status bar showing it; the history lives
 * and dies with it.
 */
export function createHostMetricsAtomFamily<R, ER>(
  runtime: Atom.AtomRuntime<EnvironmentRegistry.EnvironmentRegistry | R, ER>,
) {
  return createEnvironmentRpcSubscriptionAtomFamily(runtime, {
    label: "environment-data:host-metrics",
    tag: WS_METHODS.hostMetricsSubscribe,
    idleTtlMs: 0,
    transform: (samples) =>
      samples.pipe(
        // Not `scan`, which would first emit an empty history before any sample.
        Stream.mapAccum(
          (): HostMetricsHistory | null => null,
          (history, sample) => {
            const next = appendHostMetricsHistory(history, sample);
            return [next, [next]] as const;
          },
        ),
      ),
  });
}
