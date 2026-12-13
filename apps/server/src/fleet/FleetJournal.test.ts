import { assert, it } from "@effect/vitest";
import {
  type FleetEnvelope,
  type FleetOperation,
  type FleetUnsignedOperation,
  decodeFleetEnvelope,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";

import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import { fleetPrivateKeyFromSeed, signFleetOperation } from "./fleetSignature.ts";

const GROUP = "fleet-test";
const POLICY = "fleet.policy" as const;
const seedOf = (byte: number) => new Uint8Array(32).fill(byte);
const setTo = (value: string) => ({ profile: "fleet", desired: { mode: "set", value } });

interface Machine {
  readonly transport: string;
  readonly seed: Uint8Array;
  readonly journal: FleetJournal.FleetJournal["Service"];
  readonly db: FleetDatabase.FleetDatabase["Service"];
  readonly identity: FleetIdentity.FleetIdentity["Service"];
  authority: FleetJournal.FleetAuthority;
}

const start = (transport: string, seed: Uint8Array) =>
  Effect.gen(function* () {
    const context = yield* Layer.build(
      FleetJournal.layer.pipe(
        Layer.provideMerge(FleetDatabase.layerMemory),
        Layer.provideMerge(FleetIdentity.layerFromSeed(seed)),
      ),
    );
    return yield* Effect.gen(function* () {
      const machine: Machine = {
        transport,
        seed,
        journal: yield* FleetJournal.FleetJournal,
        db: yield* FleetDatabase.FleetDatabase,
        identity: yield* FleetIdentity.FleetIdentity,
        authority: { group: GROUP, members: new Map() },
      };
      return machine;
    }).pipe(Effect.provide(context));
  });

const link = (machine: Machine, peers: ReadonlyArray<Machine>) => {
  machine.authority = {
    group: GROUP,
    members: new Map(
      peers.map((peer) => [
        peer.transport,
        FleetJournal.fleetMember(peer.transport, peer.identity.publicKey.bytes)!,
      ]),
    ),
  };
};

const pageFor = (from: Machine, to: Machine) =>
  Effect.gen(function* () {
    return yield* from.journal.page({
      authority: from.authority,
      peer: to.transport,
      known: yield* from.journal.peerFrontier(to.transport),
      accepted: yield* from.journal.peerAuthors(to.transport),
    });
  });

const wire = (envelope: FleetEnvelope): FleetEnvelope => {
  const decoded = decodeFleetEnvelope(JSON.parse(JSON.stringify(envelope)));
  assert.isTrue(Exit.isSuccess(decoded));
  return Exit.isSuccess(decoded) ? decoded.value : envelope;
};

const send = (from: Machine, to: Machine) =>
  Effect.gen(function* () {
    const envelope = wire(yield* pageFor(from, to));
    yield* to.journal.receive({ authority: to.authority, peer: from.transport, envelope });
    return envelope;
  });

// Two round trips: the first offers grants and receipts, the second carries operations.
const sync = (a: Machine, b: Machine) =>
  Effect.gen(function* () {
    for (let round = 0; round < 2; round += 1) {
      yield* send(a, b);
      yield* send(b, a);
    }
  });

const pair = Effect.gen(function* () {
  const a = yield* start("mesh-a", seedOf(1));
  const b = yield* start("mesh-b", seedOf(2));
  link(a, [b]);
  link(b, [a]);
  yield* sync(a, b);
  return { a, b };
});

const append = (machine: Machine, key: string, payload: FleetUnsignedOperation["payload"]) =>
  machine.journal.append({ authority: machine.authority, domain: POLICY, key, payload });

const storedOps = (machine: Machine) =>
  machine.db.sql<{ readonly author: string; readonly seq: number; readonly payload_json: string }>`
    SELECT author, seq, payload_json FROM ops ORDER BY author, seq
  `;

it.effect("refuses an equivocating envelope whole", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pair;
      const original = yield* append(a, "/branchNamePrefix", setTo("one"));
      yield* send(a, b);
      const receipt = yield* b.journal.peerFrontier(a.transport);
      const forged: FleetUnsignedOperation = {
        id: original.id,
        group: original.group,
        domain: original.domain,
        key: original.key,
        payload: setTo("two"),
        context: original.context,
      };
      const signed = yield* signFleetOperation(fleetPrivateKeyFromSeed(a.seed), forged);
      const envelope: FleetEnvelope = {
        protocol: 1,
        group: GROUP,
        sender: a.identity.author,
        frontier: { [POLICY]: {} },
        authors: { [POLICY]: [a.identity.author] },
        operations: [signed],
        more: false,
      };
      const error = yield* Effect.flip(
        b.journal.receive({ authority: b.authority, peer: a.transport, envelope }),
      );
      assert.strictEqual(error._tag, "FleetEquivocationError");
      const ops = yield* storedOps(b);
      assert.deepEqual(
        ops.map((row) => JSON.parse(row.payload_json)),
        [setTo("one")],
      );
      assert.deepEqual(yield* b.journal.peerFrontier(a.transport), receipt);
    }),
  ),
);

it.effect("keeps an unauthorised author's operations apart", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pair;
      const c = yield* start("mesh-c", seedOf(3));
      const foreign = yield* append(c, "/branchNamePrefix", setTo("from-c"));
      const envelope: FleetEnvelope = {
        protocol: 1,
        group: GROUP,
        sender: a.identity.author,
        frontier: { [POLICY]: {} },
        authors: { [POLICY]: [a.identity.author] },
        operations: [foreign],
        more: false,
      };
      const inserted = yield* b.journal.receive({
        authority: b.authority,
        peer: a.transport,
        envelope,
      });
      assert.strictEqual(inserted, 0);
      assert.deepEqual(yield* storedOps(b), []);
      assert.isUndefined((yield* b.journal.frontiers)[POLICY]?.[c.identity.author]);
      const rejected = yield* b.db.sql<{ readonly author: string; readonly seq: number }>`
        SELECT author, seq FROM rejected
      `;
      assert.deepEqual(rejected, [{ author: c.identity.author, seq: 1 }]);
    }),
  ),
);

it.effect("applies a machine's own profile and refuses one written for another machine", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pair;
      const forB = { profile: `machine:${b.identity.author}`, desired: { mode: "default" } };
      const refusedLocally = yield* Effect.flip(append(a, "/branchNamePrefix", forB));
      assert.strictEqual(refusedLocally._tag, "FleetInvalidOperationError");

      const own = yield* append(a, "/branchNamePrefix", {
        profile: `machine:${a.identity.author}`,
        desired: { mode: "default" },
      });
      const forged = yield* signFleetOperation(fleetPrivateKeyFromSeed(a.seed), {
        id: own.id,
        group: own.group,
        domain: own.domain,
        key: own.key,
        payload: forB,
        context: own.context,
      });
      const envelope: FleetEnvelope = {
        protocol: 1,
        group: GROUP,
        sender: a.identity.author,
        frontier: { [POLICY]: {} },
        authors: { [POLICY]: [a.identity.author] },
        operations: [forged],
        more: false,
      };
      const error = yield* Effect.flip(
        b.journal.receive({ authority: b.authority, peer: a.transport, envelope }),
      );
      assert.strictEqual(error._tag, "FleetInvalidOperationError");
      assert.deepEqual(yield* storedOps(b), []);

      yield* send(a, b);
      assert.deepEqual(
        (yield* storedOps(b)).map((row) => JSON.parse(row.payload_json).profile),
        [`machine:${a.identity.author}`],
      );
    }),
  ),
);

it.effect("refuses a gap in an author's chain", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pair;
      yield* append(a, "/branchNamePrefix", setTo("one"));
      yield* append(a, "/branchNamePrefix", setTo("two"));
      const full = yield* a.journal.page({
        authority: a.authority,
        peer: b.transport,
        known: { [POLICY]: {} },
        accepted: { [POLICY]: [a.identity.author] },
      });
      assert.strictEqual(full.operations.length, 2);
      const envelope: FleetEnvelope = { ...full, operations: full.operations.slice(1) };
      const error = yield* Effect.flip(
        b.journal.receive({ authority: b.authority, peer: a.transport, envelope }),
      );
      assert.strictEqual(error._tag, "FleetMissingContextError");
      assert.deepEqual(yield* storedOps(b), []);
    }),
  ),
);

it.effect("commits a projection and its receipt together or not at all", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pair;
      const op = yield* append(a, "/branchNamePrefix", setTo("one"));
      yield* send(a, b);
      const failing = () => Effect.fail("projection failed" as const);
      const error = yield* Effect.flip(
        b.journal.apply({ authority: b.authority, id: op.id, project: failing }),
      );
      assert.strictEqual(error, "projection failed");
      assert.deepEqual(
        yield* b.journal.ready({ authority: b.authority, domain: POLICY, limit: 10 }),
        [op.id],
      );
      assert.deepEqual(yield* b.journal.policyCandidates("fleet", "/branchNamePrefix"), []);

      const seen: Array<FleetOperation> = [];
      const applied = yield* b.journal.applyReady({
        authority: b.authority,
        domain: POLICY,
        limit: 10,
        project: (applying) => Effect.sync(() => void seen.push(applying)),
      });
      assert.strictEqual(applied, 1);
      assert.deepEqual(seen, [op]);
      assert.deepEqual(
        yield* b.journal.ready({ authority: b.authority, domain: POLICY, limit: 10 }),
        [],
      );
      assert.deepEqual(yield* b.journal.policyCandidates("fleet", "/branchNamePrefix"), [op]);

      // A local append whose projection fails leaves no signed operation behind.
      yield* Effect.flip(
        a.journal.append({
          authority: a.authority,
          domain: POLICY,
          key: "/branchNamePrefix",
          payload: setTo("two"),
          project: failing,
        }),
      );
      assert.deepEqual((yield* a.journal.frontiers)[POLICY], { [a.identity.author]: 1 });
    }),
  ),
);

it.effect(
  "pages at most 256 operations or 1 MiB per domain, and an idle exchange writes nothing",
  () =>
    Effect.scoped(
      Effect.gen(function* () {
        const { a, b } = yield* pair;
        for (let index = 0; index < 300; index += 1) {
          yield* append(a, "/branchNamePrefix", setTo(`v${index}`));
        }
        const first = yield* send(a, b);
        assert.strictEqual(first.operations.length, 256);
        assert.isTrue(first.more);
        yield* send(b, a);
        const second = yield* send(a, b);
        assert.strictEqual(second.operations.length, 44);
        assert.isFalse(second.more);
        yield* send(b, a);

        const large = "x".repeat(300 * 1024);
        for (let index = 0; index < 4; index += 1) {
          yield* append(a, "/branchNameInstructions", setTo(`${large}${index}`));
        }
        const big = yield* send(a, b);
        assert.strictEqual(big.operations.length, 3);
        assert.isTrue(big.more);
        yield* send(b, a);
        assert.strictEqual((yield* send(a, b)).operations.length, 1);
        yield* send(b, a);

        const idle = wire(yield* pageFor(a, b));
        assert.deepEqual(idle.operations, []);
        assert.isFalse(
          yield* b.journal.receiveNeeded({
            authority: b.authority,
            peer: a.transport,
            envelope: idle,
          }),
        );
      }),
    ),
);

it.effect("a machine that lost its journal signs nothing until peers echo its history", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pair;
      const first = yield* append(a, "/branchNamePrefix", setTo("one"));
      yield* sync(a, b);

      const restored = yield* start(a.transport, a.seed);
      link(restored, [b]);
      assert.isTrue(yield* restored.journal.signingPaused(restored.authority));
      const refused = yield* Effect.flip(append(restored, "/branchNamePrefix", setTo("two")));
      assert.strictEqual(refused._tag, "FleetRecoveringError");

      yield* sync(restored, b);
      assert.isFalse(yield* restored.journal.signingPaused(restored.authority));
      assert.strictEqual(
        yield* restored.journal.applyReady({
          authority: restored.authority,
          domain: POLICY,
          limit: 10,
        }),
        1,
      );
      const next = yield* append(restored, "/branchNamePrefix", setTo("two"));
      assert.deepEqual(next.id, { author: a.identity.author, seq: 2 });
      assert.strictEqual(next.context[a.identity.author], first.id.seq);
    }),
  ),
);

it.effect("keeps a policy conflict visible with both candidates until one is chosen", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { a, b } = yield* pair;
      const fromA = yield* append(a, "/branchNamePrefix", setTo("alpha"));
      const fromB = yield* append(b, "/branchNamePrefix", setTo("beta"));
      yield* sync(a, b);
      for (const machine of [a, b]) {
        yield* machine.journal.applyReady({
          authority: machine.authority,
          domain: POLICY,
          limit: 10,
        });
        const conflicts = yield* machine.journal.policyConflicts;
        assert.strictEqual(conflicts.length, 1);
        assert.strictEqual(conflicts[0]?.profile, "fleet");
        assert.strictEqual(conflicts[0]?.field, "/branchNamePrefix");
        assert.sameDeepMembers([...(conflicts[0]?.candidates ?? [])], [fromA, fromB]);
      }

      const chosen = yield* append(a, "/branchNamePrefix", setTo("alpha"));
      yield* sync(a, b);
      yield* b.journal.applyReady({ authority: b.authority, domain: POLICY, limit: 10 });
      for (const machine of [a, b]) {
        assert.deepEqual(yield* machine.journal.policyConflicts, []);
        assert.deepEqual(yield* machine.journal.policyCandidates("fleet", "/branchNamePrefix"), [
          chosen,
        ]);
      }
    }),
  ),
);
