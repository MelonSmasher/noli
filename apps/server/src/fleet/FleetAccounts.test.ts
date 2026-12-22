import { assert, it } from "@effect/vitest";
import {
  AccountId,
  FLEET_ACCOUNTS_DOMAIN,
  type FleetAccountFields,
  type FleetEnvelope,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import type * as Scope from "effect/Scope";

import * as FleetAccounts from "./FleetAccounts.ts";
import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetPolicy from "./FleetPolicy.ts";

const GROUP = "fleet-test";
const seedOf = (byte: number) => new Uint8Array(32).fill(byte);
const WORK = AccountId.make("6f1d3c2b-8a4e-4f5d-9c7b-0e1a2b3c4d5e");
const fields = (overrides: Partial<FleetAccountFields> = {}): FleetAccountFields => ({
  kind: "codex",
  label: "Work",
  identity: { email: "work@example.com" },
  enabled: true,
  order: 0,
  weight: 1,
  ...overrides,
});

const layerBase = (seed: Uint8Array) =>
  FleetJournal.layer.pipe(
    Layer.provideMerge(FleetDatabase.layerMemory),
    Layer.provideMerge(FleetIdentity.layerFromSeed(seed)),
  );
// Fresh on every build, as after a restart over the same database.
const layerAccounts = Layer.fresh(
  FleetAccounts.layer.pipe(Layer.provideMerge(Layer.fresh(FleetPolicy.layer))),
);

interface Machine {
  readonly transport: string;
  readonly accounts: FleetAccounts.FleetAccounts["Service"];
  readonly policy: FleetPolicy.FleetPolicy["Service"];
  readonly journal: FleetJournal.FleetJournal["Service"];
  readonly identity: FleetIdentity.FleetIdentity["Service"];
  readonly reopen: Effect.Effect<FleetAccounts.FleetAccounts["Service"], never, Scope.Scope>;
}

const start = (transport: string, seed: Uint8Array) =>
  Effect.gen(function* () {
    const base = yield* Layer.build(layerBase(seed));
    const open = Layer.build(layerAccounts).pipe(Effect.provide(base));
    const accountsIn = (context: Context.Context<FleetAccounts.FleetAccounts>) =>
      Context.get(context, FleetAccounts.FleetAccounts);
    const context = yield* open;
    const machine: Machine = {
      transport,
      accounts: accountsIn(context),
      policy: Context.get(context, FleetPolicy.FleetPolicy),
      journal: Context.get(base, FleetJournal.FleetJournal),
      identity: Context.get(base, FleetIdentity.FleetIdentity),
      reopen: open.pipe(Effect.map(accountsIn), Effect.orDie),
    };
    return machine;
  });

const join = (machine: Machine, peers: ReadonlyArray<Machine>) =>
  machine.policy.join({
    group: GROUP,
    members: new Map(
      peers.map((peer) => [
        peer.transport,
        FleetJournal.fleetMember(peer.transport, peer.identity.publicKey.bytes)!,
      ]),
    ),
  });

const grant = (machine: Machine, peer: Machine) =>
  Effect.gen(function* () {
    yield* machine.journal.setGrant({
      authority: yield* machine.policy.authority,
      peer: peer.transport,
      domain: FLEET_ACCOUNTS_DOMAIN,
      granted: true,
    });
  });

const send = (from: Machine, to: Machine) =>
  Effect.gen(function* () {
    const envelope: FleetEnvelope = yield* from.journal.page({
      authority: yield* from.policy.authority,
      peer: to.transport,
      known: yield* from.journal.peerFrontier(to.transport),
      accepted: yield* from.journal.peerAuthors(to.transport),
    });
    yield* to.journal.receive({
      authority: yield* to.policy.authority,
      peer: from.transport,
      envelope,
    });
    yield* to.accounts.applyReceived;
  });

const sync = (a: Machine, b: Machine) =>
  Effect.gen(function* () {
    for (let round = 0; round < 3; round += 1) {
      yield* send(a, b);
      yield* send(b, a);
    }
  });

const pair = Effect.gen(function* () {
  const a = yield* start("mesh-a", seedOf(1));
  const b = yield* start("mesh-b", seedOf(2));
  yield* join(a, [b]);
  yield* join(b, [a]);
  // A newly paired journal signs nothing until it has heard from its peer.
  yield* sync(a, b);
  return { a, b };
});

const pairShared = Effect.gen(function* () {
  const { a, b } = yield* pair;
  yield* grant(a, b);
  yield* grant(b, a);
  return { a, b };
});

const shared = (machine: Machine, id = WORK) =>
  machine.accounts.snapshot.pipe(Effect.map((snapshot) => snapshot.get(id)));

it.effect("shares an account only once the receiving machine grants fleet.accounts", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pair;
      yield* a.accounts.publish(WORK, fields());
      yield* grant(a, b);
      yield* sync(a, b);
      assert.isUndefined(yield* shared(b));

      yield* grant(b, a);
      yield* sync(a, b);
      const received = yield* shared(b);
      assert.deepEqual(received?.fields, fields());
      assert.strictEqual(received?.origin, a.identity.author);
    }),
  ),
);

it.effect("propagates a rename, and a later edit never revives a removed account", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pairShared;
      yield* a.accounts.publish(WORK, fields());
      yield* sync(a, b);
      yield* b.accounts.publish(WORK, fields({ label: "Renamed" }));
      yield* sync(a, b);
      assert.strictEqual((yield* shared(a))?.fields?.label, "Renamed");

      yield* a.accounts.withdraw(WORK, false);
      yield* sync(a, b);
      assert.isTrue((yield* shared(b))?.tombstone);
      yield* b.accounts.publish(WORK, fields({ label: "Back" }));
      yield* sync(a, b);
      for (const machine of [a, b]) {
        const entry = yield* shared(machine);
        assert.isTrue(entry?.tombstone);
        assert.isUndefined(entry?.fields);
      }
    }),
  ),
);

it.effect("keeps a withdrawn account on its author only, until that author shares it again", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pairShared;
      yield* a.accounts.publish(WORK, fields());
      yield* sync(a, b);
      yield* a.accounts.withdraw(WORK, true);
      yield* sync(a, b);
      for (const machine of [a, b]) {
        assert.strictEqual((yield* shared(machine))?.withdrawnBy, a.identity.author);
      }
      // Another machine cannot share what the author kept to itself.
      yield* b.accounts.publish(WORK, fields({ label: "Taken" }));
      yield* sync(a, b);
      assert.strictEqual((yield* shared(b))?.withdrawnBy, a.identity.author);

      yield* a.accounts.publish(WORK, fields({ label: "Shared again" }));
      yield* sync(a, b);
      const back = yield* shared(b);
      assert.isUndefined(back?.withdrawnBy);
      assert.strictEqual(back?.fields?.label, "Shared again");
    }),
  ),
);

it.effect("resolves concurrent edits the same way on both machines", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pairShared;
      yield* a.accounts.publish(WORK, fields());
      yield* sync(a, b);
      yield* a.accounts.publish(WORK, fields({ label: "From A" }));
      yield* b.accounts.publish(WORK, fields({ label: "From B" }));
      yield* sync(a, b);
      const greatest = a.identity.author > b.identity.author ? "From A" : "From B";
      for (const machine of [a, b]) {
        assert.strictEqual((yield* shared(machine))?.fields?.label, greatest);
      }
      // A concurrent withdrawal wins over an edit.
      yield* a.accounts.withdraw(WORK, true);
      yield* b.accounts.publish(WORK, fields({ label: "Late" }));
      yield* sync(a, b);
      for (const machine of [a, b]) {
        assert.strictEqual((yield* shared(machine))?.withdrawnBy, a.identity.author);
      }
    }),
  ),
);

it.effect("republishes accounts shared before pairing, and the snapshot survives a reopen", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const a = yield* start("mesh-a", seedOf(1));
      const b = yield* start("mesh-b", seedOf(2));
      yield* a.accounts.publish(WORK, fields());
      yield* join(a, [b]);
      yield* join(b, [a]);
      yield* grant(a, b);
      yield* grant(b, a);
      yield* sync(a, b);
      assert.deepEqual((yield* shared(b))?.fields, fields());

      const reopened = yield* b.reopen;
      assert.deepEqual((yield* reopened.snapshot).get(WORK)?.fields, fields());
    }),
  ),
);

it.effect("leaves context windows out until every member reads them, then keeps them", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pairShared;
      const endpoint = {
        api: "openaiCompatible" as const,
        baseUrl: "https://models.example.com/v1",
        models: ["big-model"],
      };
      const windowed = { ...endpoint, contextWindows: { "big-model": 524_288 } };
      const endpointFields = fields({ kind: "opencode-api-key", endpoint: windowed });
      const written = a.journal.frontiers.pipe(
        Effect.map((frontiers) => frontiers[FLEET_ACCOUNTS_DOMAIN]?.[a.identity.author]),
      );

      yield* a.policy.advertise(b.transport, ["accounts.endpoint"]);
      yield* a.accounts.publish(WORK, endpointFields);
      yield* sync(a, b);
      assert.deepStrictEqual((yield* shared(b))?.fields?.endpoint, endpoint);
      const before = yield* written;
      yield* a.accounts.publish(WORK, endpointFields);
      assert.strictEqual(yield* written, before);

      yield* a.policy.advertise(b.transport, ["accounts.endpoint", "accounts.endpoint.windows"]);
      yield* a.accounts.publish(WORK, endpointFields);
      yield* sync(a, b);
      assert.deepStrictEqual((yield* shared(b))?.fields?.endpoint, windowed);

      // An older member cannot be reached by leaving them out again; everyone else would lose them.
      yield* a.policy.advertise(b.transport, ["accounts.endpoint"]);
      yield* a.accounts.publish(WORK, { ...endpointFields, label: "Renamed" });
      assert.deepStrictEqual((yield* shared(a))?.fields?.endpoint, windowed);
    }),
  ),
);
