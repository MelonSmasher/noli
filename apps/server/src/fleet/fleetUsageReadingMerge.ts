/**
 * How two copies of one fleet account's usage record combine. Every part merges by maximum, and
 * demand is then trimmed against the answers, so merging is commutative, associative and
 * idempotent: machines converge whatever order records arrive in, through relays included.
 */
import type { FleetUsageReading } from "@noli/contracts";

type Reader = NonNullable<FleetUsageReading["reader"]>;
type Stamped = { readonly author: string; readonly at: number };
type Demand = NonNullable<FleetUsageReading["demand"]>;
type Counts = Readonly<Record<string, number>>;

/** The higher epoch wins; on a tie the smaller holder, as refresh leases are arbitrated. */
export const readerOutranks = (a: Reader, b: Reader): boolean =>
  a.epoch > b.epoch || (a.epoch === b.epoch && a.holder < b.holder);

/** Later by its author's clock, then by author, so equal times still converge. */
export const stampedOutranks = (a: Stamped, b: Stamped): boolean =>
  a.at > b.at || (a.at === b.at && a.author > b.author);

const pick = <T>(
  local: T | undefined,
  incoming: T | undefined,
  outranks: (a: T, b: T) => boolean,
): T | undefined =>
  local === undefined
    ? incoming
    : incoming === undefined || !outranks(incoming, local)
      ? local
      : incoming;

/** The highest demand of a machine that a reading has answered. */
export const answeredFor = (record: FleetUsageReading, origin: string): number =>
  record.answered?.[origin] ?? 0;

const maxCounts = (a: Counts | undefined, b: Counts | undefined): Counts | undefined => {
  if (a === undefined || b === undefined) return a ?? b;
  const merged: Record<string, number> = { ...a };
  for (const [origin, count] of Object.entries(b)) {
    merged[origin] = Math.max(merged[origin] ?? 0, count);
  }
  return merged;
};

/**
 * What is still unanswered: a number at or below the machine's answer reads as zero, and a
 * machine with nothing left goes, so relays stop carrying it.
 */
const outstanding = (
  a: Demand | undefined,
  b: Demand | undefined,
  answered: Counts | undefined,
): Demand | undefined => {
  const merged: Record<string, { seq: number; urgent: number }> = {};
  for (const source of [a, b]) {
    for (const [origin, entry] of Object.entries(source ?? {})) {
      const met = answered?.[origin] ?? 0;
      const seen = merged[origin];
      const seq = Math.max(seen?.seq ?? 0, entry.seq > met ? entry.seq : 0);
      const urgent = Math.max(seen?.urgent ?? 0, entry.urgent > met ? entry.urgent : 0);
      if (seq > 0 || urgent > 0) merged[origin] = { seq, urgent };
    }
  }
  return Object.keys(merged).length === 0 ? undefined : merged;
};

/** Both copies combined; `undefined` parts stay absent. */
export const mergeReading = (
  local: FleetUsageReading | undefined,
  incoming: FleetUsageReading,
): FleetUsageReading => {
  const reader = pick(local?.reader, incoming.reader, readerOutranks);
  const observation = pick(local?.observation, incoming.observation, stampedOutranks);
  const attempt = pick(local?.attempt, incoming.attempt, stampedOutranks);
  const answered = maxCounts(local?.answered, incoming.answered);
  const demand = outstanding(local?.demand, incoming.demand, answered);
  return {
    accountId: incoming.accountId,
    ...(reader ? { reader } : {}),
    ...(observation ? { observation } : {}),
    ...(attempt ? { attempt } : {}),
    ...(demand ? { demand } : {}),
    ...(answered ? { answered } : {}),
  };
};

const sortedEntries = <T>(record: Readonly<Record<string, T>> | undefined) =>
  Object.entries(record ?? {}).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));

/** Equal exactly when two records hold the same parts; exchanged so peers send only what differs. */
export const readingVersion = (record: FleetUsageReading): string =>
  [
    record.reader ? `${record.reader.epoch}:${record.reader.holder}` : "",
    record.observation ? `${record.observation.at}:${record.observation.author}` : "",
    record.attempt ? `${record.attempt.at}:${record.attempt.author}` : "",
    sortedEntries(record.demand)
      .map(([origin, entry]) => `${origin}=${entry.seq}.${entry.urgent}`)
      .join(","),
    sortedEntries(record.answered)
      .map(([origin, count]) => `${origin}=${count}`)
      .join(","),
  ].join("|");
