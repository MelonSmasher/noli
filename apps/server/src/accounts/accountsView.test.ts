import { assert, it } from "@effect/vitest";
import {
  AccountId,
  type AccountRecord,
  type AccountsView,
  type FleetPeerStatus,
  type FleetSyncStatus,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

import type { FleetSecretChange } from "../fleet/FleetSecretSync.ts";
import { accountsViewChanges, renewerSharing } from "./accountsView.ts";

const LOCAL = AccountId.make("00000000-0000-4000-8000-000000000001");
const LEASED = AccountId.make("00000000-0000-4000-8000-000000000002");
const UNKNOWN_HOLDER = AccountId.make("00000000-0000-4000-8000-000000000003");

const account = (id: AccountId): AccountRecord => ({
  id,
  kind: "github",
  label: "octo",
  identity: { host: "github.com", login: "octo" },
  state: "ready",
  scope: "fleet",
  enabled: true,
  order: 0,
  weight: 1,
  credentialGeneration: 1,
});

const peer = (author: string, name: string, lastExchangeMs: number): FleetPeerStatus => ({
  transport: `server.${author}`,
  direction: "server",
  name,
  author,
  problem: null,
  lastExchangeMs,
});

const status = (...peers: ReadonlyArray<FleetPeerStatus>): FleetSyncStatus => ({
  group: "fleet.test",
  recovering: false,
  peers,
});

it.effect("names the machine that renews each sign-in, and skips fleet exchanges", () =>
  Effect.gen(function* () {
    const views = yield* accountsViewChanges({
      accounts: Stream.make([account(LOCAL), account(LEASED), account(UNKNOWN_HOLDER)]),
      fleet: Stream.make(
        status(peer("author-mac", "Studio Mac", 1)),
        // Only an exchange time changed: no second list goes out.
        status(peer("author-mac", "Studio Mac", 2)),
      ).pipe(Stream.map((current) => ({ status: current, grants: undefined }))),
      secretChanges: Stream.empty,
      refreshRight: (id) =>
        Effect.succeed(
          id === LOCAL
            ? ({ _tag: "Local" } as const)
            : ({
                _tag: "Peer",
                holder: id === LEASED ? "author-mac" : "author-gone",
              } as const),
        ),
    }).pipe(Stream.runCollect);

    assert.strictEqual(views.length, 1);
    assert.deepStrictEqual(views[0]?.renewers, {
      [LOCAL]: { kind: "this_machine" },
      [LEASED]: { kind: "peer", name: "Studio Mac" },
      [UNKNOWN_HOLDER]: { kind: "peer", name: null },
    });
  }),
);

it.effect("follows a lease taken over elsewhere without waiting for an account change", () =>
  Effect.gen(function* () {
    const leaseChanges = yield* Queue.unbounded<FleetSecretChange>();
    let holder = "author-mac";
    const views = yield* Queue.unbounded<AccountsView>();
    yield* accountsViewChanges({
      accounts: Stream.concat(Stream.make([account(LEASED)]), Stream.never),
      fleet: Stream.concat(
        Stream.make(status(peer("author-mac", "Studio Mac", 1), peer("author-pc", "Desk PC", 1))),
        Stream.never,
      ).pipe(Stream.map((current) => ({ status: current, grants: undefined }))),
      secretChanges: Stream.fromQueue(leaseChanges),
      refreshRight: () => Effect.sync(() => ({ _tag: "Peer", holder }) as const),
    }).pipe(
      Stream.runForEach((view) => Queue.offer(views, view)),
      Effect.forkScoped,
    );

    assert.deepStrictEqual((yield* Queue.take(views)).renewers, {
      [LEASED]: { kind: "peer", name: "Studio Mac" },
    });
    holder = "author-pc";
    yield* Queue.offer(leaseChanges, { _tag: "LeaseChanged", accountId: LEASED });
    assert.deepStrictEqual((yield* Queue.take(views)).renewers, {
      [LEASED]: { kind: "peer", name: "Desk PC" },
    });
  }).pipe(Effect.scoped),
);

it("says why a renewer's sign-ins don't arrive only when this machine knows", () => {
  const reaching = (offers?: FleetPeerStatus["offers"]): FleetPeerStatus => ({
    ...peer("author-mac", "Studio Mac", 1),
    ...(offers === undefined ? {} : { offers }),
  });
  const shares = () => true;
  assert.strictEqual(
    renewerSharing("author-mac", [reaching()], () => false),
    "off_here",
  );
  assert.strictEqual(
    renewerSharing("author-mac", [reaching(["fleet.policy"])], shares),
    "off_there",
  );
  assert.isUndefined(
    renewerSharing("author-mac", [reaching(["fleet.policy", "fleet.secrets"])], shares),
  );
  // Before any exchange, or for a holder reached only through another machine: no diagnosis.
  assert.isUndefined(renewerSharing("author-mac", [reaching()], shares));
  assert.isUndefined(renewerSharing("author-relayed", [reaching(["fleet.policy"])], shares));
});
