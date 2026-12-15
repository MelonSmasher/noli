import { describe, expect, it } from "@effect/vitest";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

import Migration0009 from "./009_UsageLedger.ts";
import Migration0017 from "./017_ThreadUsageTotals.ts";

const row = (fields: {
  readonly turnId: string;
  readonly threadId: string;
  readonly providerThreadId: string;
  readonly ordinal: number;
  readonly finishedAtMs: number;
  readonly costMicros: number | null;
  readonly costKind: "api_estimate" | "subscription_equiv" | null;
  readonly sessionCost: number | null;
}) => ({
  turn_id: fields.turnId,
  origin_author: "author",
  thread_id: fields.threadId,
  run_id: `run-${fields.turnId}`,
  project_id: null,
  provider_thread_id: fields.providerThreadId,
  turn_ordinal: fields.ordinal,
  account_id: null,
  driver: "codex",
  provider_instance_id: "codex",
  model: "gpt-6.3-astra",
  models_json: null,
  status: "completed",
  started_at_ms: null,
  finished_at_ms: fields.finishedAtMs,
  uncached_input_tokens: 100,
  cached_input_tokens: 0,
  cache_write_tokens: 0,
  output_tokens: 10,
  reasoning_tokens: null,
  usage_status: "complete",
  reported_cost: null,
  reported_currency: fields.sessionCost === null ? null : "USD",
  reported_session_cost: fields.sessionCost,
  cost_micros: fields.costMicros,
  cost_partial: 0,
  price_card_id: null,
  cost_kind: fields.costKind,
  recorded_at_ms: fields.finishedAtMs,
});

describe("017_ThreadUsageTotals", () => {
  it.effect("backfills a populated ledger, including an ordinal a provider reused", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      yield* Migration0009;
      const rows = [
        row({
          turnId: "a-1",
          threadId: "thread-a",
          providerThreadId: "pt-a",
          ordinal: 1,
          finishedAtMs: 5_000,
          costMicros: 1_000,
          costKind: "api_estimate",
          sessionCost: 0.5,
        }),
        // Two rows share the provider thread's highest ordinal, as after a provider restart.
        row({
          turnId: "a-2",
          threadId: "thread-a",
          providerThreadId: "pt-a",
          ordinal: 2,
          finishedAtMs: 6_000,
          costMicros: 2_000,
          costKind: "api_estimate",
          sessionCost: 0.75,
        }),
        row({
          turnId: "a-2-again",
          threadId: "thread-a",
          providerThreadId: "pt-a",
          ordinal: 2,
          finishedAtMs: 7_000,
          costMicros: null,
          costKind: null,
          sessionCost: 0.8,
        }),
        row({
          turnId: "b-1",
          threadId: "thread-b",
          providerThreadId: "pt-b",
          ordinal: 1,
          finishedAtMs: 3_000,
          costMicros: 500,
          costKind: "subscription_equiv",
          sessionCost: null,
        }),
      ];
      for (const fields of rows) {
        yield* sql`INSERT INTO usage_ledger_turns ${sql.insert(fields)}`;
      }

      yield* Migration0017;

      expect(
        yield* sql`SELECT thread_id, kind, turns, cost_micros, partial_turns, unpriced_turns
          FROM thread_usage_totals ORDER BY thread_id, kind`,
      ).toEqual([
        {
          thread_id: "thread-a",
          kind: "api_estimate",
          turns: 2,
          cost_micros: 3_000,
          partial_turns: 0,
          unpriced_turns: 0,
        },
        {
          thread_id: "thread-a",
          kind: "unclassified",
          turns: 1,
          cost_micros: null,
          partial_turns: 0,
          unpriced_turns: 1,
        },
        {
          thread_id: "thread-b",
          kind: "subscription_equiv",
          turns: 1,
          cost_micros: 500,
          partial_turns: 0,
          unpriced_turns: 0,
        },
      ]);
      // One baseline for the provider thread: its highest ordinal, the later of the duplicates.
      expect(
        yield* sql`SELECT provider_thread_id, turn_ordinal, session_cost
          FROM provider_session_cost_baselines`,
      ).toEqual([{ provider_thread_id: "pt-a", turn_ordinal: 2, session_cost: 0.8 }]);
      expect(
        yield* sql`SELECT value FROM usage_ledger_meta WHERE key = 'thread_history_from_ms'`,
      ).toEqual([{ value: 3_000 }]);
    }).pipe(Effect.provide(NodeSqliteClient.layer({ filename: ":memory:" }))),
  );
});
