import { describe, expect, it } from "@effect/vitest";
import {
  AccountId,
  type AccountKind,
  NodeId,
  type OrchestrationV2ProviderTurn,
  type PriceRates,
  type PriceView,
  ProjectId,
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderThreadId,
  ProviderTurnId,
  RunId,
  ThreadId,
  type TurnTokenUsage,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as TestClock from "effect/testing/TestClock";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as FleetIdentity from "../fleet/FleetIdentity.ts";
import * as Prices from "../routing/prices.ts";
import * as UsageLedger from "./UsageLedger.ts";

const DAY_MS = 24 * 60 * 60 * 1000;
const SONNET = "claude-sonnet-5";
const FEED_ONLY = "gpt-6-terra";
const UNPRICED = "mystery-model";
const SUBSCRIPTION = AccountId.make("11111111-1111-4111-8111-111111111111");
const API_KEY = AccountId.make("22222222-2222-4222-8222-222222222222");

const view = (model: string, rates: PriceRates): PriceView => ({
  card: { id: `rc_${model}`, model, source: "feed", rates },
  effectiveFromMs: 0,
});
const CARDS: Record<string, PriceView> = {
  [SONNET]: view(SONNET, { input: 3, output: 15, cacheRead: 0.3, cacheWrite: 3.75 }),
  // The feed prices input and output only; cache tokens on it are unpriced.
  [FEED_ONLY]: view(FEED_ONLY, { input: 2, output: 8, cacheRead: null, cacheWrite: null }),
};

const layerTest = Layer.mergeAll(
  FleetIdentity.layerFromSeed(new Uint8Array(32).fill(7)),
  Layer.succeed(
    Prices.Prices,
    Prices.Prices.of({
      recordedPriceAt: () => Effect.die("unused"),
      priceAt: (model) => Effect.succeed(CARDS[model]),
      setUserPrice: () => Effect.die("unused"),
      status: Effect.die("unused"),
    }),
  ),
).pipe(Layer.provideMerge(FleetDatabase.layerMemory));

const complete = (
  fields: Partial<Omit<Extract<TurnTokenUsage, { usageStatus: "complete" }>, "usageStatus">> = {},
): TurnTokenUsage => ({
  usageScope: "main_agent",
  hasSubagents: false,
  usageStatus: "complete",
  inputTokens: 1_000,
  outputTokens: 200,
  cachedInputTokens: 600,
  cacheCreationTokens: 100,
  reasoningTokens: 50,
  ...fields,
});

const ledgerTurn = (input: {
  readonly id: string;
  readonly finishedAtMs: number;
  readonly usage?: TurnTokenUsage;
  readonly model?: string;
  readonly ordinal?: number;
  readonly accountId?: AccountId | null;
  readonly accountKind?: AccountKind | null;
  readonly sessionCost?: UsageLedger.LedgerTurn["sessionCost"];
  readonly threadId?: string;
}): UsageLedger.LedgerTurn => {
  const turn: OrchestrationV2ProviderTurn = {
    id: ProviderTurnId.make(input.id),
    providerThreadId: ProviderThreadId.make("provider-thread-1"),
    nodeId: NodeId.make("node-1"),
    runAttemptId: null,
    nativeTurnRef: null,
    ordinal: input.ordinal ?? 1,
    status: "completed",
    startedAt: DateTime.makeUnsafe(input.finishedAtMs - 1_000),
    completedAt: DateTime.makeUnsafe(input.finishedAtMs),
    ...(input.usage === undefined ? {} : { turnTokenUsage: input.usage }),
    model: input.model ?? SONNET,
  };
  return {
    turn,
    threadId: ThreadId.make(input.threadId ?? "thread-1"),
    runId: RunId.make(`run-${input.id}`),
    projectId: ProjectId.make("project-1"),
    providerInstanceId: ProviderInstanceId.make("claude-work"),
    driver: ProviderDriverKind.make("claudeAgent"),
    requestedModel: SONNET,
    accountId: input.accountId === undefined ? SUBSCRIPTION : input.accountId,
    accountKind: input.accountKind === undefined ? "claude" : input.accountKind,
    sessionCost: input.sessionCost ?? null,
    observedAtMs: input.finishedAtMs,
  };
};

const readRows = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  return yield* sql<UsageLedger.UsageLedgerRow>`
    SELECT * FROM usage_ledger_turns ORDER BY turn_id
  `;
});

const readTotals = (threadId = "thread-1") =>
  Effect.gen(function* () {
    const { sql } = yield* FleetDatabase.FleetDatabase;
    return yield* sql<{
      readonly kind: string;
      readonly turns: number;
      readonly cost_micros: number | null;
      readonly partial_turns: number;
      readonly unpriced_turns: number;
    }>`
      SELECT kind, turns, cost_micros, partial_turns, unpriced_turns
      FROM thread_usage_totals WHERE thread_id = ${threadId} ORDER BY kind
    `;
  });

/** Settles each turn as the next fact of its thread, as the lane delivers them. */
const makeSettler = (ledger: UsageLedger.UsageLedger["Service"]) => {
  const seqs = new Map<string, number>();
  const next = (threadId: string) => {
    const seq = (seqs.get(threadId) ?? 0) + 1;
    seqs.set(threadId, seq);
    return seq;
  };
  return {
    turn: (turn: UsageLedger.LedgerTurn) =>
      ledger.settle({
        threadId: turn.threadId,
        seq: next(turn.threadId),
        fact: { kind: "turn", turn },
      }),
    fact: (threadId: string, fact: UsageLedger.SettlementFact) =>
      ledger.settle({ threadId: ThreadId.make(threadId), seq: next(threadId), fact }),
  };
};

describe("UsageLedger", () => {
  it.effect("writes one row per ended turn, and a replayed fact writes nothing", () =>
    Effect.gen(function* () {
      const { author } = yield* FleetIdentity.FleetIdentity;
      const ledger = yield* UsageLedger.make;
      const first = ledgerTurn({ id: "turn-a", finishedAtMs: DAY_MS, usage: complete() });

      expect(
        yield* ledger.settle({
          threadId: first.threadId,
          seq: 1,
          fact: { kind: "turn", turn: first },
        }),
      ).toBe("applied");
      // The lane crashed before deleting the fact from the queue, and a restart delivers it again.
      const restarted = yield* UsageLedger.make;
      expect(
        yield* restarted.settle({
          threadId: first.threadId,
          seq: 1,
          fact: { kind: "turn", turn: first },
        }),
      ).toBe("replayed");
      expect(
        yield* restarted.settle({
          threadId: first.threadId,
          seq: 2,
          fact: {
            kind: "turn",
            turn: ledgerTurn({
              id: "turn-b",
              finishedAtMs: DAY_MS,
              usage: complete(),
              accountId: API_KEY,
              accountKind: "claude-api-key",
            }),
          },
        }),
      ).toBe("applied");

      const rows = yield* readRows;
      expect(rows).toHaveLength(2);
      expect(rows[0]).toMatchObject({
        turn_id: "turn-a",
        origin_author: author,
        account_id: SUBSCRIPTION,
        model: SONNET,
        status: "completed",
        finished_at_ms: DAY_MS,
        uncached_input_tokens: 300,
        cached_input_tokens: 600,
        cache_write_tokens: 100,
        output_tokens: 200,
        reasoning_tokens: 50,
        usage_status: "complete",
        // 300 × 3 + 200 × 15 + 600 × 0.3 + 100 × 3.75 micro-dollars.
        cost_micros: 4_455,
        cost_partial: 0,
        price_card_id: `rc_${SONNET}`,
        cost_kind: "subscription_equiv",
      });
      expect(rows[1]).toMatchObject({
        turn_id: "turn-b",
        account_id: API_KEY,
        cost_micros: 4_455,
        cost_kind: "api_estimate",
      });
      expect(yield* readTotals()).toEqual([
        { kind: "api_estimate", turns: 1, cost_micros: 4_455, partial_turns: 0, unpriced_turns: 0 },
        {
          kind: "subscription_equiv",
          turns: 1,
          cost_micros: 4_455,
          partial_turns: 0,
          unpriced_turns: 0,
        },
      ]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("keeps partial and unknown costs as such, never as zero", () =>
    Effect.gen(function* () {
      const settle = makeSettler(yield* UsageLedger.make);
      yield* settle.turn(
        ledgerTurn({
          id: "turn-1-partial",
          finishedAtMs: DAY_MS,
          usage: {
            usageScope: "main_agent",
            hasSubagents: false,
            usageStatus: "partial",
            inputTokens: 1_000,
          },
        }),
      );
      yield* settle.turn(
        ledgerTurn({
          id: "turn-2-unpriced",
          finishedAtMs: DAY_MS,
          usage: complete(),
          model: UNPRICED,
        }),
      );
      yield* settle.turn(
        ledgerTurn({
          id: "turn-3-cache",
          finishedAtMs: DAY_MS,
          usage: complete(),
          model: FEED_ONLY,
        }),
      );
      yield* settle.turn(
        ledgerTurn({
          id: "turn-4-unavailable",
          finishedAtMs: DAY_MS,
          accountId: null,
          accountKind: null,
        }),
      );
      yield* settle.turn(
        ledgerTurn({
          id: "turn-7-two-models",
          finishedAtMs: DAY_MS,
          // The turn switched models; its counts are not split between them.
          usage: complete({ models: [SONNET, FEED_ONLY] }),
        }),
      );
      yield* settle.turn(
        ledgerTurn({
          id: "turn-6-subagents-uncounted",
          finishedAtMs: DAY_MS,
          // A resumed session ran subagents without reporting their counts.
          usage: complete({ hasSubagents: true }),
        }),
      );
      yield* settle.turn(
        ledgerTurn({
          id: "turn-5-subagents",
          finishedAtMs: DAY_MS,
          usage: complete({ otherUsage: { inputTokens: 500, outputTokens: 50 } }),
        }),
      );
      yield* settle.turn(
        ledgerTurn({
          id: "turn-8-compact",
          finishedAtMs: DAY_MS,
          // Claude's /compact with no ledger baseline: its zeros leave out the compaction.
          usage: {
            usageScope: "main_agent",
            hasSubagents: false,
            usageStatus: "partial",
            inputTokens: 0,
            outputTokens: 0,
            localCommand: true,
          },
        }),
      );

      const [
        partial,
        unpriced,
        cache,
        unavailable,
        subagents,
        subagentsUncounted,
        twoModels,
        compaction,
      ] = yield* readRows;
      expect(partial).toMatchObject({
        usage_status: "partial",
        uncached_input_tokens: 1_000,
        cached_input_tokens: null,
        output_tokens: null,
        cost_micros: 3_000,
        cost_partial: 1,
      });
      expect(unpriced).toMatchObject({
        output_tokens: 200,
        cost_micros: null,
        cost_partial: 0,
        price_card_id: null,
      });
      expect(cache).toMatchObject({ cost_micros: 300 * 2 + 200 * 8, cost_partial: 1 });
      // The card in force is pinned even though nothing could be priced.
      expect(unavailable).toMatchObject({
        usage_status: "unavailable",
        uncached_input_tokens: null,
        output_tokens: null,
        cost_micros: null,
        price_card_id: `rc_${SONNET}`,
        account_id: null,
        cost_kind: null,
      });
      // Native subagent tokens are counted once, apart, and leave the cost partial.
      expect(subagents).toMatchObject({ cost_micros: 4_455, cost_partial: 1 });
      // Subagents that ran without reported counts may have cost more, so this is partial too.
      expect(subagentsUncounted).toMatchObject({ cost_micros: 4_455, cost_partial: 1 });
      // No single card prices tokens of two models, so the turn is unpriced, not mispriced.
      expect(twoModels).toMatchObject({ cost_micros: null, price_card_id: `rc_${SONNET}` });
      // A compaction priced from zeros is a floor, never a complete $0.
      expect(compaction).toMatchObject({ cost_micros: 0, cost_partial: 1 });
      expect(yield* readTotals()).toEqual([
        {
          kind: "subscription_equiv",
          turns: 7,
          cost_micros: 3_000 + 2_200 + 4_455 + 4_455,
          partial_turns: 5,
          unpriced_turns: 2,
        },
        { kind: "unclassified", turns: 1, cost_micros: null, partial_turns: 0, unpriced_turns: 1 },
      ]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("takes a turn's reported cost from the session baseline, which outlives raw rows", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(200 * DAY_MS);
      const ledger = yield* UsageLedger.make;
      const settle = makeSettler(ledger);
      const usd = (amount: number) => ({ amount, currency: "USD" });
      yield* settle.turn(
        ledgerTurn({ id: "turn-1", finishedAtMs: DAY_MS, ordinal: 1, sessionCost: usd(0.5) }),
      );
      yield* settle.turn(
        ledgerTurn({ id: "turn-2", finishedAtMs: DAY_MS, ordinal: 2, sessionCost: usd(0.75) }),
      );
      // Both rows are rolled up; the baseline still prices turn 3's share.
      yield* ledger.rollup;
      expect(yield* readRows).toEqual([]);
      yield* settle.turn(
        ledgerTurn({ id: "turn-3", finishedAtMs: 150 * DAY_MS, ordinal: 3, sessionCost: usd(1) }),
      );
      // Turn 4 was never settled, so turn 5's share of the total is unknown.
      yield* settle.turn(
        ledgerTurn({ id: "turn-5", finishedAtMs: 150 * DAY_MS, ordinal: 5, sessionCost: usd(2) }),
      );
      // The provider's counter went back: a reset, not a refund.
      yield* settle.turn(
        ledgerTurn({ id: "turn-6", finishedAtMs: 150 * DAY_MS, ordinal: 6, sessionCost: usd(0.1) }),
      );
      // Another currency cannot be subtracted from dollars.
      yield* settle.turn(
        ledgerTurn({
          id: "turn-7",
          finishedAtMs: 150 * DAY_MS,
          ordinal: 7,
          sessionCost: { amount: 0.3, currency: "EUR" },
        }),
      );
      yield* settle.turn(
        ledgerTurn({
          id: "turn-8",
          finishedAtMs: 150 * DAY_MS,
          ordinal: 8,
          sessionCost: { amount: 0.5, currency: "EUR" },
        }),
      );

      expect((yield* readRows).map((row) => [row.turn_id, row.reported_cost])).toEqual([
        ["turn-3", 0.25],
        ["turn-5", null],
        ["turn-6", null],
        ["turn-7", null],
        ["turn-8", 0.2],
      ]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("keeps a thread's totals when its raw rows are rolled up", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(200 * DAY_MS);
      const ledger = yield* UsageLedger.make;
      const settle = makeSettler(ledger);
      yield* settle.turn(ledgerTurn({ id: "old", finishedAtMs: DAY_MS, usage: complete() }));
      yield* ledger.rollup;
      yield* settle.turn(
        ledgerTurn({ id: "young", finishedAtMs: 150 * DAY_MS, usage: complete() }),
      );
      expect(yield* readTotals()).toEqual([
        {
          kind: "subscription_equiv",
          turns: 2,
          cost_micros: 2 * 4_455,
          partial_turns: 0,
          unpriced_turns: 0,
        },
      ]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("counts the same counts reported on another pricing basis as a late report", () =>
    Effect.gen(function* () {
      const settle = makeSettler(yield* UsageLedger.make);
      const { sql } = yield* FleetDatabase.FleetDatabase;
      yield* settle.turn(ledgerTurn({ id: "turn-1", finishedAtMs: DAY_MS, usage: complete() }));
      const report = (usage: TurnTokenUsage) =>
        settle.fact("thread-1", {
          kind: "late_usage",
          turnId: "turn-1",
          observedAtMs: DAY_MS,
          usage,
        });
      yield* report(complete({ models: [SONNET] }));
      expect(yield* sql`SELECT * FROM thread_usage_late_reports`).toEqual([]);
      // The same counts, now credited to another model.
      yield* report(complete({ models: ["claude-opus-5-5"] }));
      expect(yield* sql`SELECT turn_id FROM thread_usage_late_reports`).toEqual([
        { turn_id: "turn-1" },
      ]);
      yield* sql`DELETE FROM thread_usage_late_reports`;
      // The same counts, now split across two models the settled price did not know of.
      yield* report(complete({ models: [SONNET, "claude-opus-5-5"] }));
      expect(yield* sql`SELECT turn_id FROM thread_usage_late_reports`).toEqual([
        { turn_id: "turn-1" },
      ]);

      // A turn that could not be priced at all: unpriced work showing up later changes nothing.
      yield* settle.turn(
        ledgerTurn({ id: "turn-2", finishedAtMs: DAY_MS, model: UNPRICED, usage: complete() }),
      );
      yield* settle.fact("thread-1", {
        kind: "late_usage",
        turnId: "turn-2",
        observedAtMs: DAY_MS,
        usage: complete({ otherUsage: { inputTokens: 10, outputTokens: 10 } }),
      });
      expect(yield* sql`SELECT turn_id FROM thread_usage_late_reports`).toEqual([
        { turn_id: "turn-1" },
      ]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("records gaps and late reports apart from cost, and drops them with the thread", () =>
    Effect.gen(function* () {
      const ledger = yield* UsageLedger.make;
      const settle = makeSettler(ledger);
      const { sql } = yield* FleetDatabase.FleetDatabase;
      yield* settle.turn(
        ledgerTurn({
          id: "turn-1",
          finishedAtMs: DAY_MS,
          usage: complete(),
          sessionCost: { amount: 1, currency: "USD" },
        }),
      );
      // The turn reopened and ended again with the same counts: nothing to report.
      yield* settle.turn(ledgerTurn({ id: "turn-1", finishedAtMs: DAY_MS, usage: complete() }));
      // Or with no usage at all.
      yield* settle.turn(ledgerTurn({ id: "turn-1", finishedAtMs: DAY_MS }));
      // A late report carrying the counts already settled is no news either.
      yield* settle.fact("thread-1", {
        kind: "late_usage",
        turnId: "turn-1",
        observedAtMs: DAY_MS,
        usage: complete(),
      });
      expect(yield* sql`SELECT * FROM thread_usage_late_reports`).toEqual([]);
      // Replayed after a crash, a report changed since it was applied is checked again.
      const [mark] = yield* sql<{ readonly last_seq: number }>`
        SELECT last_seq FROM thread_usage_watermarks WHERE thread_id = 'thread-1'
      `;
      expect(
        yield* ledger.settle({
          threadId: ThreadId.make("thread-1"),
          seq: mark!.last_seq,
          fact: {
            kind: "late_usage",
            turnId: "turn-1",
            observedAtMs: DAY_MS,
            usage: complete({ outputTokens: 250 }),
          },
        }),
      ).toBe("replayed");
      expect(yield* sql`SELECT turn_id FROM thread_usage_late_reports`).toEqual([
        { turn_id: "turn-1" },
      ]);
      // Different counts after settling are a late report.
      yield* settle.turn(
        ledgerTurn({ id: "turn-1", finishedAtMs: DAY_MS, usage: complete({ outputTokens: 300 }) }),
      );
      expect(yield* sql`SELECT turn_id FROM thread_usage_late_reports`).toEqual([
        { turn_id: "turn-1" },
      ]);
      yield* settle.fact("thread-1", { kind: "unaccounted", turns: 1 });
      yield* settle.fact("thread-1", {
        kind: "late_usage",
        turnId: "turn-1",
        observedAtMs: DAY_MS,
      });
      yield* settle.fact("thread-1", {
        kind: "late_usage",
        turnId: "turn-1",
        observedAtMs: DAY_MS,
      });
      yield* settle.turn(
        ledgerTurn({
          id: "other-1",
          threadId: "thread-2",
          finishedAtMs: DAY_MS,
          usage: complete(),
        }),
      );

      // The same turn reported late twice is one late report, counted once.
      expect(
        yield* sql`SELECT unaccounted_turns, late_usage_turns FROM thread_usage_watermarks
          WHERE thread_id = 'thread-1'`,
      ).toEqual([{ unaccounted_turns: 1, late_usage_turns: 1 }]);
      expect(yield* sql`SELECT turn_id FROM thread_usage_late_reports`).toEqual([
        { turn_id: "turn-1" },
      ]);
      expect((yield* readTotals())[0]).toMatchObject({ turns: 1, cost_micros: 4_455 });

      yield* settle.fact("thread-1", { kind: "thread_deleted" });
      expect(yield* readTotals()).toEqual([]);
      expect(yield* sql`SELECT thread_id FROM thread_usage_watermarks ORDER BY thread_id`).toEqual([
        { thread_id: "thread-2" },
      ]);
      expect(yield* sql`SELECT * FROM provider_session_cost_baselines`).toEqual([]);
      expect(yield* sql`SELECT * FROM thread_usage_late_reports`).toEqual([]);
      // The ledger keeps its history; the Usage page still sums the deleted thread's turn.
      expect((yield* readRows).map((row) => row.turn_id)).toEqual(["other-1", "turn-1"]);
      expect(yield* readTotals("thread-2")).toHaveLength(1);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("keeps a deleted thread's reported cost on its ledger row, without a baseline", () =>
    Effect.gen(function* () {
      const ledger = yield* UsageLedger.make;
      const { sql } = yield* FleetDatabase.FleetDatabase;
      const usd = (amount: number) => ({ amount, currency: "USD" });
      // Turn 1 settled while the thread was live; the thread was deleted during turn 2.
      const first = ledgerTurn({
        id: "turn-1",
        finishedAtMs: DAY_MS,
        ordinal: 1,
        usage: complete(),
        sessionCost: usd(0.5),
      });
      yield* ledger.settle({
        threadId: first.threadId,
        seq: 1,
        fact: { kind: "turn", turn: first },
      });
      yield* ledger.settle({ threadId: first.threadId, seq: 2, fact: { kind: "thread_deleted" } });
      const second = ledgerTurn({
        id: "turn-2",
        finishedAtMs: DAY_MS,
        ordinal: 2,
        usage: complete(),
        sessionCost: usd(0.75),
      });
      yield* ledger.settle({
        threadId: second.threadId,
        seq: 1,
        fact: { kind: "turn", turn: second, ledgerOnly: true },
      });
      // Its share comes from turn 1's own ledger row, though the thread's baseline is gone.
      expect((yield* readRows).map((row) => [row.turn_id, row.reported_cost])).toEqual([
        ["turn-1", 0.5],
        ["turn-2", 0.25],
      ]);
      expect(yield* readTotals()).toEqual([]);
      expect(yield* sql`SELECT * FROM provider_session_cost_baselines`).toEqual([]);
      expect(yield* sql`SELECT * FROM thread_usage_watermarks`).toEqual([]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("rolls rows past 90 days into daily totals that match them", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(200 * DAY_MS);
      const ledger = yield* UsageLedger.make;
      const settle = makeSettler(ledger);
      const day10 = 10 * DAY_MS;
      yield* settle.turn(
        ledgerTurn({ id: "old-1", finishedAtMs: day10 + 1_000, usage: complete() }),
      );
      yield* settle.turn(
        ledgerTurn({ id: "old-2", finishedAtMs: day10 + 5 * 60 * 60 * 1000, usage: complete() }),
      );
      yield* settle.turn(ledgerTurn({ id: "old-3", finishedAtMs: day10 + 2_000 }));
      yield* settle.turn(
        ledgerTurn({ id: "young", finishedAtMs: 150 * DAY_MS, usage: complete() }),
      );

      expect(yield* ledger.rollup).toEqual({ nextDueMs: 150 * DAY_MS + DAY_MS + 90 * DAY_MS });
      // Nothing more is due, so a second pass changes nothing.
      yield* ledger.rollup;

      const { sql } = yield* FleetDatabase.FleetDatabase;
      expect((yield* readRows).map((row) => row.turn_id)).toEqual(["young"]);
      expect(yield* sql`SELECT * FROM usage_ledger_daily`).toEqual([
        expect.objectContaining({
          day: "1970-01-11",
          account_id: SUBSCRIPTION,
          model: SONNET,
          project_id: "project-1",
          cost_kind: "subscription_equiv",
          turns: 3,
          incomplete_usage_turns: 1,
          uncached_input_tokens: 600,
          cached_input_tokens: 1_200,
          cache_write_tokens: 200,
          output_tokens: 400,
          reasoning_tokens: 100,
          cost_micros: 2 * 4_455,
          partial_cost_turns: 0,
          unpriced_turns: 1,
        }),
      ]);
    }).pipe(Effect.provide(layerTest)),
  );
});
