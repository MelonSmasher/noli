/**
 * One machine reads each fleet account's usage limits (its refresh lease holder, or a machine that
 * took over a silent or incapable one); the others follow its readings. One record per account,
 * outside the journal, whose operations are never deleted. Records move only between paired
 * members over Mesh and carry no secrets, so they are not signed.
 */
import {
  accountIdOfInstance,
  FLEET_ACCOUNTS_DOMAIN,
  FLEET_MAX_READINGS,
  type AccountId,
  FleetUsageReading,
  type FleetUsageReadingStatus,
  type ProviderInstanceId,
  type ServerProviderUsageLimits,
} from "@noli/contracts";
import type {
  FleetFollowedReading,
  FleetUsageRole,
  FleetUsageTicket,
  ProviderFleetUsage,
} from "@noli/provider-core/server/ProviderHost";
import { makeUnavailableUsageLimits } from "@noli/provider-core/server/usageLimits";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";

import * as FleetAccounts from "./FleetAccounts.ts";
import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetPolicy from "./FleetPolicy.ts";
import * as FleetSecretSync from "./FleetSecretSync.ts";
import { answeredFor, mergeReading, readingVersion } from "./fleetUsageReadingMerge.ts";

/** How long a follower's unanswered demand waits before it takes a silent reader's account over. */
const HAND_OFF_GRACE = Duration.minutes(2);
/** A new reader waits this long before its first read, so concurrent claims settle to one. */
const CLAIM_SETTLE = Duration.minutes(1);
/** How long an urgent request (a redemption, a user's refresh) waits for its answer. */
const URGENT_WAIT = Duration.seconds(30);

export class FleetUsageReadings extends Context.Service<
  FleetUsageReadings,
  {
    /** Every shared account's record version, for a peer granted `fleet.accounts`; else none. */
    readonly versions: (peer: string) => Effect.Effect<Readonly<Record<string, string>>>;
    /** The records whose version differs from what the peer holds. */
    readonly recordsFor: (
      peer: string,
      theirs: Readonly<Record<string, string>>,
    ) => Effect.Effect<ReadonlyArray<FleetUsageReading>>;
    /** Merges a peer's records into this machine's. */
    readonly receive: (
      peer: string,
      records: ReadonlyArray<FleetUsageReading>,
    ) => Effect.Effect<void>;
    /** Fires after any record changed, so peers hear of it. */
    readonly changes: Stream.Stream<void>;
    readonly seam: ProviderFleetUsage;
  }
>()("noli/fleet/FleetUsageReadings") {}

const statusOf = (limits: ServerProviderUsageLimits): FleetUsageReadingStatus =>
  limits.unavailable?.reason === "unsupported"
    ? "unsupported"
    : limits.unavailable?.reason === "probeFailed"
      ? "failed"
      : "ok";

/** What a follower shows: the last reading, or, before any, why the reader could not read. */
const followedOf = (record: FleetUsageReading): FleetFollowedReading | undefined => {
  if (record.observation) {
    return {
      limits: record.observation.limits,
      ...(record.observation.label ? { label: record.observation.label } : {}),
    };
  }
  const attempt = record.attempt;
  if (attempt === undefined || attempt.status === "ok") return undefined;
  const checkedAt = DateTime.formatIso(DateTime.makeUnsafe(attempt.at));
  return {
    limits: makeUnavailableUsageLimits({
      checkedAt,
      reason: attempt.status === "unsupported" ? "unsupported" : "probeFailed",
      ...(attempt.status === "needs_sign_in"
        ? { message: "Sign in to this account again to see its limits." }
        : {}),
    }),
  };
};

/** The part a follower shows, so a failed attempt after a reading does not show it again. */
const shownVersion = (record: FleetUsageReading) =>
  record.observation
    ? `o${record.observation.at}:${record.observation.author}`
    : record.attempt
      ? `a${record.attempt.at}:${record.attempt.author}`
      : "";

const pendingDemand = (record: FleetUsageReading) => {
  let pending = false;
  let urgent = false;
  for (const [origin, entry] of Object.entries(record.demand ?? {})) {
    const answered = answeredFor(record, origin);
    if (entry.seq > answered) pending = true;
    if (entry.urgent > answered) {
      pending = true;
      urgent = true;
    }
  }
  return { pending, urgent };
};

const RecordJson = Schema.fromJsonString(FleetUsageReading);
const parseRecord = Schema.decodeUnknownOption(RecordJson);
const encodeRecord = Schema.encodeEffect(RecordJson);

const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const accounts = yield* FleetAccounts.FleetAccounts;
  const policy = yield* FleetPolicy.FleetPolicy;
  const journal = yield* FleetJournal.FleetJournal;
  const secrets = yield* FleetSecretSync.FleetSecretSync;
  const { author: me } = yield* FleetIdentity.FleetIdentity;
  const scope = yield* Effect.scope;

  const lock = yield* Semaphore.make(1);
  const loaded = yield* NodeSqliteClient.readOnly(
    sql<{ readonly account_id: string; readonly record_json: string }>`
      SELECT account_id, record_json FROM account_limit_readings
    `,
  ).pipe(Effect.orElseSucceed(() => []));
  const records = yield* Ref.make(
    new Map(
      loaded.flatMap((row) => {
        const record = parseRecord(row.record_json);
        return Option.isSome(record) ? [[row.account_id, record.value] as const] : [];
      }),
    ),
  );
  const updates = yield* Effect.acquireRelease(PubSub.unbounded<string>(), PubSub.shutdown);
  const changed = yield* Effect.acquireRelease(PubSub.sliding<void>(1), PubSub.shutdown);
  // Local, in memory: when a claim settles, when this machine last asked, and how often the reader
  // has been heard from, counted rather than timed so word in the same millisecond still counts.
  const settleUntil = new Map<string, number>();
  const raisedAt = new Map<string, number>();
  const readerSignals = new Map<string, number>();
  const signalsAtRaise = new Map<string, number>();
  const heardSinceRaise = (accountId: string) =>
    (readerSignals.get(accountId) ?? 0) > (signalsAtRaise.get(accountId) ?? 0);
  const capableHere = new Map<string, boolean>();
  let lastFleetMode: boolean | undefined;

  const sharedAccounts = accounts.snapshot.pipe(
    Effect.map(
      (snapshot) =>
        new Set(
          [...snapshot.values()]
            .filter(
              (account) =>
                account.fields !== undefined &&
                // A kind whose sign-ins do not replicate is read on each machine that has one.
                FleetSecretSync.FLEET_SECRET_ACCOUNT_KINDS[account.fields.kind] !== undefined &&
                !account.tombstone &&
                account.withdrawnBy === undefined,
            )
            .map((account) => account.accountId as string),
        ),
    ),
  );

  // One reader per account only once every member that holds accounts understands readings; until
  // then each machine reads its own, as before.
  const fleetMode = Effect.gen(function* () {
    const authority = yield* policy.authority;
    if (authority.group.startsWith("solo.") || authority.members.size === 0) return false;
    return yield* policy.supports("usage.readings", FLEET_ACCOUNTS_DOMAIN);
  }).pipe(Effect.orElseSucceed(() => false));

  // Roles follow leases, claims, membership and what peers advertise: each account's streams
  // look again when any of those may have moved.
  const announceAll = sharedAccounts.pipe(
    Effect.flatMap((shared) =>
      Effect.forEach(shared, (accountId) => PubSub.publish(updates, accountId), { discard: true }),
    ),
  );
  const noticeFleetMode = Effect.gen(function* () {
    const mode = yield* fleetMode;
    if (mode === lastFleetMode) return;
    lastFleetMode = mode;
    yield* announceAll;
  });

  const granted = Effect.fn("FleetUsageReadings.granted")(
    function* (peer: string) {
      const authority = yield* policy.authority;
      if (!authority.members.has(peer)) return false;
      return (yield* journal.grants).some(
        (grant) => grant.peer === peer && grant.domain === FLEET_ACCOUNTS_DOMAIN && grant.granted,
      );
    },
    Effect.orElseSucceed(() => false),
  );

  const write = Effect.fn("FleetUsageReadings.write")(function* (record: FleetUsageReading) {
    const json = yield* encodeRecord(record);
    yield* sql`
      INSERT INTO account_limit_readings (account_id, record_json)
      VALUES (${record.accountId}, ${json})
      ON CONFLICT (account_id) DO UPDATE SET record_json = excluded.record_json
    `;
  });

  // Applies `change` to an account's record under the lock; writes and announces only a change.
  const update = (accountId: string, change: (record: FleetUsageReading) => FleetUsageReading) =>
    lock.withPermits(1)(
      Effect.gen(function* () {
        const current = (yield* Ref.get(records)).get(accountId) ?? {
          accountId: accountId as AccountId,
        };
        const next = change(current);
        // No write and no wake for a change that changes nothing.
        if (readingVersion(next) === readingVersion(current)) return current;
        yield* write(next);
        yield* Ref.update(records, (map) => new Map(map).set(accountId, next));
        yield* PubSub.publish(updates, accountId);
        yield* PubSub.publish(changed, undefined);
        return next;
      }),
    );

  const recordOf = (accountId: string) =>
    Ref.get(records).pipe(Effect.map((map) => map.get(accountId)));

  const leaseHolder = (accountId: string) =>
    secrets.refreshRight(accountId as AccountId).pipe(
      Effect.map((right) => (right._tag === "Local" ? me : right.holder)),
      Effect.orElseSucceed(() => me),
    );

  const readerOf = Effect.fn("FleetUsageReadings.readerOf")(function* (accountId: string) {
    const claimed = (yield* recordOf(accountId))?.reader?.holder;
    return claimed ?? (yield* leaseHolder(accountId));
  });

  const roleOfAccount = Effect.fn("FleetUsageReadings.roleOfAccount")(function* (
    accountId: string,
  ) {
    if (!(yield* fleetMode) || !(yield* sharedAccounts).has(accountId)) return "local" as const;
    if ((yield* readerOf(accountId)) !== me) return "follow" as const;
    const settled = (settleUntil.get(accountId) ?? 0) <= (yield* Clock.currentTimeMillis);
    return settled ? ("read" as const) : ("follow" as const);
  });

  const accountOf = (instanceId: ProviderInstanceId) => accountIdOfInstance(instanceId);

  const role = (instanceId: ProviderInstanceId): Effect.Effect<FleetUsageRole> => {
    const accountId = accountOf(instanceId);
    return accountId === undefined ? Effect.succeed("local") : roleOfAccount(accountId);
  };

  const begin = Effect.fn("FleetUsageReadings.begin")(function* (instanceId: ProviderInstanceId) {
    const accountId = accountOf(instanceId);
    const record = accountId === undefined ? undefined : yield* recordOf(accountId);
    const answered: Record<string, number> = {};
    for (const [origin, entry] of Object.entries(record?.demand ?? {})) {
      answered[origin] = Math.max(entry.seq, entry.urgent);
    }
    const urgent = record !== undefined && pendingDemand(record).urgent;
    return { answered, urgent } satisfies FleetUsageTicket;
  });

  const publish = Effect.fn("FleetUsageReadings.publish")(function* (
    instanceId: ProviderInstanceId,
    reading: FleetFollowedReading,
    ticket: FleetUsageTicket,
  ) {
    const accountId = accountOf(instanceId);
    if (accountId === undefined || (yield* roleOfAccount(accountId)) !== "read") return;
    const now = yield* Clock.currentTimeMillis;
    yield* update(accountId, (record) =>
      mergeReading(record, {
        accountId: record.accountId,
        observation: {
          author: me,
          at: Math.max(now, (record.observation?.at ?? 0) + 1),
          limits: reading.limits,
          ...(reading.label ? { label: reading.label.slice(0, 256) } : {}),
        },
        attempt: {
          author: me,
          at: Math.max(now, (record.attempt?.at ?? 0) + 1),
          status: statusOf(reading.limits),
        },
        answered: ticket.answered,
      }),
    );
  });

  const attempt = Effect.fn("FleetUsageReadings.attempt")(function* (
    instanceId: ProviderInstanceId,
    reported: FleetUsageReadingStatus,
  ) {
    const accountId = accountOf(instanceId);
    if (accountId === undefined || (yield* roleOfAccount(accountId)) !== "read") return;
    // Only the lease holder's refused sign-in is the account's; a reader that took over holds a
    // copy that may have lapsed alone, so another machine may read instead.
    const status =
      reported === "needs_sign_in" && (yield* leaseHolder(accountId)) !== me
        ? "incapable"
        : reported;
    // A machine that cannot read claims nothing until it asks again able to.
    if (status === "incapable") capableHere.set(accountId, false);
    const now = yield* Clock.currentTimeMillis;
    yield* update(accountId, (record) =>
      mergeReading(record, {
        accountId: record.accountId,
        attempt: { author: me, at: Math.max(now, (record.attempt?.at ?? 0) + 1), status },
      }),
    );
  });

  /** Takes the account over from a reader that cannot read or stays silent. */
  const claim = Effect.fn("FleetUsageReadings.claim")(function* (accountId: string) {
    if (!(capableHere.get(accountId) ?? false)) return;
    if ((yield* roleOfAccount(accountId)) !== "follow") return;
    if ((yield* readerOf(accountId)) === me) return;
    const after = yield* update(accountId, (current) =>
      mergeReading(current, {
        accountId: current.accountId,
        reader: { holder: me, epoch: (current.reader?.epoch ?? 0) + 1 },
      }),
    );
    if (after.reader?.holder !== me) return;
    settleUntil.set(accountId, (yield* Clock.currentTimeMillis) + Duration.toMillis(CLAIM_SETTLE));
    yield* Effect.logInfo("Took over reading a fleet account's usage.", { accountId });
    // Once settled, this machine answers the demand that is still waiting.
    yield* Effect.sleep(CLAIM_SETTLE).pipe(
      Effect.andThen(PubSub.publish(updates, accountId)),
      Effect.forkIn(scope),
    );
  });

  const handOffIfSilent = Effect.fn("FleetUsageReadings.handOffIfSilent")(function* (
    accountId: string,
    raised: number,
  ) {
    yield* Effect.sleep(HAND_OFF_GRACE);
    if (raisedAt.get(accountId) !== raised) return;
    const record = yield* recordOf(accountId);
    const mine = record?.demand?.[me];
    if (record === undefined || mine === undefined) return;
    if (Math.max(mine.seq, mine.urgent) <= answeredFor(record, me)) return;
    // Any word from the reader since the demand, even a failure, shows it is alive.
    if (heardSinceRaise(accountId)) return;
    yield* claim(accountId);
  });

  const request = Effect.fn("FleetUsageReadings.request")(function* (
    instanceId: ProviderInstanceId,
    options: { readonly urgent: boolean; readonly capable: boolean },
  ) {
    const accountId = accountOf(instanceId);
    if (accountId === undefined || (yield* roleOfAccount(accountId)) !== "follow") return undefined;
    capableHere.set(accountId, options.capable);
    const now = yield* Clock.currentTimeMillis;
    return yield* Effect.scoped(
      Effect.gen(function* () {
        // Subscribed before asking, so an answer that lands at once is not missed.
        const subscription = yield* PubSub.subscribe(updates);
        let target = 0;
        let rearm = false;
        let attemptAtAsk: FleetUsageReading["attempt"];
        // Decided under the lock, so concurrent asks and the reader's word are seen in order.
        yield* update(accountId, (record) => {
          attemptAtAsk = record.attempt;
          const answered = answeredFor(record, me);
          const mine = record.demand?.[me];
          const raised = raisedAt.get(accountId);
          // A demand still waiting is asked again once the reader answered it with a failure, once
          // the grace passed, or after a restart, so neither the reader nor the hand-off forgets it.
          const stale =
            raised === undefined ||
            heardSinceRaise(accountId) ||
            now - raised >= Duration.toMillis(HAND_OFF_GRACE);
          const waitingAny = Math.max(mine?.seq ?? 0, mine?.urgent ?? 0) > answered;
          const waiting = options.urgent ? (mine?.urgent ?? 0) : (mine?.seq ?? 0);
          if (waiting > answered && !stale) {
            target = waiting;
            return record;
          }
          // Numbered past anything this machine asked or was answered, so a restart never reuses one.
          target = Math.max(mine?.seq ?? 0, mine?.urgent ?? 0, answered) + 1;
          // Making a waiting demand urgent keeps its hand-off deadline.
          rearm = stale || !waitingAny;
          if (rearm) {
            raisedAt.set(accountId, now);
            signalsAtRaise.set(accountId, readerSignals.get(accountId) ?? 0);
          }
          return mergeReading(record, {
            accountId: record.accountId,
            demand: { [me]: { seq: target, urgent: options.urgent ? target : 0 } },
          });
        });
        if (rearm) {
          yield* handOffIfSilent(accountId, now).pipe(
            Effect.ignoreCause({ log: true }),
            Effect.forkIn(scope),
          );
        }
        if (!options.urgent) return undefined;
        // A redemption or a user's refresh waits, bounded, for the reading that answers it, or for
        // the reader's word that it could not read.
        const failedSinceAsk = (record: FleetUsageReading, reader: string) =>
          record.attempt !== undefined &&
          record.attempt.status !== "ok" &&
          record.attempt.author !== me &&
          // From the reader, or from the one this machine just took the account over from.
          (record.attempt.author === reader || reader === me) &&
          (record.attempt.at !== attemptAtAsk?.at || record.attempt.author !== attemptAtAsk.author);
        const answer = yield* Stream.concat(
          Stream.make(accountId),
          Stream.fromSubscription(subscription),
        ).pipe(
          Stream.filter((id) => id === accountId),
          Stream.mapEffect(() =>
            Effect.map(Effect.all([recordOf(accountId), readerOf(accountId)]), ([record, reader]) =>
              record !== undefined &&
              (answeredFor(record, me) >= target || failedSinceAsk(record, reader))
                ? record
                : undefined,
            ),
          ),
          Stream.filter((record): record is FleetUsageReading => record !== undefined),
          Stream.runHead,
          Effect.timeoutOption(URGENT_WAIT),
        );
        // Only a reading that answered this ask is returned; a failure leaves the caller with none.
        const record = Option.getOrUndefined(Option.flatten(answer));
        return record !== undefined && answeredFor(record, me) >= target
          ? followedOf(record)
          : undefined;
      }),
    );
  });

  // One account's view each time its record changes, repeated only when its key changes.
  const accountStream = <A>(
    instanceId: ProviderInstanceId,
    view: (
      accountId: string,
    ) => Effect.Effect<{ readonly key: string; readonly value: A | undefined } | undefined>,
  ): Stream.Stream<A> => {
    const accountId = accountOf(instanceId);
    if (accountId === undefined) return Stream.empty;
    return Stream.unwrap(
      Effect.gen(function* () {
        const subscription = yield* PubSub.subscribe(updates);
        return Stream.concat(Stream.make(accountId), Stream.fromSubscription(subscription)).pipe(
          Stream.filter((id) => id === accountId),
          Stream.mapEffect(() => view(accountId)),
          Stream.filter(
            (viewed): viewed is { readonly key: string; readonly value: A | undefined } =>
              viewed !== undefined,
          ),
          Stream.changesWith((a, b) => a.key === b.key),
          Stream.map((viewed) => viewed.value),
          Stream.filter((value): value is A => value !== undefined),
        );
      }),
    );
  };

  // Shown wherever the fleet reads the account, the reader included, and again on a role change.
  const followed = (instanceId: ProviderInstanceId) =>
    accountStream(instanceId, (accountId) =>
      Effect.gen(function* () {
        const record = yield* recordOf(accountId);
        if (record === undefined) return undefined;
        const currentRole = yield* roleOfAccount(accountId);
        return {
          key: `${currentRole}|${shownVersion(record)}`,
          value: currentRole === "local" ? undefined : followedOf(record),
        };
      }),
    );

  // Emits only when the demand or this machine's role changes, so a reader that answers with its
  // latest reading or an attempt does not ask itself again.
  const demands = (instanceId: ProviderInstanceId) =>
    accountStream(instanceId, (accountId) =>
      Effect.gen(function* () {
        const record = yield* recordOf(accountId);
        if (record === undefined) return undefined;
        const currentRole = yield* roleOfAccount(accountId);
        const { pending, urgent } = pendingDemand(record);
        const demandKey = readingVersion({
          accountId: record.accountId,
          ...(record.demand ? { demand: record.demand } : {}),
        });
        return {
          key: `${currentRole}|${demandKey}`,
          value: currentRole === "read" && pending ? urgent : undefined,
        };
      }),
    );

  const versions = Effect.fn("FleetUsageReadings.versions")(
    function* (peer: string) {
      yield* noticeFleetMode;
      const result: Record<string, string> = {};
      if (!(yield* granted(peer))) return result;
      const shared = yield* sharedAccounts;
      for (const [accountId, record] of yield* Ref.get(records)) {
        if (shared.has(accountId)) result[accountId] = readingVersion(record);
      }
      return result;
    },
    Effect.orElseSucceed((): Readonly<Record<string, string>> => ({})),
  );

  const recordsFor = Effect.fn("FleetUsageReadings.recordsFor")(
    function* (peer: string, theirs: Readonly<Record<string, string>>) {
      const out: Array<FleetUsageReading> = [];
      if (!(yield* granted(peer))) return out;
      const shared = yield* sharedAccounts;
      for (const [accountId, record] of yield* Ref.get(records)) {
        if (out.length >= FLEET_MAX_READINGS) break;
        if (shared.has(accountId) && theirs[accountId] !== readingVersion(record)) {
          out.push(record);
        }
      }
      return out;
    },
    Effect.orElseSucceed((): ReadonlyArray<FleetUsageReading> => []),
  );

  const receive = Effect.fn("FleetUsageReadings.receive")(
    function* (peer: string, incoming: ReadonlyArray<FleetUsageReading>) {
      if (incoming.length === 0 || !(yield* granted(peer))) return;
      const shared = yield* sharedAccounts;
      for (const record of incoming.slice(0, FLEET_MAX_READINGS)) {
        if (!shared.has(record.accountId)) continue;
        let rearmAt: number | undefined;
        const now = yield* Clock.currentTimeMillis;
        const after = yield* update(record.accountId, (current) => {
          const merged = mergeReading(current, record);
          const heard = (part: "observation" | "attempt") =>
            merged[part] !== undefined &&
            merged[part]!.author !== me &&
            (current[part]?.at !== merged[part]!.at ||
              current[part]?.author !== merged[part]!.author);
          // A new claim is word too: its holder settles before it reads.
          const claimed =
            merged.reader !== undefined &&
            merged.reader.holder !== me &&
            (current.reader?.holder !== merged.reader.holder ||
              current.reader.epoch !== merged.reader.epoch);
          // Counted under the lock and before the merge is announced, so a duplicate of the same
          // word counts once and whatever the merge wakes sees it.
          if (heard("observation") || heard("attempt") || claimed) {
            readerSignals.set(record.accountId, (readerSignals.get(record.accountId) ?? 0) + 1);
          }
          // A new reader may go silent too: a demand still waiting gives it the grace from now.
          const mine = merged.demand?.[me];
          if (
            claimed &&
            mine !== undefined &&
            Math.max(mine.seq, mine.urgent) > answeredFor(merged, me)
          ) {
            rearmAt = now;
            raisedAt.set(record.accountId, now);
            signalsAtRaise.set(record.accountId, readerSignals.get(record.accountId) ?? 0);
          }
          return merged;
        });
        if (rearmAt !== undefined) {
          yield* handOffIfSilent(record.accountId, rearmAt).pipe(
            Effect.ignoreCause({ log: true }),
            Effect.forkIn(scope),
          );
        }
        // A reader that cannot read hands the account over at once to a machine that asked.
        if (
          after.attempt?.status === "incapable" &&
          after.attempt.author === (yield* readerOf(record.accountId)) &&
          pendingDemand(after).pending
        ) {
          yield* claim(record.accountId).pipe(Effect.ignoreCause({ log: true }));
        }
      }
    },
    Effect.ignoreCause({ log: true }),
  );

  // Records of accounts no longer shared go, so a withdrawn account's reading never travels.
  yield* accounts.changes.pipe(
    Stream.runForEach(() =>
      Effect.gen(function* () {
        const shared = yield* sharedAccounts;
        for (const accountId of (yield* Ref.get(records)).keys()) {
          if (shared.has(accountId)) continue;
          yield* lock.withPermits(1)(
            sql`DELETE FROM account_limit_readings WHERE account_id = ${accountId}`.pipe(
              Effect.andThen(
                Ref.update(records, (map) => {
                  const next = new Map(map);
                  next.delete(accountId);
                  return next;
                }),
              ),
            ),
          );
        }
        yield* announceAll;
      }),
    ),
    Effect.ignoreCause({ log: true }),
    Effect.forkIn(scope),
  );
  yield* secrets.changes.pipe(
    Stream.runForEach((change) =>
      change._tag === "LeaseChanged" ? PubSub.publish(updates, change.accountId) : Effect.void,
    ),
    Effect.ignoreCause({ log: true }),
    Effect.forkIn(scope),
  );
  yield* policy.changes.pipe(
    Stream.runForEach(() => noticeFleetMode),
    Effect.ignoreCause({ log: true }),
    Effect.forkIn(scope),
  );

  return FleetUsageReadings.of({
    versions,
    recordsFor,
    receive,
    changes: Stream.fromPubSub(changed),
    seam: {
      role,
      begin,
      publish: (instanceId, reading, ticket) =>
        publish(instanceId, reading, ticket).pipe(Effect.ignoreCause({ log: true })),
      attempt: (instanceId, status) =>
        attempt(instanceId, status).pipe(Effect.ignoreCause({ log: true })),
      request: (instanceId, options) =>
        request(instanceId, options).pipe(
          Effect.catchCause((cause) =>
            Effect.logWarning("A fleet usage request failed.", { cause }).pipe(
              Effect.as(undefined),
            ),
          ),
        ),
      followed,
      demands,
    },
  });
});

export const layer = Layer.effect(FleetUsageReadings, make);
