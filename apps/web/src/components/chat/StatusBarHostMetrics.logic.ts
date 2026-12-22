import type { HostPressure, HostPressureLevel } from "@noli/contracts";
import { worstHostPressureLevel } from "@noli/contracts";

import { BRAILLE_CELL } from "@noli/shared/brand/braille";
import { HOST_TRACE_CELLS, meterColumnX, sparklineLevels } from "@noli/shared/brand/meter";
import type { MeterTone } from "../motion/BrailleMeter";

/**
 * How much of the machine load the status bar has room for: everything from 72rem, the CPU and
 * memory gauges from 40rem, and nothing below (the group is unmounted and unsubscribed).
 */
export type HostMetricsTier = "off" | "gauges" | "full";

export const HOST_METRICS_FULL_REM = 72;
export const HOST_METRICS_GAUGES_REM = 40;

export function hostMetricsTier(widthPx: number, remPx: number): HostMetricsTier {
  const rem = remPx > 0 ? remPx : 16;
  if (widthPx >= HOST_METRICS_FULL_REM * rem) return "full";
  if (widthPx >= HOST_METRICS_GAUGES_REM * rem) return "gauges";
  return "off";
}

/**
 * Whether the bar subscribes to the machine's load: only while the group can be seen. A thread
 * kept mounted behind another view, a chat squeezed out by a maximized panel, a hidden window (its
 * own, for a pop-out) and a bar too narrow for the group all leave the machine unsampled.
 */
export function isHostMetricsShown(input: {
  readonly tier: HostMetricsTier | null;
  readonly hiddenThread: boolean;
  readonly offscreen: boolean;
  readonly documentVisible: boolean;
}): boolean {
  return (
    input.tier !== null &&
    input.tier !== "off" &&
    !input.hiddenThread &&
    !input.offscreen &&
    input.documentVisible
  );
}

export const TRACE_COLUMNS = HOST_TRACE_CELLS * 2;
const TRACE_PERIODS = Array.from({ length: TRACE_COLUMNS }, (_, column) => column);

/**
 * Lit dots (0-4) per column for the newest `TRACE_COLUMNS` values, newest at the right. Columns
 * without a sample yet stay dark, so a fresh trace fills from the right; any traffic lights a dot.
 */
export function hostTraceLevels(values: readonly number[], floorBytes: number): number[] {
  const recent = values.slice(-TRACE_COLUMNS);
  const padded = [...Array.from({ length: TRACE_COLUMNS - recent.length }, () => 0), ...recent];
  return sparklineLevels(
    padded,
    TRACE_PERIODS,
    BRAILLE_CELL.rows.length,
    Math.max(floorBytes, ...recent),
  );
}

const rateFormatters = new Map<string, Intl.NumberFormat>();

function rateFormatter(locale: string | undefined, digits: number): Intl.NumberFormat {
  const key = `${locale ?? ""}:${digits}`;
  let formatter = rateFormatters.get(key);
  if (formatter === undefined) {
    formatter = new Intl.NumberFormat(locale, {
      maximumFractionDigits: digits,
      minimumFractionDigits: digits,
      useGrouping: false,
    });
    rateFormatters.set(key, formatter);
  }
  return formatter;
}

const RATE_UNITS = ["K", "M", "G", "T"] as const;

/** Bytes per second for the bar: `0`, `840`, `84K`, `1.2M`, `3.4G` (binary units, like formatBytes). */
export function formatByteRateCompact(bytesPerSecond: number, locale?: string): string {
  let value = Math.max(0, bytesPerSecond);
  if (Math.round(value) < 1024) return rateFormatter(locale, 0).format(Math.round(value));
  let unit = -1;
  // Pick the unit after rounding, so 1023.6K reads 1.0M.
  do {
    value /= 1024;
    unit += 1;
  } while (Number(value.toFixed(value < 10 ? 1 : 0)) >= 1024 && unit < RATE_UNITS.length - 1);
  return `${rateFormatter(locale, value < 10 ? 1 : 0).format(value)}${RATE_UNITS[unit]}`;
}

const toneOf = (level: HostPressureLevel | undefined): MeterTone =>
  level === "severe" ? "error" : level === "elevated" ? "warning" : null;

/** Memory takes the memory pressure; CPU the worse of CPU and storage stalls, as Machine load does. */
export function hostMetricsTones(pressure: HostPressure | undefined): {
  readonly cpu: MeterTone;
  readonly memory: MeterTone;
} {
  if (pressure === undefined) return { cpu: null, memory: null };
  return {
    cpu: toneOf(worstHostPressureLevel({ ...pressure, memory: "none", disk: "none" })),
    memory: toneOf(pressure.memory),
  };
}

const circle = (cx: number, cy: number, r: number) =>
  `M${cx - r} ${cy}a${r} ${r} 0 1 0 ${2 * r} 0a${r} ${r} 0 1 0 ${-2 * r} 0`;

/** One path of the lit dots: each column filled from the bottom row up to its level. */
export function tracePath(levels: readonly number[], r = BRAILLE_CELL.radius): string {
  let d = "";
  const rows = BRAILLE_CELL.rows;
  levels.forEach((level, column) => {
    for (let lit = 0; lit < level; lit++)
      d += circle(meterColumnX(column), rows[rows.length - 1 - lit]!, r);
  });
  return d;
}
