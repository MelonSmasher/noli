import * as Schema from "effect/Schema";

import { NonNegativeInt, PositiveInt } from "./baseSchemas.ts";

/**
 * Live load on the machine that serves the environment, for the status bar. The environment's
 * own server measures it, so a thread on a paired machine shows that machine's load.
 */

/** How often samples come while someone watches, and on battery. */
export const HOST_METRICS_CADENCE_MS = 2_000;
export const HOST_METRICS_BATTERY_CADENCE_MS = 5_000;

export const HostMetricsSample = Schema.Struct({
  /** Server epoch milliseconds. */
  sampledAt: NonNegativeInt,
  /** How often samples come; not the window a value covers. */
  cadenceMs: PositiveInt,
  /** Null when not measured here, never zero. */
  cpu: Schema.NullOr(
    Schema.Struct({
      utilization: Schema.Number.check(Schema.isBetween({ minimum: 0, maximum: 1 })),
      /** Cores the server may use (quota- and affinity-aware on Linux). */
      cores: PositiveInt,
    }),
  ),
  memory: Schema.NullOr(Schema.Struct({ usedBytes: NonNegativeInt, totalBytes: PositiveInt })),
  network: Schema.NullOr(
    Schema.Struct({
      receivedBytesPerSecond: NonNegativeInt,
      transmittedBytesPerSecond: NonNegativeInt,
    }),
  ),
  disk: Schema.NullOr(
    Schema.Struct({ readBytesPerSecond: NonNegativeInt, writtenBytesPerSecond: NonNegativeInt }),
  ),
});
export type HostMetricsSample = typeof HostMetricsSample.Type;

export const HostMetricsSubscribeInput = Schema.Struct({});
export type HostMetricsSubscribeInput = typeof HostMetricsSubscribeInput.Type;
