/**
 * Renews sign-ins before their access tokens expire, the one place a refresh token is used. A
 * replicated account is renewed only by its refresh lease holder (plan §6.2); the others keep an
 * access-only copy and take the lease over only from a holder that fails them for longer than the
 * lease: unreachable, or letting their copy expire.
 */
import {
  type AccountId,
  type AccountRecord,
  type FleetSyncStatus,
  accountInstanceId,
  fleetPeerProblemExcludes,
} from "@noli/contracts";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FiberMap from "effect/FiberMap";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";

import * as FleetLease from "../fleet/FleetLease.ts";
import * as FleetSecretSync from "../fleet/FleetSecretSync.ts";
import * as FleetSync from "../fleet/FleetSync.ts";
import { makeGitlabRefresh } from "../forge/gitlabRefresh.ts";
import { makeAntigravityRefresh } from "../provider/antigravityRefresh.ts";
import { makeClaudeRefresh } from "../provider/claudeRefresh.ts";
import { makeCodexRefresh } from "../provider/codexRefresh.ts";
import * as AccountStore from "./AccountStore.ts";
import { AccountRefreshError, type HarnessRefresh } from "./harnessRefresh.ts";

export type AccountRefreshOutcome = "rotated" | "not_due" | "no_credential";

export class AccountRefresher extends Context.Service<
  AccountRefresher,
  {
    /** Renews the account's sign-in if its token is within the harness's margin of expiry. */
    readonly refreshIfDue: (
      accountId: AccountId,
    ) => Effect.Effect<AccountRefreshOutcome, AccountRefreshError>;
  }
>()("noli/accounts/AccountRefresher") {}

const MIN_BACKOFF = Duration.minutes(1);
const MAX_BACKOFF = Duration.minutes(30);
// Claims made at the same moment reach each other within seconds; only the one that stands renews.
const CLAIM_SETTLE = Duration.minutes(1);

const sameBytes = (a: Uint8Array, b: Uint8Array) =>
  a.length === b.length && a.every((byte, index) => byte === b[index]);

type Attempt =
  | { readonly _tag: "rotated" }
  | { readonly _tag: "idle" }
  | { readonly _tag: "wait"; readonly millis: number }
  | { readonly _tag: "rejected"; readonly detail: string };

export const make = Effect.fn("AccountRefresher.make")(function* (
  harnesses: ReadonlyArray<HarnessRefresh>,
) {
  const accounts = yield* AccountStore.AccountStore;
  const host = yield* ProviderHost.ProviderHost;
  const secretSync = yield* FleetSecretSync.FleetSecretSync;
  const fleetSync = yield* FleetSync.FleetSync;
  const byKind = new Map(harnesses.map((harness) => [harness.kind as string, harness]));
  const locks = new Map<AccountId, Semaphore.Semaphore>();
  // The record whose refresh token was refused; it is not tried again until the vault changes.
  const refused = new Map<AccountId, Uint8Array>();

  // Only its unreachable times are used here; the leases themselves live in `fleet.secrets`.
  let reachability: FleetLease.FleetLeaseBook = FleetLease.emptyFleetLeaseBook;
  // Peers whose last word was an exchange, and when it was: a newer one proves them reachable.
  const lastExchange = new Map<string, number>();
  const monotonicMs = Clock.monotonicTimeNanos.pipe(
    Effect.map((nanos) => Number(nanos / 1_000_000n)),
  );

  const observePeers = Effect.fnUntraced(function* (status: FleetSyncStatus) {
    const now = yield* monotonicMs;
    const listed = new Set<string>();
    for (const peer of status.peers) {
      if (peer.author === null) continue;
      listed.add(peer.author);
      if (peer.problem !== null) {
        lastExchange.delete(peer.author);
        reachability = FleetLease.markFleetHolderUnreachable(reachability, peer.author, now);
      } else if (
        peer.lastExchangeMs !== null &&
        peer.lastExchangeMs !== lastExchange.get(peer.author)
      ) {
        lastExchange.set(peer.author, peer.lastExchangeMs);
        reachability = FleetLease.markFleetHolderReachable(reachability, peer.author);
      }
    }
    // A peer Mesh no longer lists cannot be reached either.
    for (const author of lastExchange.keys()) {
      if (listed.has(author)) continue;
      lastExchange.delete(author);
      reachability = FleetLease.markFleetHolderUnreachable(reachability, author, now);
    }
  });

  const lockFor = (accountId: AccountId) => {
    const existing = locks.get(accountId);
    if (existing !== undefined) return existing;
    const created = Semaphore.makeUnsafe(1);
    locks.set(accountId, created);
    return created;
  };

  const transient = (detail: string) => (cause: unknown) =>
    new AccountRefreshError({ reason: "transient", detail, cause });

  // When this machine first found each account's copy expired, for that holder and expiry.
  const expiredCopies = new Map<
    AccountId,
    FleetLease.FleetExpiredCopy & { readonly expiresMs: number }
  >();

  // When each claim made here stands, monotonic: claims made at once settle before anyone renews.
  const claimSettles = new Map<AccountId, number>();

  // A recipient's vault holds an access-only copy, or after a claim that lost, the holder's sealed
  // record. Any other renewable record was signed in here, and serves this machine until it expires.
  const signedInUntil = Effect.fnUntraced(function* (
    accountId: AccountId,
    harness: HarnessRefresh,
    sealed: Uint8Array,
    wallNow: number,
  ) {
    const store = yield* host.credentials(harness.namespace, accountInstanceId(accountId));
    const stored = yield* store.get.pipe(
      Effect.mapError(transient("Could not read the account's sign-in from the vault.")),
    );
    if (Option.isNone(stored) || sameBytes(stored.value, sealed)) return undefined;
    const until = harness.expiresAt(stored.value);
    return until !== null && until > wallNow ? until : undefined;
  });

  /** When to look again at a peer-held account, from the holder's sealed record. */
  const takeoverStep = Effect.fnUntraced(function* (
    accountId: AccountId,
    harness: HarnessRefresh,
    holder: string,
    sealed: Uint8Array,
  ) {
    const expiresAt = harness.expiresAt(sealed);
    if (expiresAt === null) return { _tag: "idle" } satisfies Attempt;
    const wallNow = yield* Clock.currentTimeMillis;
    const untilPull = expiresAt - FleetLease.FLEET_LEASE_PULL_MS - wallNow;
    if (untilPull > 0) return { _tag: "wait", millis: untilPull } satisfies Attempt;
    const now = yield* monotonicMs;
    // A holder never reached since this process started counts as unreachable from now.
    if (!lastExchange.has(holder)) {
      reachability = FleetLease.markFleetHolderUnreachable(reachability, holder, now);
    }
    // A claim installs the holder's record, so none is made over a sign-in that still serves here.
    const signedIn = yield* signedInUntil(accountId, harness, sealed, wallNow);
    if (signedIn !== undefined)
      return { _tag: "wait", millis: signedIn - wallNow } satisfies Attempt;
    // A reachable holder that let this machine's copy expire is failing too. The count starts at
    // this process's first look, so a machine back from sleep gives the renewal time to arrive.
    let expired: FleetLease.FleetExpiredCopy | undefined;
    if (expiresAt <= wallNow) {
      const seen = expiredCopies.get(accountId);
      const since = seen?.holder === holder && seen.expiresMs === expiresAt ? seen.since : now;
      expired = { holder, since };
      expiredCopies.set(accountId, { holder, since, expiresMs: expiresAt });
    }
    const since = FleetLease.fleetHolderFailingSince(reachability, holder, {
      expiresMs: expiresAt,
      now: wallNow,
      expired,
    });
    if (since === undefined) return { _tag: "wait", millis: expiresAt - wallNow } satisfies Attempt;
    const untilTakeover = since + FleetLease.FLEET_LEASE_TTL_MS + 1 - now;
    if (untilTakeover > 0) return { _tag: "wait", millis: untilTakeover } satisfies Attempt;
    // The settle is recorded with the claim, from when it committed, or a follower replaced in
    // between renews at once.
    const claimed = yield* secretSync
      .takeOver(accountId, {
        expiresMs: expiresAt,
        unreachableSince: reachability.unreachableSince,
        expired,
        monotonicMs: now,
      })
      .pipe(
        Effect.tap((won) =>
          won
            ? monotonicMs.pipe(
                Effect.map((at) =>
                  claimSettles.set(accountId, at + Duration.toMillis(CLAIM_SETTLE)),
                ),
              )
            : Effect.void,
        ),
        Effect.mapError(transient("Could not take over the account's refresh lease.")),
        Effect.uninterruptible,
      );
    if (!claimed) return { _tag: "wait", millis: Duration.toMillis(MAX_BACKOFF) } satisfies Attempt;
    expiredCopies.delete(accountId);
    return { _tag: "wait", millis: Duration.toMillis(CLAIM_SETTLE) } satisfies Attempt;
  });

  /** For an account another machine holds the lease of: when to look again. */
  const awaitTakeover = Effect.fnUntraced(function* (
    accountId: AccountId,
    harness: HarnessRefresh,
    holder: string,
  ) {
    const sealed = yield* secretSync
      .sealedCredential(accountId)
      .pipe(Effect.mapError(transient("Could not read the account's fleet sign-in.")));
    if (Option.isNone(sealed)) return { _tag: "idle" } satisfies Attempt;
    return yield* takeoverStep(accountId, harness, holder, sealed.value).pipe(
      Effect.ensuring(Effect.sync(() => sealed.value.fill(0))),
    );
  });

  // The holder's refusal is every machine's: the fleet's copies ask for a sign-in too.
  const markSignedOut = (accountId: AccountId, detail: string) =>
    accounts.reportSignIn(accountId, { status: "unauthenticated", detail }).pipe(
      Effect.andThen(secretSync.reportNeedsSignIn(accountId)),
      Effect.catch((cause) =>
        Effect.logError("Could not mark an account as needing a sign-in", cause),
      ),
    );

  /** One look at the account's record: refresh it if due, else say when it will be. */
  const attempt = (accountId: AccountId, harness: HarnessRefresh) =>
    lockFor(accountId).withPermits(1)(
      Effect.gen(function* () {
        const right = yield* secretSync
          .refreshRight(accountId)
          .pipe(Effect.mapError(transient("Could not read the account's refresh lease.")));
        if (right._tag === "Peer") return yield* awaitTakeover(accountId, harness, right.holder);
        const settles = claimSettles.get(accountId);
        if (settles !== undefined) {
          const remaining = settles - (yield* monotonicMs);
          if (remaining > 0) return { _tag: "wait", millis: remaining } satisfies Attempt;
          claimSettles.delete(accountId);
        }
        const store = yield* host.credentials(harness.namespace, accountInstanceId(accountId));
        const stored = yield* store.get.pipe(
          Effect.mapError(transient("Could not read the account's sign-in from the vault.")),
        );
        if (Option.isNone(stored)) return { _tag: "idle" } satisfies Attempt;
        const credential = stored.value;
        const refusedRecord = refused.get(accountId);
        if (refusedRecord !== undefined && sameBytes(refusedRecord, credential)) {
          return { _tag: "idle" } satisfies Attempt;
        }
        refused.delete(accountId);
        const expiresAt = harness.expiresAt(credential);
        if (expiresAt === null) return { _tag: "idle" } satisfies Attempt;
        const wait =
          expiresAt - Duration.toMillis(harness.margin) - (yield* Clock.currentTimeMillis);
        if (wait > 0) return { _tag: "wait", millis: wait } satisfies Attempt;
        // A rotated refresh token may already be spent on the vendor's side: once the client
        // ran, its result must reach the vault.
        return yield* harness.refresh({ accountId, credential }).pipe(
          Effect.flatMap((rotated) =>
            store
              .set(rotated)
              .pipe(Effect.mapError(transient("Could not save the renewed sign-in in the vault."))),
          ),
          Effect.tap(() =>
            Effect.logInfo("Renewed an account's sign-in", { accountId, kind: harness.kind }),
          ),
          Effect.as({ _tag: "rotated" } satisfies Attempt),
          // Marked inside the uninterruptible part: a follower stopped after remembering the
          // refused record would leave the account looking ready to the one that replaces it.
          Effect.catchIf(
            (error) => error.reason === "rejected",
            (error) =>
              Effect.logWarning("An account's sign-in was refused; it needs a new sign-in", {
                accountId,
                kind: harness.kind,
                detail: error.detail,
              }).pipe(
                Effect.andThen(markSignedOut(accountId, error.detail)),
                Effect.andThen(Effect.sync(() => refused.set(accountId, credential))),
                Effect.as({ _tag: "rejected", detail: error.detail } satisfies Attempt),
              ),
          ),
          Effect.uninterruptible,
        );
      }),
    );

  /** Sleeps until the account is due, renews it, and repeats; idle once nothing is due. */
  const follow = Effect.fn("AccountRefresher.follow")(function* (
    accountId: AccountId,
    harness: HarnessRefresh,
  ) {
    let backoff = MIN_BACKOFF;
    while (true) {
      const result = yield* attempt(accountId, harness).pipe(Effect.result);
      if (result._tag === "Failure") {
        yield* Effect.logWarning("Could not renew an account's sign-in; retrying", {
          accountId,
          kind: harness.kind,
          detail: result.failure.detail,
        });
        yield* Effect.sleep(backoff);
        backoff = Duration.min(Duration.times(backoff, 2), MAX_BACKOFF);
        continue;
      }
      backoff = MIN_BACKOFF;
      const outcome = result.success;
      switch (outcome._tag) {
        case "idle":
        case "rejected":
          return;
        case "wait":
          yield* Effect.sleep(Duration.millis(outcome.millis));
          continue;
        case "rotated":
          continue;
      }
    }
  });

  const fibers = yield* FiberMap.make<AccountId>();
  // What each running follower was started for; a change to it starts a fresh one.
  const followed = new Map<AccountId, string>();
  const eligible = (account: AccountRecord) =>
    account.state === "ready" ? byKind.get(account.kind) : undefined;

  const reconcile = Effect.fnUntraced(function* (
    list: ReadonlyArray<AccountRecord>,
    joins: number,
  ) {
    const seen = new Set<AccountId>();
    for (const account of list) {
      const harness = eligible(account);
      if (harness === undefined) continue;
      seen.add(account.id);
      // A new credential (a sign-in, a rotation, a fleet install) is re-read from the start, and
      // so is every account once the fleet has members again.
      const key = `${account.kind}:${account.credentialGeneration}:${joins}`;
      if (followed.get(account.id) === key) continue;
      followed.set(account.id, key);
      yield* FiberMap.run(fibers, account.id, follow(account.id, harness));
    }
    for (const accountId of followed.keys()) {
      if (seen.has(accountId)) continue;
      followed.delete(accountId);
      expiredCopies.delete(accountId);
      claimSettles.delete(accountId);
      yield* FiberMap.remove(fibers, accountId);
    }
  });

  // Until Mesh lists a member, even a stored group reads every account as this machine's to renew,
  // so a recipient's follower stops at its access-only copy until the members arrive.
  const fleetWithMembers = (status: FleetSyncStatus) =>
    status.group !== null &&
    status.peers.some(
      (peer) =>
        peer.author !== null && (peer.problem === null || !fleetPeerProblemExcludes(peer.problem)),
    )
      ? status.group
      : null;

  // One stream, so a fleet status reaches the peer book before it restarts any follower. Losing
  // the members restarts nothing: a follower run then would read every account as its own.
  let list: ReadonlyArray<AccountRecord> = [];
  let fleet: string | null = null;
  let joins = 0;
  yield* Stream.merge(
    accounts.changes.pipe(Stream.map((records) => ({ _tag: "accounts", records }) as const)),
    fleetSync.statusChanges.pipe(Stream.map((status) => ({ _tag: "status", status }) as const)),
  ).pipe(
    Stream.runForEach(
      Effect.fnUntraced(function* (change) {
        if (change._tag === "accounts") {
          list = change.records;
        } else {
          yield* observePeers(change.status);
          const next = fleetWithMembers(change.status);
          if (next === fleet) return;
          fleet = next;
          if (next === null) return;
          joins += 1;
        }
        yield* reconcile(list, joins);
      }),
    ),
    Effect.forkScoped,
  );

  const refreshIfDue: AccountRefresher["Service"]["refreshIfDue"] = Effect.fn(
    "AccountRefresher.refreshIfDue",
  )(function* (accountId) {
    const account = (yield* accounts.list).find((candidate) => candidate.id === accountId);
    const harness = account === undefined ? undefined : byKind.get(account.kind);
    if (harness === undefined) return "no_credential" as const;
    const outcome = yield* attempt(accountId, harness);
    switch (outcome._tag) {
      case "rotated":
        return "rotated" as const;
      case "wait":
        return "not_due" as const;
      case "idle":
        return "no_credential" as const;
      case "rejected":
        return yield* new AccountRefreshError({ reason: "rejected", detail: outcome.detail });
    }
  });

  return AccountRefresher.of({ refreshIfDue });
});

/** Each harness builds its refresh from its own services. */
const HARNESS_REFRESHES = [
  makeClaudeRefresh,
  makeCodexRefresh,
  makeAntigravityRefresh,
  makeGitlabRefresh,
] as const;

export const layer = Layer.effect(
  AccountRefresher,
  Effect.all(HARNESS_REFRESHES).pipe(Effect.flatMap(make)),
);

/** The refresher with the given harnesses, for tests that fake the vendor clients. */
export const layerWith = (harnesses: ReadonlyArray<HarnessRefresh>) =>
  Layer.effect(AccountRefresher, make(harnesses));

/** A refresher that never renews anything, for test graphs that do not exercise it. */
export const layerTest = Layer.succeed(
  AccountRefresher,
  AccountRefresher.of({
    refreshIfDue: Effect.fn("AccountRefresher.refreshIfDue")(function* () {
      return yield* Effect.succeed("no_credential" as const);
    }),
  }),
);
