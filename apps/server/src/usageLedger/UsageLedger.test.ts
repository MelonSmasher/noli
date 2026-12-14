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
    threadId: ThreadId.make("thread-1"),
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

describe("UsageLedger", () => {
  it.effect("writes one row per ended turn, once, even after a restart", () =>
    Effect.gen(function* () {
      const { author } = yield* FleetIdentity.FleetIdentity;
      const ledger = yield* UsageLedger.make;
      const first = ledgerTurn({ id: "turn-a", finishedAtMs: DAY_MS, usage: complete() });

      expect(yield* ledger.record(first)).toBe(true);
      expect(yield* ledger.record(first)).toBe(false);
      // A restarted server sees the same completion again.
      const restarted = yield* UsageLedger.make;
      expect(yield* restarted.record(first)).toBe(false);
      expect(
        yield* restarted.record(
          ledgerTurn({
            id: "turn-b",
            finishedAtMs: DAY_MS,
            usage: complete(),
            accountId: API_KEY,
            accountKind: "claude-api-key",
          }),
        ),
      ).toBe(true);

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
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("keeps partial and unknown costs as such, never as zero", () =>
    Effect.gen(function* () {
      const ledger = yield* UsageLedger.make;
      yield* ledger.record(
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
      yield* ledger.record(
        ledgerTurn({
          id: "turn-2-unpriced",
          finishedAtMs: DAY_MS,
          usage: complete(),
          model: UNPRICED,
        }),
      );
      yield* ledger.record(
        ledgerTurn({
          id: "turn-3-cache",
          finishedAtMs: DAY_MS,
          usage: complete(),
          model: FEED_ONLY,
        }),
      );
      yield* ledger.record(
        ledgerTurn({
          id: "turn-4-unavailable",
          finishedAtMs: DAY_MS,
          accountId: null,
          accountKind: null,
        }),
      );

      const [partial, unpriced, cache, unavailable] = yield* readRows;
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
      expect(unavailable).toMatchObject({
        usage_status: "unavailable",
        uncached_input_tokens: null,
        output_tokens: null,
        cost_micros: null,
        account_id: null,
        cost_kind: null,
      });
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("takes a turn's reported cost from the provider's running session total", () =>
    Effect.gen(function* () {
      const ledger = yield* UsageLedger.make;
      const usd = (amount: number) => ({ amount, currency: "USD" });
      yield* ledger.record(
        ledgerTurn({ id: "turn-1", finishedAtMs: DAY_MS, ordinal: 1, sessionCost: usd(0.5) }),
      );
      yield* ledger.record(
        ledgerTurn({ id: "turn-2", finishedAtMs: DAY_MS, ordinal: 2, sessionCost: usd(0.75) }),
      );
      // Turn 3 was never recorded, so turn 4's share of the total is unknown.
      yield* ledger.record(
        ledgerTurn({ id: "turn-4", finishedAtMs: DAY_MS, ordinal: 4, sessionCost: usd(1) }),
      );

      expect((yield* readRows).map((row) => row.reported_cost)).toEqual([0.5, 0.25, null]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("rolls rows past 90 days into daily totals that match them", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(200 * DAY_MS);
      const ledger = yield* UsageLedger.make;
      const day10 = 10 * DAY_MS;
      yield* ledger.record(
        ledgerTurn({ id: "old-1", finishedAtMs: day10 + 1_000, usage: complete() }),
      );
      yield* ledger.record(
        ledgerTurn({ id: "old-2", finishedAtMs: day10 + 5 * 60 * 60 * 1000, usage: complete() }),
      );
      yield* ledger.record(ledgerTurn({ id: "old-3", finishedAtMs: day10 + 2_000 }));
      yield* ledger.record(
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
