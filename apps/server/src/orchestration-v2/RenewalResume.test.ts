import { assert, it } from "@effect/vitest";
import {
  AccountId,
  type AccountRecord,
  accountInstanceId,
  ProviderDriverKind,
  type ProviderInstanceId,
  ProviderSessionId,
  ProviderThreadId,
  ProviderTurnId,
  RunId,
  ThreadId,
} from "@noli/contracts";
import type * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as TestClock from "effect/testing/TestClock";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as FleetSecretSync from "../fleet/FleetSecretSync.ts";
import {
  claudeCredentialFromOauth,
  encodeClaudeCredential,
} from "../provider/Drivers/ClaudeHome.ts";
import type * as EffectOutbox from "./EffectOutbox.ts";
import * as EventSink from "./EventSink.ts";
import * as ProviderSessionManager from "./ProviderSessionManager.ts";
import * as RenewalResume from "./RenewalResume.ts";

const ACCOUNT = AccountId.make("00000000-0000-4000-8000-0000000000e1");
const account: AccountRecord = {
  id: ACCOUNT,
  kind: "claude",
  label: "Claude",
  identity: {},
  state: "ready",
  scope: "fleet",
  enabled: true,
  order: 0,
  weight: 1,
  credentialGeneration: 3,
};
const run: RenewalResume.RenewalRun = {
  id: RunId.make("run:renewal"),
  threadId: ThreadId.make("thread:renewal"),
  providerInstanceId: accountInstanceId(ACCOUNT),
};
const failed: ProviderAdapter.ProviderAdapterEvent = {
  type: "turn.terminal",
  driver: ProviderDriverKind.make("claudeAgent"),
  providerThreadId: ProviderThreadId.make("provider-thread:renewal"),
  providerTurnId: ProviderTurnId.make("provider-turn:renewal"),
  runOrdinal: 4,
  failureItemOrdinal: 401,
  status: "failed",
  failure: {
    class: "provider_error",
    reason: "auth",
    message: "Failed to authenticate: OAuth token revoked.",
    code: "authentication_failed",
    retryable: false,
  },
  threadDisposition: "reusable",
};

const terminalStatuses = (ingested: ReadonlyArray<RenewalResume.RoutedProviderEvent>) =>
  ingested.map(({ event }) => (event.type === "turn.terminal" ? event.status : event.type));

/** The holder's sealed sign-in, renewable until `expiresAt`. */
const holderSignIn = (expiresAt: number) =>
  encodeClaudeCredential(
    claudeCredentialFromOauth({ accessToken: "access", refreshToken: "refresh", expiresAt })!,
  );

/** Runs `body` against the service over an account at generation 3 that `renewer` renews. */
const withRenewal = <A, E>(
  options: {
    readonly credentialChanged: boolean;
    /** The running process took the renewed sign-in when the turn failed. */
    readonly renewedInPlace?: true;
    /** The running process was handed the current sign-in and failed on it. */
    readonly ignored?: Effect.Effect<boolean>;
    readonly renewer: "Local" | "Peer";
    /** When the holder's latest sealed sign-in expires; none is sealed without it. */
    readonly holderExpiresAt?: number;
  },
  body: (harness: {
    readonly accounts: SubscriptionRef.SubscriptionRef<ReadonlyArray<AccountRecord>>;
    readonly released: Deferred.Deferred<ProviderSessionManager.ProviderSessionReleaseReason>;
    readonly renewed: ReadonlyArray<ProviderInstanceId>;
    readonly queued: ReadonlyArray<EffectOutbox.PendingOrchestrationEffectV2>;
    readonly ingested: ReadonlyArray<RenewalResume.RoutedProviderEvent>;
    /** What the service asked for, in order. */
    readonly steps: ReadonlyArray<string>;
    readonly ingest: (
      failedRun: RenewalResume.RenewalRun,
    ) => Effect.Effect<void, never, RenewalResume.RenewalResume>;
  }) => Effect.Effect<A, E, RenewalResume.RenewalResume>,
) =>
  Effect.gen(function* () {
    const accounts = yield* SubscriptionRef.make<ReadonlyArray<AccountRecord>>([account]);
    const released = yield* Deferred.make<ProviderSessionManager.ProviderSessionReleaseReason>();
    const queued: Array<EffectOutbox.PendingOrchestrationEffectV2> = [];
    const renewed: Array<ProviderInstanceId> = [];
    const ingested: Array<RenewalResume.RoutedProviderEvent> = [];
    const steps: Array<string> = [];
    const layer = RenewalResume.layer.pipe(
      Layer.provide(
        Layer.mergeAll(
          // oxlint-disable-next-line noli/no-mock-soup-in-tests -- the service reads only the account's generation; a real store would test the vault and fleet journal.
          Layer.mock(AccountStore.AccountStore)({
            list: SubscriptionRef.get(accounts),
            changes: SubscriptionRef.changes(accounts),
          }),
          // oxlint-disable-next-line noli/no-mock-soup-in-tests -- the service reads only who renews the account and the holder's sealed sign-in.
          Layer.mock(FleetSecretSync.FleetSecretSync)({
            refreshRight: () =>
              Effect.succeed(
                options.renewer === "Local"
                  ? { _tag: "Local" as const }
                  : { _tag: "Peer" as const, holder: "peer" },
              ),
            sealedCredential: () =>
              Effect.succeed(
                options.holderExpiresAt === undefined
                  ? Option.none()
                  : Option.some(holderSignIn(options.holderExpiresAt)),
              ),
          }),
          // oxlint-disable-next-line noli/no-mock-soup-in-tests -- the service only asks for the release; live sessions are the session manager's tests.
          Layer.mock(ProviderSessionManager.ProviderSessionManagerV2)({
            releaseUnlessBusy: (input) =>
              Deferred.succeed(released, input.reason).pipe(Effect.as(true)),
            retireForRenewal: () =>
              Effect.sync(() => {
                steps.push("read work");
                return Effect.sync(() => void steps.push("record work"));
              }),
            renewCredentials: (instanceId) => Effect.sync(() => void renewed.push(instanceId)),
          }),
          // oxlint-disable-next-line noli/no-mock-soup-in-tests -- the service only queues the continuation; the runtime layer test stores it for real.
          Layer.mock(EventSink.EventSinkV2)({
            writeWithEffects: (input) =>
              Effect.sync(() => {
                queued.push(...input.effects);
                steps.push("continue");
                return [];
              }),
          }),
        ),
      ),
    );
    const ingest = (failedRun: RenewalResume.RenewalRun) =>
      Effect.gen(function* () {
        const renewal = yield* RenewalResume.RenewalResume;
        yield* renewal.ingest({
          routed: { event: failed, accepted: true },
          run: failedRun,
          session: {
            providerSessionId: ProviderSessionId.make("provider-session:renewal"),
            credentialChanged: Effect.succeed(options.credentialChanged),
            ...(options.renewedInPlace === true
              ? { credentialRenewedInPlace: Effect.succeed(true) }
              : {}),
            ...(options.ignored === undefined ? {} : { credentialIgnored: options.ignored }),
          },
          ingest: (routed) =>
            Effect.sync(() => {
              ingested.push(routed);
              steps.push("settle");
            }),
        });
      });
    return yield* body({ accounts, released, renewed, queued, ingested, steps, ingest }).pipe(
      Effect.provide(layer),
    );
  });

it.effect("settles a turn its renewed sign-in revoked as cancelled, then continues it", () =>
  withRenewal({ credentialChanged: true, renewer: "Local" }, (harness) =>
    Effect.gen(function* () {
      yield* harness.ingest(run);
      assert.deepEqual(terminalStatuses(harness.ingested), ["cancelled"]);
      assert.deepEqual(
        harness.queued.map((effect) => effect.request),
        [{ type: "provider-runtime.continue", sourceRunId: run.id, cause: "credential_renewed" }],
      );
      // Settling ends the records of its agents, and the continuation reads what was recorded.
      assert.deepEqual(harness.steps, ["read work", "settle", "record work", "continue"]);
      assert.equal(yield* Deferred.await(harness.released), "credential_changed");
    }),
  ),
);

it.effect("continues such a turn on the same process when that took the renewed sign-in", () =>
  withRenewal({ credentialChanged: false, renewedInPlace: true, renewer: "Local" }, (harness) =>
    Effect.gen(function* () {
      yield* harness.ingest(run);
      assert.deepEqual(terminalStatuses(harness.ingested), ["cancelled"]);
      assert.deepEqual(harness.steps, ["settle", "continue"]);
      // Releasing it would end the background work it runs.
      yield* TestClock.adjust("1 minute");
      assert.isFalse(yield* Deferred.isDone(harness.released));
    }),
  ),
);

it.effect("hands a renewed sign-in to the account's running sessions as it arrives", () =>
  withRenewal({ credentialChanged: false, renewer: "Local" }, (harness) =>
    Effect.gen(function* () {
      yield* RenewalResume.RenewalResume;
      yield* TestClock.adjust("1 second");
      assert.deepEqual(harness.renewed, []);
      yield* SubscriptionRef.set(harness.accounts, [{ ...account, label: "Renamed" }]);
      yield* SubscriptionRef.set(harness.accounts, [{ ...account, credentialGeneration: 4 }]);
      yield* TestClock.adjust("1 second");
      assert.deepEqual(harness.renewed, [accountInstanceId(ACCOUNT)]);
    }),
  ),
);

it.effect("keeps an auth failure on an unchanged sign-in a failure", () =>
  withRenewal({ credentialChanged: false, renewer: "Local" }, (harness) =>
    Effect.gen(function* () {
      yield* harness.ingest(run);
      assert.deepEqual(terminalStatuses(harness.ingested), ["failed"]);
      assert.deepEqual(harness.queued, []);
    }),
  ),
);

it.effect("resumes a run chain once: its continuation failing the same way is a failure", () =>
  withRenewal({ credentialChanged: true, renewer: "Local" }, (harness) =>
    Effect.gen(function* () {
      yield* harness.ingest({
        ...run,
        id: RunId.make("run:renewal-continuation"),
        restartContinuationOfRunId: run.id,
      });
      assert.deepEqual(terminalStatuses(harness.ingested), ["failed"]);
      assert.deepEqual(harness.queued, []);
    }),
  ),
);

it.effect("resumes a continuation only when its process ignored the renewed sign-in", () =>
  withRenewal(
    { credentialChanged: false, ignored: Effect.succeed(true), renewer: "Local" },
    (harness) =>
      Effect.gen(function* () {
        yield* harness.ingest({ ...run, restartContinuationOfRunId: run.id });
        assert.deepEqual(terminalStatuses(harness.ingested), ["cancelled"]);
        assert.lengthOf(harness.queued, 1);
        assert.equal(yield* Deferred.await(harness.released), "credential_changed");
      }),
  ),
);

it.effect("waits for another machine's renewal until its token arrives", () =>
  withRenewal(
    { credentialChanged: false, renewer: "Peer", holderExpiresAt: 3_600_000 },
    (harness) =>
      Effect.gen(function* () {
        const waiting = yield* Effect.forkChild(harness.ingest(run));
        yield* TestClock.adjust("1 minute");
        assert.deepEqual(harness.ingested, []);
        yield* SubscriptionRef.set(harness.accounts, [{ ...account, credentialGeneration: 4 }]);
        yield* Fiber.join(waiting);
        assert.deepEqual(terminalStatuses(harness.ingested), ["cancelled"]);
        assert.lengthOf(harness.queued, 1);
      }),
  ),
);

it.effect("replaces a process that ignored its sign-in, once no newer one turned up", () =>
  withRenewal(
    {
      credentialChanged: false,
      ignored: Effect.succeed(true),
      renewer: "Peer",
      holderExpiresAt: 3_600_000,
    },
    (harness) =>
      Effect.gen(function* () {
        const waiting = yield* Effect.forkChild(harness.ingest(run));
        yield* TestClock.adjust("1 minute");
        assert.deepEqual(harness.ingested, []);
        yield* TestClock.adjust(RenewalResume.RENEWAL_WAIT);
        yield* Fiber.join(waiting);
        assert.deepEqual(terminalStatuses(harness.ingested), ["cancelled"]);
        assert.equal(yield* Deferred.await(harness.released), "credential_changed");
      }),
  ),
);

it.effect("fails the turn when another machine's renewal does not arrive in time", () =>
  withRenewal({ credentialChanged: false, renewer: "Peer" }, (harness) =>
    Effect.gen(function* () {
      const waiting = yield* Effect.forkChild(harness.ingest(run));
      yield* TestClock.adjust(RenewalResume.RENEWAL_WAIT);
      yield* Fiber.join(waiting);
      assert.deepEqual(terminalStatuses(harness.ingested), ["failed"]);
      assert.deepEqual(harness.queued, []);
    }),
  ),
);

it.effect("fails the turn at once when the holder let its own sign-in expire", () =>
  withRenewal({ credentialChanged: false, renewer: "Peer", holderExpiresAt: 0 }, (harness) =>
    Effect.gen(function* () {
      const failing = yield* Effect.forkChild(harness.ingest(run));
      yield* TestClock.adjust("1 second");
      assert.deepEqual(terminalStatuses(harness.ingested), ["failed"]);
      yield* Fiber.join(failing);
      assert.deepEqual(harness.queued, []);
    }),
  ),
);
