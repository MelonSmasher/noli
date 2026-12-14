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
/** A part stamped further ahead than this would outrank every later reading, so it is refused. */
const MAX_CLOCK_LEAD_MS = 60_000;
const SKEW_WARNING_INTERVAL_MS = Duration.toMillis(Duration.hours(1));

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

const withoutFutureParts = (record: FleetUsageReading, latest: number) => {
  const { observation, attempt, ...rest } = record;
  const keepObservation = observation !== undefined && observation.at <= latest;
  const keepAttempt = attempt !== undefined && attempt.at <= latest;
  return {
    record: {
      ...rest,
      ...(keepObservation ? { observation } : {}),
      ...(keepAttempt ? { attempt } : {}),
    } satisfies FleetUsageReading,
    skewed:
      (observation !== undefined && !keepObservation) || (attempt !== undefined && !keepAttempt),
  };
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
  // Local, in memory: when a claim settles, when this machine asked, and the reader's last sign.
  const settleUntil = new Map<string, number>();
  const raisedAt = new Map<string, number>();
  const readerSignalAt = new Map<string, number>();
  const capableHere = new Map<string, boolean>();
  const skewWarnedAt = new Map<string, number>();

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
        const existing = (yield* Ref.get(records)).get(accountId);
        const current = existing ?? { accountId: accountId as AccountId };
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

  const stamp = (previous: number | undefined) =>
    Clock.currentTimeMillis.pipe(Effect.map((now) => Math.max(now, (previous ?? 0) + 1)));

  const begin = Effect.fn("FleetUsageReadings.begin")(function* (instanceId: ProviderInstanceId) {
    const accountId = accountOf(instanceId);
    const record = accountId === undefined ? undefined : yield* recordOf(accountId);
    const answered: Record<string, number> = {};
    for (const [origin, entry] of Object.entries(record?.demand ?? {})) {
      answered[origin] = Math.max(entry.seq, entry.urgent);
    }
    return { answered } satisfies FleetUsageTicket;
  });

  const publish = Effect.fn("FleetUsageReadings.publish")(function* (
    instanceId: ProviderInstanceId,
    reading: FleetFollowedReading,
    ticket: FleetUsageTicket,
  ) {
    const accountId = accountOf(instanceId);
    if (accountId === undefined || (yield* roleOfAccount(accountId)) !== "read") return;
    const now = yield* Clock.currentTimeMillis;
    yield* update(accountId, (record) => {
      const answered = { ...record.observation?.answered };
      for (const [origin, seq] of Object.entries(ticket.answered)) {
        answered[origin] = Math.max(answered[origin] ?? 0, seq);
      }
      const observationAt = Math.max(now, (record.observation?.at ?? 0) + 1);
      const attemptAt = Math.max(now, (record.attempt?.at ?? 0) + 1);
      return mergeReading(record, {
        accountId: record.accountId,
        observation: {
          author: me,
          at: observationAt,
          limits: reading.limits,
          ...(reading.label ? { label: reading.label.slice(0, 256) } : {}),
          answered,
        },
        attempt: { author: me, at: attemptAt, status: statusOf(reading.limits) },
      });
    });
  });

  const attempt = Effect.fn("FleetUsageReadings.attempt")(function* (
    instanceId: ProviderInstanceId,
    status: FleetUsageReadingStatus,
  ) {
    const accountId = accountOf(instanceId);
    if (accountId === undefined || (yield* roleOfAccount(accountId)) !== "read") return;
    const at = yield* stamp((yield* recordOf(accountId))?.attempt?.at);
    yield* update(accountId, (record) =>
      mergeReading(record, {
        accountId: record.accountId,
        attempt: { author: me, at: Math.max(at, (record.attempt?.at ?? 0) + 1), status },
      }),
    );
  });

  /** Takes the account over from a reader that cannot read or stays silent. */
  const claim = Effect.fn("FleetUsageReadings.claim")(function* (accountId: string) {
    if (!(capableHere.get(accountId) ?? false)) return;
    if ((yield* roleOfAccount(accountId)) !== "follow") return;
    if ((yield* readerOf(accountId)) === me) return;
    const record = yield* recordOf(accountId);
    yield* update(accountId, (current) =>
      mergeReading(current, {
        accountId: current.accountId,
        reader: { holder: me, epoch: (record?.reader?.epoch ?? 0) + 1 },
      }),
    );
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
    if ((readerSignalAt.get(accountId) ?? 0) > raised) return;
    yield* claim(accountId);
  });

  const request = Effect.fn("FleetUsageReadings.request")(function* (
    instanceId: ProviderInstanceId,
    options: { readonly urgent: boolean; readonly capable: boolean },
  ) {
    const accountId = accountOf(instanceId);
    if (accountId === undefined || (yield* roleOfAccount(accountId)) !== "follow") return;
    capableHere.set(accountId, options.capable);
    const before = (yield* recordOf(accountId)) ?? { accountId: accountId as AccountId };
    const answered = answeredFor(before, me);
    const mine = before.demand?.[me];
    const pending = options.urgent
      ? mine !== undefined && mine.urgent > answered
      : mine !== undefined && Math.max(mine.seq, mine.urgent) > answered;
    let target = options.urgent ? (mine?.urgent ?? 0) : (mine?.seq ?? 0);
    if (!pending) {
      // Numbered past anything this machine asked or was answered, so a restart never reuses one.
      const seq = Math.max(mine?.seq ?? 0, mine?.urgent ?? 0, answered) + 1;
      target = seq;
      yield* update(accountId, (record) => ({
        ...record,
        demand: {
          ...record.demand,
          [me]: { seq, urgent: options.urgent ? seq : (mine?.urgent ?? 0) },
        },
      }));
      const raised = yield* Clock.currentTimeMillis;
      raisedAt.set(accountId, raised);
      yield* handOffIfSilent(accountId, raised).pipe(
        Effect.ignoreCause({ log: true }),
        Effect.forkIn(scope),
      );
    }
    if (!options.urgent) return;
    // A redemption or a user's refresh waits, bounded, for the reading that answers it.
    yield* Stream.concat(Stream.make(accountId), Stream.fromPubSub(updates)).pipe(
      Stream.filter((id) => id === accountId),
      Stream.mapEffect(() => recordOf(accountId)),
      Stream.filter((record) => record !== undefined && answeredFor(record, me) >= target),
      Stream.runHead,
      Effect.timeoutOption(URGENT_WAIT),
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

  const withoutDemand = ({ demand: _demand, ...rest }: FleetUsageReading): FleetUsageReading =>
    rest;

  const followed = (instanceId: ProviderInstanceId) =>
    accountStream(instanceId, (accountId) =>
      recordOf(accountId).pipe(
        Effect.map((record) =>
          record === undefined
            ? undefined
            : { key: readingVersion(withoutDemand(record)), value: followedOf(record) },
        ),
      ),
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
      const now = yield* Clock.currentTimeMillis;
      for (const received of incoming.slice(0, FLEET_MAX_READINGS)) {
        if (!shared.has(received.accountId)) continue;
        const { record, skewed } = withoutFutureParts(received, now + MAX_CLOCK_LEAD_MS);
        if (skewed && now - (skewWarnedAt.get(peer) ?? -Infinity) >= SKEW_WARNING_INTERVAL_MS) {
          skewWarnedAt.set(peer, now);
          yield* Effect.logWarning("Refused a fleet usage reading stamped ahead of this clock.", {
            peer,
          });
        }
        const before = yield* recordOf(record.accountId);
        const after = yield* update(record.accountId, (current) => mergeReading(current, record));
        const heard = (part: "observation" | "attempt") =>
          after[part] !== undefined &&
          after[part]!.author !== me &&
          (before?.[part]?.at !== after[part]!.at ||
            before?.[part]?.author !== after[part]!.author);
        if (heard("observation") || heard("attempt")) readerSignalAt.set(record.accountId, now);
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
      }),
    ),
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
        request(instanceId, options).pipe(Effect.ignoreCause({ log: true })),
      followed,
      demands,
    },
  });
});

export const layer = Layer.effect(FleetUsageReadings, make);
