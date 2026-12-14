import { AccountId, FleetOpId } from "@noli/contracts";
import * as Schema from "effect/Schema";

/**
 * The refresh lease for a fleet credential: only its holder refreshes. A lease never lapses on
 * the wall clock; it moves when another machine outranks it. Two clocks are involved: `now` is
 * wall-clock milliseconds (token expiry, grant and release times) and `monotonicMs` is this
 * process's monotonic milliseconds (how long a holder has been unreachable).
 */
export const FLEET_LEASE_TTL_MS = 15 * 60 * 1000;
/** A takeover waits until the credential is this close to expiry. */
export const FLEET_LEASE_PULL_MS = 2 * 60 * 1000;

export const FleetLease = Schema.Struct({
  accountId: AccountId,
  holder: FleetOpId.fields.author,
  epoch: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: Number.MAX_SAFE_INTEGER })),
  grantedMs: Schema.Int,
  ttlMs: Schema.Literal(FLEET_LEASE_TTL_MS),
});
export type FleetLease = typeof FleetLease.Type;
export const isFleetLease = Schema.is(FleetLease);

export const initialFleetLease = (
  accountId: AccountId,
  origin: string,
  now: number,
): FleetLease => ({
  accountId,
  holder: origin,
  epoch: 1,
  grantedMs: now,
  ttlMs: FLEET_LEASE_TTL_MS,
});

/**
 * Deterministic arbitration between two claims: the higher epoch wins; on a tie the smaller
 * holder id wins; the same holder's later grant wins over its earlier one.
 */
export const fleetLeaseOutranks = (lease: FleetLease, other: FleetLease): boolean =>
  lease.epoch > other.epoch ||
  (lease.epoch === other.epoch &&
    (lease.holder < other.holder ||
      (lease.holder === other.holder && lease.grantedMs > other.grantedMs)));

/** This machine's view of every lease, plus when each holder was first found unreachable. */
export interface FleetLeaseBook {
  readonly leases: ReadonlyMap<string, FleetLease>;
  /** Holder to the monotonic time of its first failed contact; only an authenticated exchange clears it. */
  readonly unreachableSince: ReadonlyMap<string, number>;
}

export const emptyFleetLeaseBook: FleetLeaseBook = {
  leases: new Map(),
  unreachableSince: new Map(),
};

/** The book with `lease` recorded, or `undefined` when it is invalid or does not outrank the current one. */
export const observeFleetLease = (
  book: FleetLeaseBook,
  lease: FleetLease,
): FleetLeaseBook | undefined => {
  if (!isFleetLease(lease)) return undefined;
  const current = book.leases.get(lease.accountId);
  if (current !== undefined && !fleetLeaseOutranks(lease, current)) return undefined;
  return { ...book, leases: new Map(book.leases).set(lease.accountId, lease) };
};

export const markFleetHolderReachable = (book: FleetLeaseBook, holder: string): FleetLeaseBook => {
  if (!book.unreachableSince.has(holder)) return book;
  const unreachableSince = new Map(book.unreachableSince);
  unreachableSince.delete(holder);
  return { ...book, unreachableSince };
};

/** Keeps the first failure: repeated failures do not restart the count. */
export const markFleetHolderUnreachable = (
  book: FleetLeaseBook,
  holder: string,
  monotonicMs: number,
): FleetLeaseBook =>
  book.unreachableSince.has(holder)
    ? book
    : { ...book, unreachableSince: new Map(book.unreachableSince).set(holder, monotonicMs) };

/** When this machine first found its copy of a credential expired under `holder`, monotonic. */
export interface FleetExpiredCopy {
  readonly holder: string;
  readonly since: number;
}

/**
 * Since when `holder` has failed this machine, on the monotonic clock: unreachable, or reachable
 * but leaving this machine's copy of the credential expired, unrenewed, since `expired`.
 */
export const fleetHolderFailingSince = (
  book: FleetLeaseBook,
  holder: string,
  input: {
    readonly expiresMs: number;
    readonly now: number;
    readonly expired?: FleetExpiredCopy | undefined;
  },
): number | undefined => {
  const unreachable = book.unreachableSince.get(holder);
  const expired =
    input.expiresMs <= input.now && input.expired?.holder === holder
      ? input.expired.since
      : undefined;
  if (unreachable === undefined) return expired;
  return expired === undefined ? unreachable : Math.min(unreachable, expired);
};

/**
 * The next-epoch lease `local` may claim, or `undefined`. Allowed only when another machine holds
 * the lease, it has failed this machine for strictly more than the lease duration, and the
 * credential expires within the pull window (inclusive).
 */
export const fleetLeaseTakeover = (
  book: FleetLeaseBook,
  input: {
    readonly accountId: string;
    readonly local: string;
    readonly expiresMs: number;
    readonly now: number;
    readonly monotonicMs: number;
    readonly expired?: FleetExpiredCopy | undefined;
  },
): FleetLease | undefined => {
  const lease = book.leases.get(input.accountId);
  if (lease === undefined) return undefined;
  const since = fleetHolderFailingSince(book, lease.holder, input);
  if (
    since === undefined ||
    lease.holder === input.local ||
    input.monotonicMs - since <= FLEET_LEASE_TTL_MS ||
    input.expiresMs - input.now > FLEET_LEASE_PULL_MS ||
    lease.epoch >= Number.MAX_SAFE_INTEGER
  ) {
    return undefined;
  }
  return { ...lease, holder: input.local, epoch: lease.epoch + 1, grantedMs: input.now };
};

/**
 * The holder handed one lease epoch's renewal right to `releasedTo`. Local and never replicated:
 * the holder must not refresh under that epoch again while the receiver claims the next one.
 */
export interface FleetLeaseRelease {
  readonly accountId: string;
  readonly epoch: number;
  readonly releasedTo: string;
  readonly releasedMs: number;
}

/**
 * Whether `local` refreshes the credential now: the lease holder, unless it released that epoch.
 * Before any lease is known, the machine the account came from.
 */
export const fleetLeaseMayRefresh = (
  book: FleetLeaseBook,
  input: {
    readonly accountId: string;
    readonly local: string;
    readonly origin: string;
    readonly release?: FleetLeaseRelease | undefined;
  },
): boolean => {
  const lease = book.leases.get(input.accountId);
  if (lease === undefined) return input.origin === input.local;
  return (
    lease.holder === input.local &&
    !(input.release?.accountId === input.accountId && input.release.epoch >= lease.epoch)
  );
};

/** The release `local` records for `requester`, or `undefined` when it no longer holds `epoch`. */
export const releaseFleetLease = (
  book: FleetLeaseBook,
  input: {
    readonly accountId: string;
    readonly epoch: number;
    readonly local: string;
    readonly requester: string;
    readonly now: number;
  },
): FleetLeaseRelease | undefined => {
  const lease = book.leases.get(input.accountId);
  if (lease?.holder !== input.local || lease.epoch !== input.epoch) return undefined;
  return {
    accountId: input.accountId,
    epoch: input.epoch,
    releasedTo: input.requester,
    releasedMs: input.now,
  };
};

/**
 * A release stands while `local` still holds that epoch and the receiver may still claim the
 * next one: for the lease duration after the release, inclusive. A newer lease ends it.
 */
export const fleetLeaseReleaseStands = (
  book: FleetLeaseBook,
  release: FleetLeaseRelease,
  local: string,
  now: number,
): boolean => {
  const lease = book.leases.get(release.accountId);
  return (
    lease?.holder === local &&
    lease.epoch === release.epoch &&
    now - release.releasedMs <= FLEET_LEASE_TTL_MS
  );
};

export type FleetRenewalDecision = "stale" | "released" | "renewing";

/**
 * The holder's answer to `requester` asking it to renew under `epoch`, when its lease view already
 * fixes it: `stale` when it no longer holds that epoch, `released` to the machine it released to,
 * `renewing` to anyone else after a release. `undefined` leaves the holder to renew or release.
 */
export const decidedFleetRenewal = (
  book: FleetLeaseBook,
  input: {
    readonly accountId: string;
    readonly epoch: number;
    readonly local: string;
    readonly requester: string;
    readonly release?: FleetLeaseRelease | undefined;
  },
): FleetRenewalDecision | undefined => {
  const lease = book.leases.get(input.accountId);
  if (lease === undefined || lease.holder !== input.local || lease.epoch !== input.epoch) {
    return "stale";
  }
  const release = input.release;
  if (release === undefined || release.accountId !== input.accountId) return undefined;
  if (release.epoch < input.epoch) return undefined;
  return release.releasedTo === input.requester ? "released" : "renewing";
};

/**
 * The receiver's claim of a released epoch: the lease for the next epoch, unless the lease moved
 * meanwhile (`undefined`). Claiming again after success returns the claim already made.
 */
export const claimReleasedFleetLease = (
  current: FleetLease | undefined,
  released: FleetLease,
  local: string,
  now: number,
): FleetLease | undefined => {
  if (current === undefined || released.epoch >= Number.MAX_SAFE_INTEGER) return undefined;
  const next = released.epoch + 1;
  if (current.holder === local && current.epoch === next) return current;
  if (current.holder !== released.holder || current.epoch !== released.epoch) return undefined;
  return { ...current, holder: local, epoch: next, grantedMs: now };
};
