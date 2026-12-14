/**
 * How two copies of one fleet account's usage record combine. Merging is commutative, idempotent
 * and monotonic, so machines converge whatever order records arrive in, through relays included.
 */
import type { FleetUsageReading } from "@noli/contracts";

type Reader = NonNullable<FleetUsageReading["reader"]>;
type Stamped = { readonly author: string; readonly at: number };
type Demand = NonNullable<FleetUsageReading["demand"]>;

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

/** A machine's demand is met once the observation answers its highest number. */
export const answeredFor = (record: FleetUsageReading, origin: string): number =>
  record.observation?.answered[origin] ?? 0;

const mergeDemand = (
  a: Demand | undefined,
  b: Demand | undefined,
  record: FleetUsageReading,
): Demand | undefined => {
  const merged: Record<string, { seq: number; urgent: number }> = {};
  for (const source of [a, b]) {
    for (const [origin, entry] of Object.entries(source ?? {})) {
      const seen = merged[origin];
      merged[origin] = {
        seq: Math.max(seen?.seq ?? 0, entry.seq),
        urgent: Math.max(seen?.urgent ?? 0, entry.urgent),
      };
    }
  }
  // Answered demand is dropped, so relays stop carrying it.
  for (const [origin, entry] of Object.entries(merged)) {
    if (Math.max(entry.seq, entry.urgent) <= answeredFor(record, origin)) delete merged[origin];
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
  const base: FleetUsageReading = {
    accountId: incoming.accountId,
    ...(reader ? { reader } : {}),
    ...(observation ? { observation } : {}),
    ...(attempt ? { attempt } : {}),
  };
  const demand = mergeDemand(local?.demand, incoming.demand, base);
  return demand ? { ...base, demand } : base;
};

/** Equal exactly when two records hold the same parts; exchanged so peers send only what differs. */
export const readingVersion = (record: FleetUsageReading): string => {
  const demand = Object.entries(record.demand ?? {})
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([origin, entry]) => `${origin}=${entry.seq}.${entry.urgent}`)
    .join(",");
  return [
    record.reader ? `${record.reader.epoch}:${record.reader.holder}` : "",
    record.observation ? `${record.observation.at}:${record.observation.author}` : "",
    record.attempt ? `${record.attempt.at}:${record.attempt.author}` : "",
    demand,
  ].join("|");
};
