import { describe, expect, it } from "@effect/vitest";
import {
  AccountId,
  type AccountKind,
  type FleetUsageCostKind,
  type FleetUsageGroupBy,
  type FleetUsageOverview,
  type FleetUsagePeriod,
  type FleetUsageSummary,
  NodeId,
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderThreadId,
  ProviderTurnId,
  RunId,
  ThreadId,
  type TurnTokenUsage,
} from "@noli/contracts";
import { planValueRatio } from "@noli/shared/planValue";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as TestClock from "effect/testing/TestClock";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as FleetIdentity from "../fleet/FleetIdentity.ts";
import {
  fleetAuthorOf,
  fleetPrivateKeyFromSeed,
  fleetPublicKeyBytes,
} from "../fleet/fleetSignature.ts";
import * as Prices from "../routing/prices.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as ThreadStats from "../threadStats/ThreadStats.ts";
import * as LedgerUsage from "./LedgerUsage.ts";
import * as UsageLedger from "./UsageLedger.ts";

const DAY_MS = 24 * 60 * 60 * 1000;
const NOW_MS = 400 * DAY_MS;
const decodeAccountId = Schema.decodeSync(AccountId);
const PLAN_A = decodeAccountId("0a000000-0000-4000-8000-00000000000a");
const PLAN_B = decodeAccountId("0b000000-0000-4000-8000-00000000000b");

const layerWithPlanPrices = (accountPlanPrices: Record<AccountId, number>) =>
  Layer.mergeAll(
    FleetIdentity.layerFromSeed(new Uint8Array(32).fill(3)),
    ServerSettings.layerTest({ accountPlanPrices }),
    Layer.succeed(
      Prices.Prices,
      Prices.Prices.of({
        recordedPriceAt: () => Effect.die("unused"),
        priceAt: () => Effect.die("unused"),
        setUserPrice: () => Effect.die("unused"),
        status: Effect.die("unused"),
      }),
    ),
  ).pipe(Layer.provideMerge(FleetDatabase.layerMemory));
const layerTest = layerWithPlanPrices({});

const insertTurn = Effect.fn("insertTurn")(function* (
  fields: Partial<UsageLedger.UsageLedgerRow> & {
    readonly turn_id: string;
    readonly finished_at_ms: number;
  },
) {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const { author } = yield* FleetIdentity.FleetIdentity;
  const row: UsageLedger.UsageLedgerRow = {
    origin_author: author,
    thread_id: "thread-1",
    run_id: `run-${fields.turn_id}`,
    project_id: "project-1",
    provider_thread_id: `provider-thread-${fields.turn_id}`,
    turn_ordinal: 1,
    account_id: "account-plan",
    driver: "claudeAgent",
    provider_instance_id: "claude-work",
    model: "claude-sonnet-5",
    models_json: null,
    status: "completed",
    started_at_ms: null,
    uncached_input_tokens: 100,
    cached_input_tokens: 10,
    cache_write_tokens: 1,
    output_tokens: 50,
    reasoning_tokens: null,
    usage_status: "complete",
    reported_cost: null,
    reported_currency: null,
    reported_session_cost: null,
    cost_micros: 1_000,
    cost_partial: 0,
    price_card_id: null,
    cost_kind: "subscription_equiv",
    recorded_at_ms: fields.finished_at_ms,
    ...fields,
  };
  yield* sql`INSERT INTO usage_ledger_turns ${sql.insert(row)}`;
});

const seedMixedTurns = Effect.gen(function* () {
  yield* TestClock.setTime(NOW_MS);
  const recent = NOW_MS - 2 * 3_600_000;
  yield* insertTurn({ turn_id: "plan-a", finished_at_ms: recent });
  yield* insertTurn({
    turn_id: "plan-b",
    finished_at_ms: recent - 3_600_000,
    thread_id: "thread-2",
  });
  yield* insertTurn({
    turn_id: "key-priced",
    finished_at_ms: recent,
    account_id: "account-key",
    cost_kind: "api_estimate",
    cost_micros: 2_500,
    model: "gpt-6",
    driver: "codex",
    thread_id: "thread-2",
  });
  yield* insertTurn({
    turn_id: "key-unpriced",
    finished_at_ms: recent,
    account_id: "account-key",
    cost_kind: "api_estimate",
    cost_micros: null,
    model: "mystery-model",
    driver: "codex",
  });
  yield* insertTurn({
    turn_id: "plan-partial",
    finished_at_ms: recent,
    cost_micros: 400,
    cost_partial: 1,
    usage_status: "partial",
    output_tokens: null,
    project_id: null,
  });
  yield* insertTurn({
    turn_id: "gone-account",
    finished_at_ms: recent,
    account_id: null,
    cost_kind: null,
    cost_micros: null,
    reasoning_tokens: 7,
  });
});

/** A paired machine, by its pinned key, with `fleet.usage` shared or revoked. */
const pinPeer = Effect.fn("pinPeer")(function* (transport: string, seed: number, shared: boolean) {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const publicKey = fleetPublicKeyBytes(fleetPrivateKeyFromSeed(new Uint8Array(32).fill(seed)));
  yield* sql`
    INSERT INTO peers (transport, public_key, pending_key, pinned_ms)
    VALUES (${transport}, ${Buffer.from(publicKey).toString("base64")}, NULL, 0)
  `;
  yield* sql`
    INSERT INTO domain_grants (peer, domain, granted_ms, revoked_ms)
    VALUES (${transport}, 'fleet.usage', 0, ${shared ? null : 1})
  `;
  return fleetAuthorOf(publicKey);
});

const insertReplicated = Effect.fn("insertReplicated")(function* (
  origin: string,
  turnId: string,
  finishedAtMs: number,
  costMicros: number | null,
) {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  yield* sql`
    INSERT INTO fleet_usage_rows ${sql.insert({
      origin_author: origin,
      turn_id: turnId,
      thread_id: "thread-remote",
      run_id: `run-${turnId}`,
      project_id: "project-1",
      account_id: "account-key",
      driver: "codex",
      provider_instance_id: "codex-work",
      model: "gpt-6",
      models_json: null,
      status: "completed",
      started_at_ms: null,
      finished_at_ms: finishedAtMs,
      uncached_input_tokens: 200,
      cached_input_tokens: 0,
      cache_write_tokens: null,
      output_tokens: 25,
      reasoning_tokens: null,
      usage_status: "complete",
      reported_cost: null,
      reported_currency: null,
      cost_micros: costMicros,
      cost_partial: 0,
      price_card_id: null,
      cost_kind: "api_estimate",
    })}
  `;
});

const sumSummaries = (summaries: ReadonlyArray<FleetUsageSummary>) => {
  const costs = new Map<string, { turns: number; costMicros: number | null }>();
  let turns = 0;
  let output: number | null = null;
  for (const summary of summaries) {
    turns += summary.turns;
    if (summary.tokens.output !== null) output = (output ?? 0) + summary.tokens.output;
    for (const cost of summary.costs) {
      const key = String(cost.kind);
      const held = costs.get(key) ?? { turns: 0, costMicros: null };
      costs.set(key, {
        turns: held.turns + cost.turns,
        costMicros:
          cost.costMicros === null ? held.costMicros : (held.costMicros ?? 0) + cost.costMicros,
      });
    }
  }
  return { turns, output, costs: Object.fromEntries(costs) };
};

const groupSums = (overview: FleetUsageOverview) =>
  sumSummaries([...overview.rows, ...(overview.rest === null ? [] : [overview.rest])]);

describe("LedgerUsage", () => {
  it.effect("sums every grouping and every bucket to the same totals", () =>
    Effect.gen(function* () {
      yield* seedMixedTurns;
      const usage = yield* LedgerUsage.make;
      const groupings: ReadonlyArray<FleetUsageGroupBy> = [
        "machine",
        "project",
        "thread",
        "account",
        "model",
        "provider",
      ];
      for (const groupBy of groupings) {
        const overview = yield* usage.overview({ period: "7d", groupBy, bucket: "hour" });
        const totals = sumSummaries([overview.totals]);
        expect(totals).toEqual({
          turns: 6,
          output: 250,
          costs: {
            api_estimate: { turns: 2, costMicros: 2_500 },
            subscription_equiv: { turns: 3, costMicros: 2_400 },
            null: { turns: 1, costMicros: null },
          },
        });
        expect(groupSums(overview)).toEqual(totals);
        expect(sumSummaries(overview.points)).toEqual(totals);
      }
      const byMachine = yield* usage.overview({ period: "7d", groupBy: "machine", bucket: "day" });
      expect(byMachine.rows.map((row) => row.key)).toEqual([byMachine.localMachine]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("keeps unknown costs unknown and marks partial ones", () =>
    Effect.gen(function* () {
      yield* seedMixedTurns;
      const usage = yield* LedgerUsage.make;
      const byModel = yield* usage.overview({ period: "24h", groupBy: "model", bucket: "hour" });
      const costsOf = (key: string) => byModel.rows.find((row) => row.key === key)?.costs;

      expect(costsOf("mystery-model")).toEqual([
        { kind: "api_estimate", turns: 1, costMicros: null, partial: false },
      ]);
      expect(costsOf("gpt-6")).toEqual([
        { kind: "api_estimate", turns: 1, costMicros: 2_500, partial: false },
      ]);
      // One turn priced from partial counts, and one with no known account and no price.
      expect(costsOf("claude-sonnet-5")).toEqual([
        { kind: "subscription_equiv", turns: 3, costMicros: 2_400, partial: true },
        { kind: null, turns: 1, costMicros: null, partial: false },
      ]);
      // A priced sum over some unpriced turns is a floor, so it is partial too.
      expect(byModel.totals.costs[0]).toEqual({
        kind: "api_estimate",
        turns: 2,
        costMicros: 2_500,
        partial: true,
      });
      expect(byModel.totals.incompleteUsageTurns).toBe(1);
      expect(byModel.totals.tokens.reasoning).toBe(7);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("counts rolled-up days in a 365 day period and leaves them out of 90 days", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(NOW_MS);
      const oldDay = 200 * DAY_MS;
      yield* insertTurn({ turn_id: "old-1", finished_at_ms: oldDay + 1_000 });
      yield* insertTurn({
        turn_id: "old-2",
        finished_at_ms: oldDay + 2_000,
        cost_micros: null,
        thread_id: "thread-2",
      });
      yield* insertTurn({ turn_id: "young", finished_at_ms: NOW_MS - DAY_MS });
      const ledger = yield* UsageLedger.make;
      yield* ledger.rollup;
      const { sql } = yield* FleetDatabase.FleetDatabase;
      expect(yield* sql`SELECT turn_id FROM usage_ledger_turns`).toEqual([{ turn_id: "young" }]);

      const usage = yield* LedgerUsage.make;
      const year = yield* usage.overview({ period: "365d", groupBy: "thread", bucket: "day" });
      expect(year.totals.turns).toBe(3);
      expect(year.totals.costs).toEqual([
        { kind: "subscription_equiv", turns: 3, costMicros: 2_000, partial: true },
      ]);
      // A rolled-up day keeps no thread.
      expect(year.rows.map((row) => [row.key, row.turns])).toEqual([
        [null, 2],
        ["thread-1", 1],
      ]);
      expect(year.points.map((point) => [point.startMs, point.turns])).toEqual([
        [oldDay, 2],
        [NOW_MS - DAY_MS, 1],
      ]);

      const quarter = yield* usage.overview({ period: "90d", groupBy: "thread", bucket: "week" });
      expect(quarter.totals.turns).toBe(1);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect(
    "groups replicated turns under their origin, and hides a machine no longer shared",
    () =>
      Effect.gen(function* () {
        yield* seedMixedTurns;
        const shared = yield* pinPeer("mesh-b", 4, true);
        const revoked = yield* pinPeer("mesh-c", 5, false);
        yield* insertReplicated(shared, "remote-recent", NOW_MS - 3_600_000, 3_000);
        // Past the raw window: the rollup keeps it as a day under its origin.
        yield* insertReplicated(shared, "remote-old", 200 * DAY_MS, 4_000);
        yield* insertReplicated(revoked, "hidden", NOW_MS - 3_600_000, 9_000);
        const ledger = yield* UsageLedger.make;
        yield* ledger.rollup;

        const usage = yield* LedgerUsage.make;
        const query = { period: "365d", groupBy: "machine", bucket: "day" } as const;
        const local = yield* usage.overview(query);
        expect(local.rows.map((row) => row.key)).toEqual([local.localMachine]);
        expect(local.totals.turns).toBe(6);
        expect(sumSummaries(local.points)).toEqual(sumSummaries([local.totals]));
        const byMachine = yield* usage.overview(query, "fleet");
        expect(byMachine.rows.map((row) => [row.key, row.turns])).toEqual([
          [byMachine.localMachine, 6],
          [shared, 2],
        ]);
        const totals = sumSummaries([byMachine.totals]);
        expect(totals).toEqual({
          turns: 8,
          output: 300,
          costs: {
            api_estimate: { turns: 4, costMicros: 9_500 },
            subscription_equiv: { turns: 3, costMicros: 2_400 },
            null: { turns: 1, costMicros: null },
          },
        });
        expect(groupSums(byMachine)).toEqual(totals);
        expect(sumSummaries(byMachine.points)).toEqual(totals);
      }).pipe(Effect.provide(layerTest)),
  );

  describe("plan value", () => {
    // At this price the plan costs one dollar a day.
    const DOLLAR_A_DAY = 30.4375;

    it.effect("has no ratio, and no total, for an account without a positive price", () =>
      Effect.gen(function* () {
        yield* TestClock.setTime(NOW_MS);
        const recent = NOW_MS - 3_600_000;
        yield* insertTurn({
          turn_id: "a",
          finished_at_ms: recent,
          account_id: PLAN_A,
          cost_micros: 2_000_000,
        });
        yield* insertTurn({
          turn_id: "b",
          finished_at_ms: recent,
          account_id: PLAN_B,
          cost_micros: 1_000_000,
        });
        yield* insertTurn({
          turn_id: "key",
          finished_at_ms: recent,
          account_id: "account-key",
          cost_kind: "api_estimate",
          cost_micros: 9_000_000,
        });
        const usage = yield* LedgerUsage.make;
        const { planValues } = yield* usage.overview({
          period: "7d",
          groupBy: "model",
          bucket: "day",
        });
        expect(planValues).toEqual({
          accounts: [
            {
              accountId: PLAN_A,
              turns: 1,
              valueMicros: 2_000_000,
              monthlyPriceUsd: DOLLAR_A_DAY,
              ratio: expect.closeTo(2 / 7, 9),
              partial: false,
            },
            {
              accountId: PLAN_B,
              turns: 1,
              valueMicros: 1_000_000,
              monthlyPriceUsd: null,
              ratio: null,
              partial: false,
            },
          ],
          total: null,
        });
        expect(planValueRatio(2_000_000, 0, DAY_MS)).toBeNull();
        expect(planValueRatio(2_000_000, -20, DAY_MS)).toBeNull();
        expect(planValueRatio(2_000_000, Number.NaN, DAY_MS)).toBeNull();
      }).pipe(Effect.provide(layerWithPlanPrices({ [PLAN_A]: DOLLAR_A_DAY }))),
    );

    it.effect("prorates the monthly price to the period", () =>
      Effect.gen(function* () {
        yield* TestClock.setTime(NOW_MS);
        yield* insertTurn({
          turn_id: "a",
          finished_at_ms: NOW_MS - 3_600_000,
          account_id: PLAN_A,
          cost_micros: 2_000_000,
        });
        const usage = yield* LedgerUsage.make;
        const ratioOver = (period: FleetUsagePeriod) =>
          usage
            .overview({ period, groupBy: "account", bucket: "day" })
            .pipe(Effect.map(({ planValues }) => planValues?.total?.ratio));
        expect(yield* ratioOver("24h")).toBeCloseTo(2, 9);
        expect(yield* ratioOver("7d")).toBeCloseTo(2 / 7, 9);
        expect(yield* ratioOver("30d")).toBeCloseTo(2 / 30, 9);
      }).pipe(Effect.provide(layerWithPlanPrices({ [PLAN_A]: DOLLAR_A_DAY }))),
    );

    it.effect("counts only known costs and marks a ratio over unpriced turns partial", () =>
      Effect.gen(function* () {
        yield* TestClock.setTime(NOW_MS);
        const recent = NOW_MS - 3_600_000;
        yield* insertTurn({
          turn_id: "a-priced",
          finished_at_ms: recent,
          account_id: PLAN_A,
          cost_micros: 2_000_000,
        });
        yield* insertTurn({
          turn_id: "a-unpriced",
          finished_at_ms: recent,
          account_id: PLAN_A,
          cost_micros: null,
        });
        yield* insertTurn({
          turn_id: "b-unpriced",
          finished_at_ms: recent,
          account_id: PLAN_B,
          cost_micros: null,
        });
        const usage = yield* LedgerUsage.make;
        const { planValues } = yield* usage.overview({
          period: "7d",
          groupBy: "thread",
          bucket: "day",
        });
        expect(planValues).toEqual({
          accounts: [
            {
              accountId: PLAN_A,
              turns: 2,
              valueMicros: 2_000_000,
              monthlyPriceUsd: DOLLAR_A_DAY,
              ratio: expect.closeTo(2 / 7, 9),
              partial: true,
            },
            {
              accountId: PLAN_B,
              turns: 1,
              valueMicros: null,
              monthlyPriceUsd: 2 * DOLLAR_A_DAY,
              ratio: null,
              partial: true,
            },
          ],
          total: {
            valueMicros: 2_000_000,
            monthlyPriceUsd: 3 * DOLLAR_A_DAY,
            ratio: expect.closeTo(2 / 21, 9),
            partial: true,
          },
        });
      }).pipe(
        Effect.provide(layerWithPlanPrices({ [PLAN_A]: DOLLAR_A_DAY, [PLAN_B]: 2 * DOLLAR_A_DAY })),
      ),
    );
  });

  it.effect("a thread's settled totals match its row on the Usage page", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(NOW_MS);
      const ledger = yield* UsageLedger.make;
      const turnOf = (input: {
        readonly id: string;
        readonly thread: string;
        readonly kind: AccountKind | null;
        readonly model: string;
        readonly usage?: TurnTokenUsage;
      }): UsageLedger.LedgerTurn => ({
        turn: {
          id: ProviderTurnId.make(input.id),
          providerThreadId: ProviderThreadId.make(`provider-${input.thread}`),
          nodeId: NodeId.make("node-1"),
          runAttemptId: null,
          nativeTurnRef: null,
          ordinal: 1,
          status: "completed",
          startedAt: null,
          completedAt: DateTime.makeUnsafe(NOW_MS - DAY_MS),
          ...(input.usage === undefined ? {} : { turnTokenUsage: input.usage }),
          model: input.model,
        },
        threadId: ThreadId.make(input.thread),
        runId: RunId.make(`run-${input.id}`),
        projectId: null,
        providerInstanceId: ProviderInstanceId.make("claude-work"),
        driver: ProviderDriverKind.make("claudeAgent"),
        requestedModel: input.model,
        accountId: input.kind === null ? null : PLAN_A,
        accountKind: input.kind,
        sessionCost: null,
        observedAtMs: NOW_MS - DAY_MS,
      });
      const usage: TurnTokenUsage = {
        usageScope: "main_agent",
        hasSubagents: false,
        usageStatus: "complete",
        inputTokens: 1_000,
        outputTokens: 100,
      };
      const turns = [
        turnOf({ id: "a-1", thread: "thread-a", kind: "claude", model: "priced", usage }),
        turnOf({ id: "a-2", thread: "thread-a", kind: "claude", model: "unpriced", usage }),
        turnOf({ id: "a-3", thread: "thread-a", kind: "claude-api-key", model: "priced", usage }),
        turnOf({ id: "a-4", thread: "thread-a", kind: null, model: "priced" }),
        turnOf({ id: "b-1", thread: "thread-b", kind: "claude", model: "priced", usage }),
      ];
      let seq = 0;
      for (const turn of turns) {
        yield* ledger.settle({ threadId: turn.threadId, seq: ++seq, fact: { kind: "turn", turn } });
      }

      const page = yield* (yield* LedgerUsage.make).overview({
        period: "30d",
        groupBy: "thread",
        bucket: "day",
      });
      const { sql } = yield* FleetDatabase.FleetDatabase;
      const totals = yield* sql<{
        readonly kind: string;
        readonly turns: number;
        readonly cost_micros: number | null;
        readonly partial_turns: number;
        readonly unpriced_turns: number;
      }>`SELECT * FROM thread_usage_totals WHERE thread_id = 'thread-a'`;
      const sums = new Map(
        totals.map((row) => [
          row.kind === "unclassified" ? null : (row.kind as FleetUsageCostKind),
          {
            turns: row.turns,
            costMicros: row.cost_micros,
            partialTurns: row.partial_turns,
            unpricedTurns: row.unpriced_turns,
          },
        ]),
      );
      expect(ThreadStats.costsOf(sums)).toEqual(
        page.rows.find((row) => row.key === "thread-a")?.costs,
      );
    }).pipe(
      Effect.provide(
        Layer.mergeAll(
          FleetIdentity.layerFromSeed(new Uint8Array(32).fill(3)),
          ServerSettings.layerTest({}),
          Layer.succeed(
            Prices.Prices,
            Prices.Prices.of({
              recordedPriceAt: () => Effect.die("unused"),
              priceAt: (model) =>
                Effect.succeed(
                  model === "priced"
                    ? {
                        card: {
                          id: "rc_priced",
                          model,
                          source: "feed",
                          rates: { input: 3, output: 15, cacheRead: null, cacheWrite: null },
                        },
                        effectiveFromMs: 0,
                      }
                    : undefined,
                ),
              setUserPrice: () => Effect.die("unused"),
              status: Effect.die("unused"),
            }),
          ),
        ).pipe(Layer.provideMerge(FleetDatabase.layerMemory)),
      ),
    ),
  );
});
