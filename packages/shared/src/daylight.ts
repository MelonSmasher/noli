// oxlint-disable effecttsgo/global-date -- the browser computes this from a caller's Date with Intl, outside any Effect runtime.
import coordinates from "./daylightZones.json" with { type: "json" };

// IANA tzdb 2026c zone.tab and backward links, public domain. These are
// reference points for time zones, NOT the user's actual location.
const zones: Readonly<Record<string, ReadonlyArray<number>>> = coordinates;
const radians = Math.PI / 180;
const wrap = (minutes: number) => ((minutes % 1440) + 1440) % 1440;

/** Minutes after local midnight; `sunrise` counts as day and `sunset` as night. */
export interface Daylight {
  readonly dark: boolean;
  readonly sunrise: number;
  readonly sunset: number;
  readonly basis: "timezone" | "fallback";
  readonly polar: "day" | "night" | null;
}

/**
 * Approximate local sunrise and sunset for this calendar date, including DST.
 * Solar declination and equation of time use the NOAA fractional-year approximation.
 * Unknown and fixed-offset zones intentionally use 06:00 to 18:00, not a guessed latitude.
 */
export function daylightAt(now: Date, timeZone: string): Daylight {
  let parts: Record<string, number>;
  try {
    parts = Object.fromEntries(
      new Intl.DateTimeFormat("en-CA", {
        timeZone,
        year: "numeric",
        month: "numeric",
        day: "numeric",
        hour: "numeric",
        minute: "numeric",
        second: "numeric",
        hourCycle: "h23",
      })
        .formatToParts(now)
        .filter((part) => part.type !== "literal")
        .map((part) => [part.type, Number(part.value)]),
    );
  } catch {
    parts = {
      year: now.getFullYear(),
      month: now.getMonth() + 1,
      day: now.getDate(),
      hour: now.getHours(),
      minute: now.getMinutes(),
      second: now.getSeconds(),
    };
  }
  const minute = parts.hour! * 60 + parts.minute! + parts.second! / 60;
  const point = zones[timeZone];
  if (!point) {
    return {
      dark: minute < 360 || minute >= 1080,
      sunrise: 360,
      sunset: 1080,
      basis: "fallback",
      polar: null,
    };
  }
  const localDate = Date.UTC(parts.year!, parts.month! - 1, parts.day!);
  const day = (localDate - Date.UTC(parts.year!, 0, 0)) / 86_400_000;
  const leap = new Date(Date.UTC(parts.year!, 1, 29)).getUTCMonth() === 1;
  const gamma = ((2 * Math.PI) / (leap ? 366 : 365)) * (day - 1);
  const equation =
    229.18 *
    (0.000075 +
      0.001868 * Math.cos(gamma) -
      0.032077 * Math.sin(gamma) -
      0.014615 * Math.cos(2 * gamma) -
      0.040849 * Math.sin(2 * gamma));
  const declination =
    0.006918 -
    0.399912 * Math.cos(gamma) +
    0.070257 * Math.sin(gamma) -
    0.006758 * Math.cos(2 * gamma) +
    0.000907 * Math.sin(2 * gamma) -
    0.002697 * Math.cos(3 * gamma) +
    0.00148 * Math.sin(3 * gamma);
  const latitude = point[0]! * radians;
  const cosine =
    Math.cos(90.833 * radians) / (Math.cos(latitude) * Math.cos(declination)) -
    Math.tan(latitude) * Math.tan(declination);
  if (cosine <= -1) {
    return { dark: false, sunrise: 0, sunset: 1440, basis: "timezone", polar: "day" };
  }
  if (cosine >= 1) return { dark: true, sunrise: 0, sunset: 0, basis: "timezone", polar: "night" };
  const offset =
    (Date.UTC(
      parts.year!,
      parts.month! - 1,
      parts.day!,
      parts.hour!,
      parts.minute!,
      parts.second!,
    ) -
      Math.floor(now.getTime() / 1000) * 1000) /
    60_000;
  const noon = 720 - 4 * point[1]! - equation + offset;
  const halfDay = (Math.acos(cosine) / radians) * 4;
  const sunrise = wrap(noon - halfDay);
  const sunset = wrap(noon + halfDay);
  const light =
    sunrise < sunset ? minute >= sunrise && minute < sunset : minute >= sunrise || minute < sunset;
  return { dark: !light, sunrise, sunset, basis: "timezone", polar: null };
}
