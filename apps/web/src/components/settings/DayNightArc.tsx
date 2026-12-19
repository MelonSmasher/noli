import { formatDuration } from "@noli/shared/usageLimitsCopy";
import { useGT, useMessages } from "gt-react";
import { useSyncExternalStore } from "react";

import { BRAILLE_CELL } from "@noli/shared/brand/braille";
import { useClientSettings } from "../../hooks/useSettings";
import { daylightClock, subscribeDaylight, useDaylightEstimate } from "../../themeDayNight";
import { formatTimeOfDay } from "../../timestampFormat";

export const SUN_ARC_CELLS = 14;
const SUN_RADIUS = 1.75;
const SUN_CLOCK_MS = 5 * 60_000;

export interface SunArc {
  /** One dot per dot column, from sunrise on the left to sunset on the right. */
  readonly dots: ReadonlyArray<{ readonly cx: number; readonly cy: number }>;
  /** The dot nearest the current time, or `null` at night. */
  readonly sun: number | null;
  /** Minutes until sunset by day, or until sunrise at night. */
  readonly untilNext: number;
}

/** A half-sine through the cells' dot columns, with the sun placed by the time of day. */
export function sunArc(
  minute: number,
  sunrise: number,
  sunset: number,
  cells: number = SUN_ARC_CELLS,
): SunArc {
  const columns = cells * 2;
  const lastRow = BRAILLE_CELL.rows.length - 1;
  const dots = Array.from({ length: columns }, (_, column) => {
    const height = Math.sin((Math.PI * column) / (columns - 1));
    return {
      cx: Math.floor(column / 2) * BRAILLE_CELL.width + BRAILLE_CELL.columns[column % 2]!,
      cy: BRAILLE_CELL.rows[Math.round((1 - height) * lastRow)]!,
    };
  });
  const daylight = (sunset - sunrise + 1440) % 1440;
  const elapsed = (minute - sunrise + 1440) % 1440;
  // Same boundary as the theme switch: day from sunrise up to, not including, sunset.
  const isDay = daylight > 0 && elapsed < daylight;
  return {
    dots,
    sun: isDay ? Math.round((elapsed / daylight) * (columns - 1)) : null,
    untilNext: isDay ? daylight - elapsed : 1440 - elapsed,
  };
}

// The time the arc was last woken (the 5-minute tick, visibility, or a sunrise/sunset boundary).
// Kept to the second, since sunrise and sunset fall mid-minute, and stable between wakes so
// useSyncExternalStore sees one snapshot per wake.
let sunClock = Date.now();
const readSunClock = () => {
  // A first mount long after the last wake starts from now, not from a stale wake.
  if (Date.now() - sunClock >= SUN_CLOCK_MS) sunClock = Date.now();
  return sunClock;
};

// Ticks only while mounted and the document is visible; showing the page again catches up.
function subscribeSunClock(listener: () => void): () => void {
  let timer: number | undefined;
  const arm = () => {
    window.clearTimeout(timer);
    timer =
      document.visibilityState === "hidden"
        ? undefined
        : window.setTimeout(wake, SUN_CLOCK_MS - (Date.now() % SUN_CLOCK_MS));
  };
  const notify = () => {
    sunClock = Date.now();
    listener();
  };
  const wake = () => {
    notify();
    arm();
  };
  // A newly mounted arc starts from now, not from the last wake of an earlier mount.
  sunClock = Date.now();
  document.addEventListener("visibilitychange", wake);
  const stopDaylight = subscribeDaylight(notify);
  arm();
  return () => {
    document.removeEventListener("visibilitychange", wake);
    stopDaylight();
    window.clearTimeout(timer);
  };
}

/** Today's sun on a line of braille dots, for the Day and night appearance mode. */
export function DayNightArc() {
  const gt = useGT();
  const m = useMessages();
  const { polar, sunrise, sunset } = useDaylightEstimate();
  const clock = useSyncExternalStore(subscribeSunClock, readSunClock, readSunClock);
  const timestampFormat = useClientSettings((settings) => settings.timestampFormat);
  if (polar !== null) return null;

  const now = new Date(clock);
  const arc = sunArc(
    now.getHours() * 60 + now.getMinutes() + now.getSeconds() / 60,
    sunrise,
    sunset,
  );
  const sun = arc.sun === null ? null : arc.dots[arc.sun];
  const duration = formatDuration(arc.untilNext * 60_000, m);
  const width = SUN_ARC_CELLS * BRAILLE_CELL.width;

  return (
    <div className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
      <span
        aria-label={
          sun
            ? gt`Sun position: ${{ duration }} until sunset`
            : gt`Sun position: ${{ duration }} until sunrise`
        }
        className="flex shrink-0"
        role="img"
      >
        <svg
          aria-hidden="true"
          height={BRAILLE_CELL.height}
          viewBox={`0 0 ${width} ${BRAILLE_CELL.height}`}
          width={width}
        >
          <g fill="var(--instrument-unlit)" opacity={sun ? 1 : 0.6}>
            {arc.dots.map((dot, index) =>
              index === arc.sun ? null : (
                <circle cx={dot.cx} cy={dot.cy} key={dot.cx} r={BRAILLE_CELL.radius} />
              ),
            )}
          </g>
          {sun ? (
            <circle
              cx={sun.cx}
              cy={sun.cy}
              fill="var(--instrument-lit, var(--primary))"
              data-lit=""
              r={SUN_RADIUS}
            />
          ) : null}
        </svg>
      </span>
      <span className="truncate tabular-nums">
        {gt`sunrise ${{ sunrise: formatTimeOfDay(daylightClock(sunrise), timestampFormat) }} · sunset ${{ sunset: formatTimeOfDay(daylightClock(sunset), timestampFormat) }}`}
      </span>
    </div>
  );
}
