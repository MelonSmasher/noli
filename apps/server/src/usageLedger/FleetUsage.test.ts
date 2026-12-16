import { assert, it } from "@effect/vitest";
import {
  FLEET_GATED_CAPABILITIES,
  FLEET_USAGE_DOMAIN,
  type FleetEnvelope,
  type FleetUsageOverview,
  decodeFleetUsageValue,
  fleetUsageKey,
} from "@noli/contracts";
import * as Digest from "effect/crypto/Digest";
import * as Exit from "effect/Exit";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as SqlClient from "effect/sql/SqlClient";
import * as TestClock from "effect/testing/TestClock";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as FleetIdentity from "../fleet/FleetIdentity.ts";
import * as FleetJournal from "../fleet/FleetJournal.ts";
import * as FleetPolicy from "../fleet/FleetPolicy.ts";
import RequeueOverlongUsage from "../fleet/Migrations/014_RequeueOverlongUsage.ts";
import * as FleetSync from "../fleet/FleetSync.ts";
import * as Prices from "../routing/prices.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as FleetUsage from "./FleetUsage.ts";
import * as LedgerUsage from "./LedgerUsage.ts";
import * as UsageLedger from "./UsageLedger.ts";

const GROUP = "fleet-test";
const DAY_MS = 24 * 60 * 60 * 1000;
const NOW_MS = 400 * DAY_MS;
const seedOf = (byte: number) => new Uint8Array(32).fill(byte);

const layerBase = (seed: Uint8Array) =>
  FleetJournal.layer.pipe(
    Layer.provideMerge(FleetDatabase.layerMemory),
    Layer.provideMerge(FleetIdentity.layerFromSeed(seed)),
    Layer.provideMerge(
      Layer.succeed(
        Prices.Prices,
        Prices.Prices.of({
          recordedPriceAt: () => Effect.die("unused"),
          priceAt: () => Effect.die("unused"),
          setUserPrice: () => Effect.die("unused"),
          status: Effect.die("unused"),
        }),
      ),
    ),
  );
// Fresh on every build, as after a restart over the same database.
const layerUsage = Layer.fresh(
  FleetUsage.layer.pipe(
    Layer.provideMerge(Layer.fresh(FleetPolicy.layer)),
    Layer.provide(Digest.layerWebCrypto),
  ),
);

type Base = Context.Context<
  | FleetJournal.FleetJournal
  | FleetDatabase.FleetDatabase
  | FleetIdentity.FleetIdentity
  | Prices.Prices
>;

interface Machine {
  readonly transport: string;
  readonly base: Base;
  readonly journal: FleetJournal.FleetJournal["Service"];
  readonly identity: FleetIdentity.FleetIdentity["Service"];
  readonly policy: FleetPolicy.FleetPolicy["Service"];
  readonly usage: FleetUsage.FleetUsage["Service"];
}

const open = (transport: string, base: Base) =>
  Layer.build(layerUsage).pipe(
    Effect.provide(base),
    Effect.map((context): Machine => ({
      transport,
      base,
      journal: Context.get(base, FleetJournal.FleetJournal),
      identity: Context.get(base, FleetIdentity.FleetIdentity),
      policy: Context.get(context, FleetPolicy.FleetPolicy),
      usage: Context.get(context, FleetUsage.FleetUsage),
    })),
  );

const start = (transport: string, seed: Uint8Array) =>
  Effect.gen(function* () {
    return yield* open(transport, yield* Layer.build(layerBase(seed)));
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

const setUsageGrant = (machine: Machine, peer: Machine, granted: boolean) =>
  Effect.gen(function* () {
    yield* machine.journal.setGrant({
      authority: yield* machine.policy.authority,
      peer: peer.transport,
      domain: FLEET_USAGE_DOMAIN,
      granted,
    });
  });

/** Receipt alone: what lands before a crash that comes ahead of applying. */
const receive = (from: Machine, to: Machine, gated: ReadonlySet<string> = ALL_CAPABLE) =>
  Effect.gen(function* () {
    const envelope: FleetEnvelope = FleetSync.pageFor(
      yield* from.journal.page({
        authority: yield* from.policy.authority,
        peer: to.transport,
        known: yield* from.journal.peerFrontier(to.transport),
        accepted: yield* from.journal.peerAuthors(to.transport),
      }),
      gated,
    );
    return yield* to.journal.receive({
      authority: yield* to.policy.authority,
      peer: from.transport,
      envelope,
    });
  });

const ALL_CAPABLE: ReadonlySet<string> = new Set(FLEET_GATED_CAPABILITIES);

const send = (from: Machine, to: Machine, gated?: ReadonlySet<string>) =>
  Effect.gen(function* () {
    yield* receive(from, to, gated);
    yield* to.usage.applyReceived;
  });

const sync = (a: Machine, b: Machine) =>
  Effect.gen(function* () {
    for (let round = 0; round < 3; round += 1) {
      yield* send(a, b);
      yield* send(b, a);
    }
  });

/** Paired machines that share usage with each other; a new journal signs once it heard from peers. */
const fleet = (count: number) =>
  Effect.gen(function* () {
    yield* TestClock.setTime(NOW_MS);
    const machines: Array<Machine> = [];
    for (let index = 0; index < count; index += 1) {
      machines.push(yield* start(`mesh-${index}`, seedOf(index + 1)));
    }
    for (const machine of machines) {
      const peers = machines.filter((peer) => peer !== machine);
      const { sql } = Context.get(machine.base, FleetDatabase.FleetDatabase);
      // Members are the peers this machine pinned at bootstrap.
      for (const peer of peers) {
        yield* sql`
          INSERT INTO peers (transport, public_key, pending_key, pinned_ms)
          VALUES (${peer.transport}, ${Buffer.from(peer.identity.publicKey.bytes).toString("base64")}, NULL, 0)
        `;
      }
      yield* join(machine, peers);
      for (const peer of peers) yield* setUsageGrant(machine, peer, true);
    }
    for (const a of machines) for (const b of machines) if (a !== b) yield* sync(a, b);
    return machines;
  });

const recordTurn = (
  machine: Machine,
  turnId: string,
  fields: Partial<UsageLedger.UsageLedgerRow> = {},
) =>
  Effect.gen(function* () {
    const { sql } = Context.get(machine.base, FleetDatabase.FleetDatabase);
    const finishedAtMs = fields.finished_at_ms ?? NOW_MS - 3_600_000;
    const row: UsageLedger.UsageLedgerRow = {
      turn_id: turnId,
      origin_author: machine.identity.author,
      thread_id: `thread-${turnId}`,
      run_id: `run-${turnId}`,
      project_id: "project-1",
      provider_thread_id: `provider-thread-${turnId}`,
      turn_ordinal: 1,
      account_id: "account-plan",
      driver: "claudeAgent",
      provider_instance_id: "claude-work",
      model: "claude-sonnet-5",
      models_json: JSON.stringify(["claude-sonnet-5"]),
      status: "completed",
      started_at_ms: finishedAtMs - 1_000,
      finished_at_ms: finishedAtMs,
      uncached_input_tokens: 100,
      cached_input_tokens: 10,
      cache_write_tokens: null,
      output_tokens: 50,
      reasoning_tokens: null,
      usage_status: "complete",
      reported_cost: 0.25,
      reported_currency: "USD",
      reported_session_cost: 0.25,
      cost_micros: 1_000,
      cost_partial: 0,
      price_card_id: "rc_test",
      cost_kind: "subscription_equiv",
      recorded_at_ms: finishedAtMs,
      ...fields,
    };
    yield* sql`INSERT INTO usage_ledger_turns ${sql.insert(row)}`;
  });

const overview = (machine: Machine) =>
  Effect.gen(function* () {
    const usage = yield* LedgerUsage.make;
    return yield* usage.overview({ period: "365d", groupBy: "machine", bucket: "day" }, "fleet");
  }).pipe(Effect.provide(machine.base), Effect.provide(ServerSettings.layerTest()));

const turnsByMachine = (result: FleetUsageOverview) =>
  Object.fromEntries(result.rows.map((row) => [row.key, row.turns]));

const replicatedRows = (machine: Machine) =>
  Effect.gen(function* () {
    const { sql } = Context.get(machine.base, FleetDatabase.FleetDatabase);
    return yield* sql<{ readonly origin_author: string; readonly turn_id: string }>`
      SELECT origin_author, turn_id FROM fleet_usage_rows ORDER BY origin_author, turn_id
    `;
  });

it.effect("three machines converge after one replays offline turns, each turn counted once", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b, c] = (yield* fleet(3)) as [Machine, Machine, Machine];
      yield* recordTurn(a, "turn-a", { output_tokens: 10 });
      yield* recordTurn(b, "turn-b", { output_tokens: 20, cost_kind: "api_estimate" });
      // C is offline while its turn ends; the row waits in its outbox.
      yield* recordTurn(c, "turn-c", { output_tokens: 30 });
      for (const machine of [a, b, c]) {
        assert.strictEqual(yield* machine.usage.publishPending, 1);
        assert.strictEqual(yield* machine.usage.publishPending, 0);
      }
      yield* sync(a, b);

      // C comes back: it receives A's history, then crashes before applying it.
      assert.isAbove(yield* receive(a, c), 0);
      const restarted = yield* open(c.transport, c.base);
      yield* join(restarted, [a, b]);
      assert.strictEqual(yield* receive(a, restarted), 0);
      yield* restarted.usage.applyReceived;
      yield* restarted.usage.applyReceived;
      yield* sync(restarted, b);
      yield* sync(b, a);

      const expected = {
        [a.identity.author]: 1,
        [b.identity.author]: 1,
        [c.identity.author]: 1,
      };
      for (const machine of [a, b, restarted]) {
        const result = yield* overview(machine);
        assert.deepEqual(turnsByMachine(result), expected);
        assert.strictEqual(result.totals.turns, 3);
        assert.strictEqual(result.totals.tokens.output, 60);
        // The pinned cost crosses unchanged; nothing reprices it on arrival.
        assert.deepEqual(
          result.totals.costs.map((cost) => [cost.kind, cost.turns, cost.costMicros]),
          [
            ["api_estimate", 1, 1_000],
            ["subscription_equiv", 2, 2_000],
          ],
        );
        // A machine's own rows stay in its ledger alone.
        assert.isFalse(
          (yield* replicatedRows(machine)).some(
            (row) => row.origin_author === machine.identity.author,
          ),
        );
      }
    }),
  ),
);

it.effect("refuses a second payload at a turn's key, from this machine or a peer", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = (yield* fleet(2)) as [Machine, Machine];
      yield* recordTurn(a, "turn-x");
      yield* a.usage.publishPending;
      yield* send(a, b);
      const { sql } = Context.get(a.base, FleetDatabase.FleetDatabase);
      const [published] = yield* sql<{ readonly seq: number; readonly payload_json: string }>`
        SELECT seq, payload_json FROM ops WHERE domain = 'fleet.usage'
      `;
      const changed = { ...JSON.parse(published!.payload_json), costMicros: 1 };

      const local = yield* Effect.flip(
        a.journal.append({
          authority: yield* a.policy.authority,
          domain: FLEET_USAGE_DOMAIN,
          key: fleetUsageKey("turn-x"),
          payload: changed,
        }),
      );
      assert.strictEqual(local._tag, "FleetEquivocationError");

      // The same key signed again with another cost, as a forged or buggy peer would send it.
      const forged = yield* a.identity.sign({
        id: { author: a.identity.author, seq: published!.seq + 1 },
        group: GROUP,
        domain: FLEET_USAGE_DOMAIN,
        key: fleetUsageKey("turn-x"),
        payload: changed,
        context: { [a.identity.author]: published!.seq },
      });
      const refused = yield* Effect.flip(
        b.journal.receive({
          authority: yield* b.policy.authority,
          peer: a.transport,
          envelope: {
            protocol: 1,
            group: GROUP,
            sender: a.identity.author,
            frontier: { [FLEET_USAGE_DOMAIN]: { [a.identity.author]: forged.id.seq } },
            authors: { [FLEET_USAGE_DOMAIN]: [a.identity.author] },
            operations: [forged],
            more: false,
          },
        }),
      );
      assert.strictEqual(refused._tag, "FleetEquivocationError");
      yield* b.usage.applyReceived;
      const result = yield* overview(b);
      assert.strictEqual(result.totals.turns, 1);
      assert.strictEqual(result.totals.costs[0]?.costMicros, 1_000);
    }),
  ),
);

it.effect("a revoked grant hides that machine's rows until it is granted again", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = (yield* fleet(2)) as [Machine, Machine];
      yield* recordTurn(a, "turn-a");
      yield* recordTurn(b, "turn-b");
      yield* a.usage.publishPending;
      yield* b.usage.publishPending;
      yield* sync(a, b);
      assert.strictEqual((yield* overview(b)).totals.turns, 2);

      yield* setUsageGrant(b, a, false);
      assert.deepEqual(turnsByMachine(yield* overview(b)), { [b.identity.author]: 1 });

      yield* setUsageGrant(b, a, true);
      assert.strictEqual((yield* overview(b)).totals.turns, 2);
    }),
  ),
);

it.effect("signs nothing until a member takes usage, then publishes what waited", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = (yield* fleet(2)) as [Machine, Machine];
      yield* setUsageGrant(a, b, false);
      yield* recordTurn(a, "turn-a");
      assert.strictEqual(yield* a.usage.publishPending, 0);
      yield* setUsageGrant(a, b, true);
      assert.strictEqual(yield* a.usage.publishPending, 1);
      yield* send(a, b);
      assert.deepEqual(yield* replicatedRows(b), [
        { origin_author: a.identity.author, turn_id: "turn-a" },
      ]);
    }),
  ),
);

it.effect("a peer that did not advertise usage receives none of it", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = (yield* fleet(2)) as [Machine, Machine];
      yield* recordTurn(a, "turn-a");
      yield* a.usage.publishPending;
      const old = new Set(FLEET_GATED_CAPABILITIES.filter((capability) => capability !== "usage"));
      yield* send(a, b, old);
      assert.deepEqual(yield* replicatedRows(b), []);
      yield* send(a, b);
      assert.strictEqual((yield* replicatedRows(b)).length, 1);
    }),
  ),
);

it.effect("a replicated row rolls up under its origin and a replay never counts it again", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const [a, b] = (yield* fleet(2)) as [Machine, Machine];
      yield* recordTurn(a, "turn-old", { finished_at_ms: NOW_MS - 120 * DAY_MS });
      yield* a.usage.publishPending;
      yield* send(a, b);
      assert.strictEqual((yield* replicatedRows(b)).length, 1);

      const ledger = yield* UsageLedger.make.pipe(Effect.provide(b.base));
      yield* ledger.rollup;
      assert.deepEqual(yield* replicatedRows(b), []);
      const rolledUp = yield* overview(b);
      assert.deepEqual(turnsByMachine(rolledUp), { [a.identity.author]: 1 });

      // The same row signed again under a new sequence, as a republish after a crash would.
      const { sql } = Context.get(a.base, FleetDatabase.FleetDatabase);
      const [published] = yield* sql<{ readonly payload_json: string }>`
        SELECT payload_json FROM ops WHERE domain = 'fleet.usage'
      `;
      yield* a.journal.append({
        authority: yield* a.policy.authority,
        domain: FLEET_USAGE_DOMAIN,
        key: fleetUsageKey("turn-old"),
        payload: JSON.parse(published!.payload_json),
      });
      yield* sync(a, b);
      assert.deepEqual(yield* replicatedRows(b), []);
      const replayed = yield* overview(b);
      assert.deepEqual(replayed.totals, rolledUp.totals);
    }),
  ),
);

it.effect("shortens values past the usage limit so delegated-task turns still replicate", () =>
  Effect.gen(function* () {
    const long = `provider-turn:${"delegated-task%2525253A".repeat(14)}`;
    const value = yield* FleetUsage.usageValueOf({
      turn_id: long,
      origin_author: "a",
      thread_id: long,
      run_id: "run:1",
      project_id: null,
      provider_thread_id: "provider-thread:1",
      turn_ordinal: 1,
      account_id: null,
      driver: "claudeAgent",
      provider_instance_id: "claudeAgent",
      model: "claude-opus-5-5",
      models_json: JSON.stringify(Array.from({ length: 40 }, (_, index) => `model-${index}`)),
      status: "completed",
      started_at_ms: 1,
      finished_at_ms: 2,
      uncached_input_tokens: 1,
      cached_input_tokens: 0,
      cache_write_tokens: 0,
      output_tokens: 1,
      reasoning_tokens: null,
      usage_status: "complete",
      reported_cost: null,
      reported_currency: null,
      reported_session_cost: null,
      cost_micros: null,
      cost_partial: 0,
      price_card_id: null,
      cost_kind: null,
      recorded_at_ms: 2,
    });
    assert.isAbove(long.length, 256);
    assert.match(value.turnId, /^sha256:[0-9a-f]{64}$/);
    assert.equal(value.threadId, value.turnId);
    assert.equal(value.runId, "run:1");
    assert.lengthOf(value.models ?? [], 32);
    assert.isTrue(Exit.isSuccess(decodeFleetUsageValue(value)));
    // A raw value can never pass for a digest.
    assert.notEqual(yield* FleetUsage.fleetUsageText(value.turnId), value.turnId);
  }).pipe(Effect.provide(Digest.layerWebCrypto)),
);

it.effect("migration 014 queues again only the turns the old limits refused", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { sql } = yield* FleetDatabase.FleetDatabase;
      const insert = (turnId: string, models: string | null) =>
        sql`INSERT INTO usage_ledger_turns (turn_id, origin_author, thread_id, run_id,
              provider_thread_id, turn_ordinal, provider_instance_id, model, models_json, status,
              finished_at_ms, usage_status, cost_partial, recorded_at_ms)
            VALUES (${turnId}, 'me', 'thread:1', 'run:1', 'provider-thread:1', 1, 'codex',
              'gpt-5.4', ${models}, 'completed', 1, 'complete', 0, 1)`;
      yield* insert("turn:short", null);
      yield* insert(`turn:${"x".repeat(260)}`, null);
      yield* insert(
        "turn:many-models",
        JSON.stringify(Array.from({ length: 33 }, (_, i) => `m${i}`)),
      );
      yield* insert("turn:long-model", JSON.stringify(["y".repeat(257)]));
      // As after publishing or dropping: nothing waits.
      yield* sql`DELETE FROM fleet_usage_outbox`;
      yield* RequeueOverlongUsage.pipe(Effect.provideService(SqlClient.SqlClient, sql));
      const queued = yield* sql<{ readonly turn_id: string }>`
        SELECT turn_id FROM fleet_usage_outbox ORDER BY turn_id
      `;
      assert.deepEqual(
        queued.map((row) => row.turn_id.slice(0, 16)),
        ["turn:long-model", "turn:many-models", `turn:${"x".repeat(11)}`],
      );
    }),
  ).pipe(Effect.provide(layerBase(seedOf(1)))),
);
