const MINUTE_MS = 60_000;
const HOUR_MS = 60 * MINUTE_MS;
const DAY_MS = 24 * HOUR_MS;

/** Snooze only changes visibility. Reading a thread does not wake it. */
export function isSnoozed(thread: { snoozed_until_ms?: number | null }, now = Date.now()): boolean {
  const until = thread.snoozed_until_ms;
  return until != null && Number.isFinite(until) && until > now;
}

/** Round up like T3 so a hidden thread never reads "0m". */
export function snoozeCountdown(untilMs: number, now: number): string {
  const remaining = untilMs - now;
  if (!Number.isFinite(remaining) || remaining <= 0) return "now";
  if (remaining < HOUR_MS) return `${Math.ceil(remaining / MINUTE_MS)}m`;
  if (remaining < DAY_MS) return `${Math.ceil(remaining / HOUR_MS)}h`;
  return `${Math.ceil(remaining / DAY_MS)}d`;
}

/**
 * Milliseconds until the sidebar should next refresh snoozed rows, or `null`
 * when nothing is snoozed. Countdowns share one cadence, the next wall-clock
 * minute (each may lag its own step by under a minute); expiries, which move
 * a row between shelves, are scheduled exactly. Many rows never mean more
 * than one wake a minute plus one per expiry.
 */
export function nextSnoozeTick(untils: Iterable<number | null | undefined>, now: number): number | null {
  let expiry: number | null = null;
  for (const until of untils) {
    if (until == null || !Number.isFinite(until) || until <= now) continue;
    if (expiry === null || until - now < expiry) expiry = until - now;
  }
  return expiry === null ? null : Math.min(expiry, MINUTE_MS - (now % MINUTE_MS));
}

export interface SnoozePreset {
  id: string;
  label: string;
  untilMs: number;
  whenLabel: string;
}

export function snoozePresets(now: Date): SnoozePreset[] {
  const time = (date: Date) => date.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  const preset = (id: string, label: string, date: Date): SnoozePreset => ({ id, label, untilMs: date.getTime(), whenLabel: time(date) });
  const presets = [
    preset("hour", "In 1 hour", new Date(now.getTime() + HOUR_MS)),
    preset("three-hours", "In 3 hours", new Date(now.getTime() + 3 * HOUR_MS)),
  ];
  // Calendar choices use local date arithmetic rather than 24-hour offsets: DST
  // must not move tomorrow/next Monday to a different day or morning hour.
  const evening = new Date(now);
  evening.setHours(18, 0, 0, 0);
  if (evening.getTime() - now.getTime() > HOUR_MS) presets.push(preset("evening", "This evening", evening));
  const tomorrow = new Date(now);
  tomorrow.setDate(tomorrow.getDate() + 1);
  tomorrow.setHours(9, 0, 0, 0);
  presets.push(preset("tomorrow", "Tomorrow", tomorrow));
  const monday = new Date(now);
  monday.setDate(monday.getDate() + ((1 - now.getDay() + 7) % 7 || 7));
  monday.setHours(9, 0, 0, 0);
  if (monday.getTime() !== tomorrow.getTime()) {
    const nextWeek = preset("next-week", "Next week", monday);
    nextWeek.whenLabel = `${monday.toLocaleDateString(undefined, { weekday: "short" })} ${nextWeek.whenLabel}`;
    presets.push(nextWeek);
  }
  return presets;
}

/** Elapsed days are exactly 24 hours; duration starts when confirmed. */
export function customSnoozeUntil(amount: string, unit: "minutes" | "hours" | "days", now: number): number | null {
  const value = Number(amount);
  if (!Number.isFinite(value) || value <= 0) return null;
  const until = Math.round(now + value * { minutes: MINUTE_MS, hours: HOUR_MS, days: DAY_MS }[unit]);
  return Number.isSafeInteger(until) && until <= 8_640_000_000_000_000 && until > now ? until : null;
}
