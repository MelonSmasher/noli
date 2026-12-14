import { describe, expect, it } from "@effect/vitest";
import type { AccountId } from "@noli/contracts";

import {
  FLEET_LEASE_PULL_MS as PULL_MS,
  FLEET_LEASE_TTL_MS as TTL_MS,
  type FleetLease,
  type FleetLeaseBook,
  claimReleasedFleetLease,
  decidedFleetRenewal,
  emptyFleetLeaseBook,
  fleetLeaseMayRefresh,
  fleetLeaseOutranks,
  fleetLeaseReleaseStands,
  fleetLeaseTakeover,
  initialFleetLease,
  isFleetLease,
  markFleetHolderReachable,
  markFleetHolderUnreachable,
  observeFleetLease,
  releaseFleetLease,
} from "./FleetLease.ts";

const ACCOUNT = "6f1d2c3b-4a59-4e7d-8c6b-5a4f3e2d1c0b" as AccountId;

const observed = (book: FleetLeaseBook, lease: FleetLease): FleetLeaseBook => {
  const next = observeFleetLease(book, lease);
  expect(next).toBeDefined();
  return next!;
};

/** Holder `a` granted at 0 and unreachable since monotonic 0. */
const partitioned = () =>
  markFleetHolderUnreachable(
    observed(emptyFleetLeaseBook, initialFleetLease(ACCOUNT, "a", 0)),
    "a",
    0,
  );

const takeover = (
  book: FleetLeaseBook,
  local: string,
  expiresMs: number,
  now: number,
  monotonicMs: number,
) => fleetLeaseTakeover(book, { accountId: ACCOUNT, local, expiresMs, now, monotonicMs });

describe("FleetLease", () => {
  // Port of Noli's `three_node_lease_partition_takeover_and_tie_converge`. Its closing
  // `sync::newer` assertion orders envelope versions, not leases, and belongs to the envelope domain.
  it("converges a three-node partition takeover and tie", () => {
    let nodes = [partitioned(), partitioned(), partitioned()];
    expect(takeover(nodes[1]!, "b", TTL_MS, TTL_MS, TTL_MS)).toBeUndefined();
    expect(takeover(nodes[1]!, "b", TTL_MS + PULL_MS + 2, TTL_MS + 1, TTL_MS + 1)).toBeUndefined();
    nodes[1] = markFleetHolderReachable(nodes[1]!, "a");
    expect(takeover(nodes[1], "b", 0, TTL_MS + 1, TTL_MS + 1)).toBeUndefined();
    nodes[1] = markFleetHolderUnreachable(nodes[1], "a", 0);
    const b = takeover(nodes[1], "b", 0, TTL_MS + 1, TTL_MS + 1)!;
    const c = takeover(nodes[2]!, "c", 0, TTL_MS + 1, TTL_MS + 1)!;
    expect(b).toBeDefined();
    expect(c).toBeDefined();
    nodes[1] = observed(nodes[1], b);
    nodes[2] = observed(nodes[2]!, c);
    nodes = nodes.map((node) => {
      const afterC = observeFleetLease(node, c) ?? node;
      return observeFleetLease(afterC, b) ?? afterC;
    });
    for (const node of nodes) {
      expect(node.leases.get(ACCOUNT)?.holder).toBe("b");
      expect(node.leases.get(ACCOUNT)?.epoch).toBe(2);
    }
    const high: FleetLease = { ...c, epoch: 3, holder: "c" };
    for (const node of nodes) {
      const next = observed(node, high);
      expect(observeFleetLease(next, b)).toBeUndefined();
    }
  });

  // Port of the lease part of Noli's account-id validation: malformed ids never form a lease.
  it("refuses malformed leases", () => {
    for (const invalid of [
      "forge:",
      "forge:actor",
      "other:00000000-0000-0000-0000-000000000000",
      "forge:urn:uuid:00000000-0000-0000-0000-000000000000",
    ]) {
      const lease = initialFleetLease(invalid as AccountId, "a", 1);
      expect(isFleetLease(lease)).toBe(false);
      expect(observeFleetLease(emptyFleetLeaseBook, lease)).toBeUndefined();
    }
    const valid = initialFleetLease(ACCOUNT, "a", 1);
    expect(isFleetLease(valid)).toBe(true);
    for (const lease of [
      { ...valid, epoch: 0 },
      { ...valid, ttlMs: TTL_MS - 1 },
      { ...valid, holder: "" },
      { ...valid, holder: "a b" },
    ]) {
      expect(isFleetLease(lease)).toBe(false);
    }
  });

  it("needs strictly more than the lease duration unreachable", () => {
    const book = partitioned();
    expect(takeover(book, "b", TTL_MS, TTL_MS, TTL_MS)).toBeUndefined();
    expect(takeover(book, "b", TTL_MS + 1, TTL_MS + 1, TTL_MS + 1)).toEqual({
      ...initialFleetLease(ACCOUNT, "a", 0),
      holder: "b",
      epoch: 2,
      grantedMs: TTL_MS + 1,
    });
    // Only the monotonic clock counts the partition, not the wall clock or the grant time.
    expect(takeover(book, "b", 10 * TTL_MS, 10 * TTL_MS, TTL_MS)).toBeUndefined();
  });

  it("needs the credential within the pull window, inclusive", () => {
    const book = partitioned();
    const now = 5 * TTL_MS;
    expect(takeover(book, "b", now + PULL_MS, now, TTL_MS + 1)?.holder).toBe("b");
    expect(takeover(book, "b", now + PULL_MS + 1, now, TTL_MS + 1)).toBeUndefined();
    expect(takeover(book, "b", now - 1, now, TTL_MS + 1)?.holder).toBe("b");
  });

  it("takes over from a reachable holder once the copy stayed expired past the lease", () => {
    const reachable = observed(emptyFleetLeaseBook, initialFleetLease(ACCOUNT, "a", 0));
    const claim = (expiresMs: number, monotonicMs: number, holder = "a") =>
      fleetLeaseTakeover(reachable, {
        accountId: ACCOUNT,
        local: "b",
        expiresMs,
        now: 0,
        monotonicMs,
        expired: { holder, since: 0 },
      });
    expect(claim(0, TTL_MS)).toBeUndefined();
    expect(claim(0, TTL_MS + 1)?.holder).toBe("b");
    // A copy that has not expired yet says nothing about the holder, nor one seen under another.
    expect(claim(1, TTL_MS + 1)).toBeUndefined();
    expect(claim(0, TTL_MS + 1, "c")).toBeUndefined();
  });

  it("never takes over its own lease or a holder never seen unreachable", () => {
    expect(takeover(partitioned(), "a", 0, TTL_MS + 1, TTL_MS + 1)).toBeUndefined();
    const reachable = observed(emptyFleetLeaseBook, initialFleetLease(ACCOUNT, "a", 0));
    expect(takeover(reachable, "b", 0, 10 * TTL_MS, 10 * TTL_MS)).toBeUndefined();
    expect(takeover(emptyFleetLeaseBook, "b", 0, 10 * TTL_MS, 10 * TTL_MS)).toBeUndefined();
  });

  it("keeps the first unreachable observation", () => {
    const book = markFleetHolderUnreachable(partitioned(), "a", TTL_MS);
    expect(book.unreachableSince.get("a")).toBe(0);
  });

  it("breaks ties by epoch, then the smaller holder, then the later grant", () => {
    const base = initialFleetLease(ACCOUNT, "b", 10);
    expect(fleetLeaseOutranks({ ...base, epoch: 2, holder: "z" }, base)).toBe(true);
    expect(fleetLeaseOutranks({ ...base, holder: "a" }, base)).toBe(true);
    expect(fleetLeaseOutranks({ ...base, holder: "c" }, base)).toBe(false);
    expect(fleetLeaseOutranks({ ...base, grantedMs: 11 }, base)).toBe(true);
    expect(fleetLeaseOutranks(base, base)).toBe(false);
    expect(observeFleetLease(observed(emptyFleetLeaseBook, base), base)).toBeUndefined();
  });

  it("lets only the holder refresh, or the origin before any lease", () => {
    const input = { accountId: ACCOUNT, origin: "a" };
    expect(fleetLeaseMayRefresh(emptyFleetLeaseBook, { ...input, local: "a" })).toBe(true);
    expect(fleetLeaseMayRefresh(emptyFleetLeaseBook, { ...input, local: "b" })).toBe(false);
    const book = observed(emptyFleetLeaseBook, { ...initialFleetLease(ACCOUNT, "b", 0), epoch: 4 });
    expect(fleetLeaseMayRefresh(book, { ...input, local: "a" })).toBe(false);
    // No wall-clock expiry: the holder keeps refreshing until a lease outranks it.
    expect(fleetLeaseMayRefresh(book, { ...input, local: "b" })).toBe(true);
    const release = releaseFleetLease(book, {
      accountId: ACCOUNT,
      epoch: 4,
      local: "b",
      requester: "c",
      now: 0,
    });
    expect(fleetLeaseMayRefresh(book, { ...input, local: "b", release })).toBe(false);
  });

  // Mirrors Noli's `real_runtime_forge_fleet_lease_release_is_durable` at the lease level.
  it("releases one epoch to the asking machine, which claims the next", () => {
    const held = observed(emptyFleetLeaseBook, { ...initialFleetLease(ACCOUNT, "a", 0), epoch: 7 });
    const ask = { accountId: ACCOUNT, local: "a", requester: "b" };
    expect(decidedFleetRenewal(held, { ...ask, epoch: 8 })).toBe("stale");
    expect(decidedFleetRenewal(held, { ...ask, epoch: 7 })).toBeUndefined();
    expect(releaseFleetLease(held, { ...ask, epoch: 8, now: 5 })).toBeUndefined();
    const release = releaseFleetLease(held, { ...ask, epoch: 7, now: 5 })!;
    expect(release).toEqual({ accountId: ACCOUNT, epoch: 7, releasedTo: "b", releasedMs: 5 });
    expect(decidedFleetRenewal(held, { ...ask, epoch: 7, release })).toBe("released");
    expect(decidedFleetRenewal(held, { ...ask, requester: "c", epoch: 7, release })).toBe(
      "renewing",
    );

    expect(fleetLeaseReleaseStands(held, release, "a", 5 + TTL_MS)).toBe(true);
    expect(fleetLeaseReleaseStands(held, release, "a", 5 + TTL_MS + 1)).toBe(false);

    const current = held.leases.get(ACCOUNT)!;
    const claimed = claimReleasedFleetLease(current, current, "b", 9)!;
    expect(claimed).toEqual({ ...current, holder: "b", epoch: 8, grantedMs: 9 });
    expect(claimReleasedFleetLease(claimed, current, "b", 20)).toBe(claimed);
    expect(claimReleasedFleetLease(claimed, current, "c", 20)).toBeUndefined();
    expect(claimReleasedFleetLease(undefined, current, "b", 20)).toBeUndefined();

    const moved = observed(held, claimed);
    expect(fleetLeaseReleaseStands(moved, release, "a", 6)).toBe(false);
    expect(decidedFleetRenewal(moved, { ...ask, epoch: 7, release })).toBe("stale");
  });
});
