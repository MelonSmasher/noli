import coordinates from "./timezone-coordinates.json";

// IANA tzdb 2026c zone.tab and backward links, public domain. These are
// reference points for time zones, NOT the user's actual location.
const zones: Record<string, number[]> = coordinates;
const radians = Math.PI / 180;
const wrap = (minutes: number) => ((minutes % 1440) + 1440) % 1440;

export interface Daylight {
  dark: boolean;
  sunrise: number;
  sunset: number;
  basis: "timezone" | "fallback";
  polar: "day" | "night" | null;
}

/** Approximate local sunrise/sunset for this calendar date, including DST.
 * Solar declination/equation of time use the NOAA fractional-year approximation.
 * Unknown/fixed-offset zones intentionally use 06:00–18:00, not guessed latitude.
 */
export function daylightAt(now: Date, timeZone: string): Daylight {
  let parts: Record<string, number>;
  try {
    parts = Object.fromEntries(new Intl.DateTimeFormat("en-CA", {
      timeZone, year: "numeric", month: "numeric", day: "numeric",
      hour: "numeric", minute: "numeric", second: "numeric", hourCycle: "h23",
    }).formatToParts(now).filter((p) => p.type !== "literal").map((p) => [p.type, Number(p.value)]));
  } catch {
    parts = { year: now.getFullYear(), month: now.getMonth() + 1, day: now.getDate(), hour: now.getHours(), minute: now.getMinutes(), second: now.getSeconds() };
  }
  const minute = parts.hour! * 60 + parts.minute! + parts.second! / 60;
  const point = zones[timeZone];
  if (!point) return { dark: minute < 360 || minute >= 1080, sunrise: 360, sunset: 1080, basis: "fallback", polar: null };
  const localDate = Date.UTC(parts.year!, parts.month! - 1, parts.day!);
  const day = (localDate - Date.UTC(parts.year!, 0, 0)) / 86400000;
  const leap = new Date(Date.UTC(parts.year!, 1, 29)).getUTCMonth() === 1;
  const gamma = 2 * Math.PI / (leap ? 366 : 365) * (day - 1);
  const equation = 229.18 * (0.000075 + 0.001868 * Math.cos(gamma) - 0.032077 * Math.sin(gamma)
    - 0.014615 * Math.cos(2 * gamma) - 0.040849 * Math.sin(2 * gamma));
  const declination = 0.006918 - 0.399912 * Math.cos(gamma) + 0.070257 * Math.sin(gamma)
    - 0.006758 * Math.cos(2 * gamma) + 0.000907 * Math.sin(2 * gamma)
    - 0.002697 * Math.cos(3 * gamma) + 0.00148 * Math.sin(3 * gamma);
  const latitude = point[0]! * radians;
  const cosine = (Math.cos(90.833 * radians) / (Math.cos(latitude) * Math.cos(declination)))
    - Math.tan(latitude) * Math.tan(declination);
  if (cosine <= -1) return { dark: false, sunrise: 0, sunset: 1440, basis: "timezone", polar: "day" };
  if (cosine >= 1) return { dark: true, sunrise: 0, sunset: 0, basis: "timezone", polar: "night" };
  const offset = (Date.UTC(parts.year!, parts.month! - 1, parts.day!, parts.hour!, parts.minute!, parts.second!)
    - Math.floor(now.getTime() / 1000) * 1000) / 60000;
  const noon = 720 - 4 * point[1]! - equation + offset;
  const halfDay = Math.acos(cosine) / radians * 4;
  const sunrise = wrap(noon - halfDay);
  const sunset = wrap(noon + halfDay);
  const light = sunrise < sunset ? minute >= sunrise && minute < sunset : minute >= sunrise || minute < sunset;
  return { dark: !light, sunrise, sunset, basis: "timezone", polar: null };
}

export function daylightLabel(daylight: Daylight): string {
  if (daylight.polar) return daylight.polar === "day" ? "Approx. daylight all day" : "Approx. darkness all day";
  const clock = (minute: number) => `${Math.floor(minute / 60).toString().padStart(2, "0")}:${Math.floor(minute % 60).toString().padStart(2, "0")}`;
  return `${daylight.basis === "fallback" ? "Fallback daylight" : "Approx. daylight"} ${clock(daylight.sunrise)}–${clock(daylight.sunset)}`;
}
