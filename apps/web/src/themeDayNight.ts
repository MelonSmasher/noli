import type { Daylight } from "@noli/shared/daylight";
import { useSyncExternalStore } from "react";

import type { ThemePreferenceMode } from "./themePalette";

/** Read by the boot script in index.html; keep the shape in sync with it. */
export const THEME_DAYLIGHT_STORAGE_KEY = "noli:theme-daylight:v1";

export type DaylightEstimate = Daylight & { readonly timeZone: string };

type DaylightCache = {
  readonly timeZone: string;
  readonly date: string;
  readonly sunriseMinute: number;
  readonly sunsetMinute: number;
  readonly basis: Daylight["basis"];
};

const FALLBACK_SUNRISE = 360;
const FALLBACK_SUNSET = 1080;
const RECHECK_MS = 60_000;

let daylightAt: ((now: Date, timeZone: string) => Daylight) | null = null;
let loading: Promise<void> | null = null;
let current: DaylightEstimate | null = null;
let timer: number | undefined;
const listeners = new Set<() => void>();

/** The stock theme has no day-night value of its own, so it is stored under System. */
export function stockThemePreference(mode: ThemePreferenceMode): "light" | "dark" | "system" {
  return mode === "light" || mode === "dark" ? mode : "system";
}

export function daylightClock(minute: number): string {
  const hours = Math.floor(minute / 60) % 24;
  const minutes = Math.floor(minute % 60);
  return `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}`;
}

function currentTimeZone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone;
  } catch {
    return "";
  }
}

// The zone is the device's own, so local getters read its wall clock, as the boot script does.
function localDate(now: Date): string {
  const month = String(now.getMonth() + 1).padStart(2, "0");
  const day = String(now.getDate()).padStart(2, "0");
  return `${now.getFullYear()}-${month}-${day}`;
}

function localMinute(now: Date): number {
  return now.getHours() * 60 + now.getMinutes() + now.getSeconds() / 60;
}

function readCache(timeZone: string, date: string): DaylightCache | null {
  try {
    const value: unknown = JSON.parse(
      window.localStorage.getItem(THEME_DAYLIGHT_STORAGE_KEY) ?? "null",
    );
    if (typeof value !== "object" || value === null) return null;
    const cache = value as Partial<DaylightCache>;
    if (cache.timeZone !== timeZone || cache.date !== date) return null;
    if (typeof cache.sunriseMinute !== "number" || typeof cache.sunsetMinute !== "number") {
      return null;
    }
    return {
      timeZone,
      date,
      sunriseMinute: cache.sunriseMinute,
      sunsetMinute: cache.sunsetMinute,
      basis: cache.basis === "timezone" ? "timezone" : "fallback",
    };
  } catch {
    return null;
  }
}

function writeCache(estimate: DaylightEstimate, now: Date): void {
  const cache: DaylightCache = {
    timeZone: estimate.timeZone,
    date: localDate(now),
    sunriseMinute: estimate.sunrise,
    sunsetMinute: estimate.sunset,
    basis: estimate.basis,
  };
  try {
    window.localStorage.setItem(THEME_DAYLIGHT_STORAGE_KEY, JSON.stringify(cache));
  } catch {}
}

/** Same rule as daylightAt: sunrise is day, sunset is night, and equal times mean polar night. */
function isLightAt(minute: number, sunrise: number, sunset: number): boolean {
  if (sunrise === sunset) return false;
  return sunrise < sunset
    ? minute >= sunrise && minute < sunset
    : minute >= sunrise || minute < sunset;
}

/** Before the coordinate table loads, use the last estimate for today, else 06:00 to 18:00. */
function estimateWithoutTable(now: Date, timeZone: string): DaylightEstimate {
  const cache = readCache(timeZone, localDate(now));
  const sunrise = cache?.sunriseMinute ?? FALLBACK_SUNRISE;
  const sunset = cache?.sunsetMinute ?? FALLBACK_SUNSET;
  return {
    timeZone,
    dark: !isLightAt(localMinute(now), sunrise, sunset),
    sunrise,
    sunset,
    basis: cache?.basis ?? "fallback",
    polar: sunrise === sunset ? "night" : sunset - sunrise >= 1440 ? "day" : null,
  };
}

/** Recomputed on every read; returns the same object while nothing in it changed. */
export function getDaylightEstimate(): DaylightEstimate {
  const now = new Date();
  const timeZone = currentTimeZone();
  const next = daylightAt
    ? { ...daylightAt(now, timeZone), timeZone }
    : estimateWithoutTable(now, timeZone);
  if (
    current !== null &&
    current.timeZone === next.timeZone &&
    current.dark === next.dark &&
    current.sunrise === next.sunrise &&
    current.sunset === next.sunset &&
    current.basis === next.basis &&
    current.polar === next.polar
  ) {
    return current;
  }
  current = next;
  if (daylightAt) writeCache(next, now);
  return next;
}

function refresh(): void {
  const before = current;
  if (getDaylightEstimate() === before) return;
  for (const listener of listeners) listener();
}

/** Checks again at the next sunrise or sunset, or within a minute for date and zone changes. */
function schedule(): void {
  window.clearTimeout(timer);
  if (listeners.size === 0 || document.visibilityState === "hidden") return;
  const { sunrise, sunset } = getDaylightEstimate();
  const minute = localMinute(new Date());
  const untilChange = Math.min(
    ...[sunrise, sunset].map((boundary) => (boundary - minute + 1440) % 1440 || 1440),
  );
  timer = window.setTimeout(wake, Math.max(1000, Math.min(RECHECK_MS, untilChange * 60_000)));
}

function wake(): void {
  refresh();
  schedule();
}

function loadDaylightTable(): void {
  loading ??= import("@noli/shared/daylight").then(
    (module) => {
      daylightAt = module.daylightAt;
      wake();
    },
    () => {
      loading = null;
    },
  );
}

/**
 * Runs only while subscribed and the document is visible. Subscribe only in day-night mode: the
 * first subscription loads the zone table, a separate chunk kept out of the main bundle.
 */
export function subscribeDaylight(listener: () => void): () => void {
  if (typeof window === "undefined" || typeof document === "undefined") return () => {};
  listeners.add(listener);
  if (listeners.size === 1) {
    window.addEventListener("focus", wake);
    document.addEventListener("visibilitychange", wake);
    schedule();
  }
  loadDaylightTable();
  return () => {
    if (!listeners.delete(listener) || listeners.size > 0) return;
    window.removeEventListener("focus", wake);
    document.removeEventListener("visibilitychange", wake);
    window.clearTimeout(timer);
  };
}

export function useDaylightEstimate(): DaylightEstimate {
  return useSyncExternalStore(subscribeDaylight, getDaylightEstimate, getDaylightEstimate);
}
