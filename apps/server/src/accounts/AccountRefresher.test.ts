import { assert, it } from "@effect/vitest";
import {
  AccountId,
  type AccountRecord,
  DEFAULT_SERVER_SETTINGS,
  accountInstanceId,
} from "@noli/contracts";
import * as ProviderHost from "@noli/provider-core/server/ProviderHost";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as TestClock from "effect/testing/TestClock";

import * as AccountRefresher from "./AccountRefresher.ts";
import { layerSoloFleet } from "./AccountRefresher.testkit.ts";
import * as AccountStore from "./AccountStore.ts";
import { AccountRefreshError, type HarnessRefresh } from "./harnessRefresh.ts";

const ACCOUNT = AccountId.make("00000000-0000-4000-8000-0000000000c1");
const HOUR = 3_600_000;

const account: AccountRecord = {
  id: ACCOUNT,
  kind: "claude",
  label: "Claude",
  identity: {},
  state: "ready",
  scope: "this_machine",
  enabled: true,
  order: 0,
  weight: 1,
  credentialGeneration: 1,
};

/** A fake harness record: the token, when it expires, and whether it carries a refresh token. */
const record = (token: string, expiresAt: number, refreshable = true) =>
  new TextEncoder().encode(JSON.stringify({ token, expiresAt, refreshable }));
const readRecord = (bytes: Uint8Array) =>
  JSON.parse(new TextDecoder().decode(bytes)) as {
    token: string;
    expiresAt: number;
    refreshable: boolean;
  };

const makeWorld = Effect.fn("AccountRefresher.test.makeWorld")(function* (options: {
  readonly initial: Uint8Array;
  readonly refresh: HarnessRefresh["refresh"];
  /** Only ready accounts are followed on a schedule; the others are refreshed on request here. */
  readonly scheduled?: boolean;
}) {
  const vault = new Map<string, Uint8Array>([
    [`claude:${accountInstanceId(ACCOUNT)}`, options.initial],
  ]);
  // Writes through the host's generation-bumping path are what sessions follow.
  const writes: Array<Uint8Array> = [];
  const written = yield* Deferred.make<void>();
  const reports: Array<AccountStore.AccountSignInReport> = [];
  const accounts = yield* SubscriptionRef.make<ReadonlyArray<AccountRecord>>([
    options.scheduled ? account : { ...account, state: "needs_sign_in" },
  ]);
  const layerHost = Layer.succeed(
    ProviderHost.ProviderHost,
    ProviderHost.ProviderHost.of({
      compatibility: () => Effect.undefined,
      paths: {
        cwd: "/",
        baseDir: "/noli",
        stateDir: "/noli/userdata",
        providerStatusCacheDir: "/noli/caches",
        attachmentsDir: "/noli/userdata/attachments",
      },
      settings: {
        get: Effect.succeed(DEFAULT_SERVER_SETTINGS),
        withSnapshot: (use) => use(DEFAULT_SERVER_SETTINGS),
        changes: Stream.empty,
        subscribe: Effect.succeed(Stream.empty),
      },
      shouldRunBackgroundWork: () => Effect.succeed(true),
      resolveAttachmentPath: () => null,
      credentials: (namespace, bindingId) => {
        const key = `${namespace}:${bindingId}`;
        return Effect.succeed({
          binding: { owner: "noli" as const, key },
          get: Effect.sync(() => Option.fromUndefinedOr(vault.get(key))),
          set: (bytes: Uint8Array) =>
            Effect.sync(() => {
              vault.set(key, bytes);
              writes.push(bytes);
            }).pipe(Effect.andThen(Deferred.succeed(written, undefined))),
          remove: Effect.sync(() => void vault.delete(key)),
        });
      },
    }),
  );
  const layerAccounts = Layer.succeed(
    AccountStore.AccountStore,
    AccountStore.AccountStore.of({
      list: SubscriptionRef.get(accounts),
      changes: SubscriptionRef.changes(accounts),
      add: () => Effect.die("unused"),
      update: () => Effect.die("unused"),
      remove: () => Effect.die("unused"),
      reportSignIn: (_id, report) => Effect.sync(() => void reports.push(report)),
      noteCredentialReplaced: () => Effect.void,
      apiKey: () => Effect.die("unused"),
    }),
  );
  const harness: HarnessRefresh = {
    kind: "claude",
    namespace: "claude",
    margin: Duration.minutes(60),
    expiresAt: (bytes) => {
      const parsed = readRecord(bytes);
      return parsed.refreshable ? parsed.expiresAt : null;
    },
    refresh: options.refresh,
  };
  const layer = AccountRefresher.layerWith([harness]).pipe(
    Layer.provide(Layer.mergeAll(layerHost, layerAccounts, layerSoloFleet)),
  );
  return { layer, writes, written, reports, vault: () => vault };
});

const rotate: HarnessRefresh["refresh"] = ({ credential }) =>
  Effect.succeed(record(`${readRecord(credential).token}-renewed`, 10 * HOUR));

it.effect("rotates a record near expiry and writes it through the generation path", () =>
  Effect.gen(function* () {
    const world = yield* makeWorld({ initial: record("access-1", HOUR / 2), refresh: rotate });
    const outcome = yield* AccountRefresher.AccountRefresher.pipe(
      Effect.flatMap((refresher) => refresher.refreshIfDue(ACCOUNT)),
      Effect.provide(world.layer),
    );
    assert.strictEqual(outcome, "rotated");
    assert.strictEqual(world.writes.length, 1);
    assert.strictEqual(readRecord(world.writes[0]!).token, "access-1-renewed");
  }),
);

it.effect("waits until the margin before expiry, then renews on its own", () =>
  Effect.gen(function* () {
    const world = yield* makeWorld({
      initial: record("access-1", 3 * HOUR),
      refresh: rotate,
      scheduled: true,
    });
    yield* Effect.gen(function* () {
      const refresher = yield* AccountRefresher.AccountRefresher;
      assert.strictEqual(yield* refresher.refreshIfDue(ACCOUNT), "not_due");
      assert.strictEqual(world.writes.length, 0);
      // Due one hour before expiry: two hours from now.
      yield* TestClock.adjust(Duration.hours(2));
      yield* Deferred.await(world.written);
      assert.strictEqual(readRecord(world.writes[0]!).token, "access-1-renewed");
    }).pipe(Effect.provide(world.layer));
  }),
);

it.effect("marks the account for sign-in when the refresh token is refused, once", () =>
  Effect.gen(function* () {
    let attempts = 0;
    const world = yield* makeWorld({
      initial: record("access-1", HOUR / 2),
      refresh: () =>
        Effect.suspend(() => {
          attempts++;
          return Effect.fail(
            new AccountRefreshError({
              reason: "rejected",
              detail: "Sign in again.",
            }),
          );
        }),
    });
    yield* Effect.gen(function* () {
      const refresher = yield* AccountRefresher.AccountRefresher;
      const refused = yield* Effect.flip(refresher.refreshIfDue(ACCOUNT));
      assert.strictEqual(refused.reason, "rejected");
      assert.deepInclude(world.reports, { status: "unauthenticated", detail: "Sign in again." });
      // The same record is not tried again; only a new sign-in brings it back.
      assert.strictEqual(yield* refresher.refreshIfDue(ACCOUNT), "no_credential");
      assert.strictEqual(attempts, 1);
      assert.strictEqual(world.writes.length, 0);
    }).pipe(Effect.provide(world.layer));
  }),
);

it.effect("leaves an access-only record alone", () =>
  Effect.gen(function* () {
    const world = yield* makeWorld({
      initial: record("access-1", HOUR / 2, false),
      refresh: () => Effect.die("an access-only record is never refreshed"),
    });
    const outcome = yield* AccountRefresher.AccountRefresher.pipe(
      Effect.flatMap((refresher) => refresher.refreshIfDue(ACCOUNT)),
      Effect.provide(world.layer),
    );
    assert.strictEqual(outcome, "no_credential");
    assert.strictEqual(world.writes.length, 0);
  }),
);
