import { describe, expect, it } from "@effect/vitest";
import {
  NodeId,
  type OrchestrationV2ProviderTurn,
  OrchestrationV2ProviderTurnJson,
  type PriceView,
  ProviderThreadId,
  ProviderTurnId,
  RunAttemptId,
  RunId,
  ThreadId,
  type TurnTokenUsage,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as SqlClient from "effect/sql/SqlClient";
import * as SqlError from "effect/sql/SqlError";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as FleetIdentity from "../fleet/FleetIdentity.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as Prices from "../routing/prices.ts";
import * as UsageLedger from "./UsageLedger.ts";
import * as UsageSettlement from "./UsageSettlement.ts";
import * as UsageSettlementQueue from "./UsageSettlementQueue.ts";

const MODEL = "claude-sonnet-5";
const CARD: PriceView = {
  card: {
    id: `rc_${MODEL}`,
    model: MODEL,
    source: "feed",
    rates: { input: 3, output: 15, cacheRead: null, cacheWrite: null },
  },
  effectiveFromMs: 0,
};
const encodeTurn = Schema.encodeSync(Schema.fromJsonString(OrchestrationV2ProviderTurnJson));

const usage = (outputTokens: number): TurnTokenUsage => ({
  usageScope: "main_agent",
  hasSubagents: false,
  usageStatus: "complete",
  inputTokens: 1_000,
  outputTokens,
});

const unavailable: TurnTokenUsage = {
  usageScope: "main_agent",
  hasSubagents: false,
  usageStatus: "unavailable",
};

const providerTurn = (
  id: string,
  status: OrchestrationV2ProviderTurn["status"],
  turnTokenUsage?: TurnTokenUsage,
): OrchestrationV2ProviderTurn => ({
  id: ProviderTurnId.make(id),
  providerThreadId: ProviderThreadId.make("provider-thread-1"),
  nodeId: NodeId.make("node-1"),
  runAttemptId: null,
  nativeTurnRef: null,
  ordinal: 1,
  status,
  startedAt: DateTime.makeUnsafe(1_000),
  completedAt: status === "running" ? null : DateTime.makeUnsafe(2_000),
  ...(turnTokenUsage === undefined ? {} : { turnTokenUsage }),
  model: MODEL,
});

const layerLedger = UsageLedger.layer.pipe(
  Layer.provideMerge(
    Layer.mergeAll(
      FleetIdentity.layerFromSeed(new Uint8Array(32).fill(5)),
      Layer.succeed(
        Prices.Prices,
        Prices.Prices.of({
          recordedPriceAt: () => Effect.die("unused"),
          priceAt: () => Effect.succeed(CARD),
          setUserPrice: () => Effect.die("unused"),
          status: Effect.die("unused"),
        }),
      ),
    ),
  ),
  Layer.provideMerge(FleetDatabase.layerMemory),
);

const layerAccounts = Layer.succeed(
  AccountStore.AccountStore,
  AccountStore.AccountStore.of({
    list: Effect.succeed([]),
    changes: Stream.empty,
    add: () => Effect.die("unused"),
    update: () => Effect.die("unused"),
    remove: () => Effect.die("unused"),
    reportSignIn: () => Effect.die("unused"),
    noteCredentialReplaced: () => Effect.die("unused"),
    apiKey: () => Effect.die("unused"),
  }),
);

const layerTest = Layer.mergeAll(layerLedger, layerAccounts, SqlitePersistence.layerMemory);

const seedRun = (threadId: string, runId: string) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    yield* sql`
      INSERT INTO orchestration_v2_projection_runs (
        run_id, thread_id, ordinal, provider, status, requested_at, payload_json
      )
      VALUES (
        ${runId}, ${threadId}, 1, 'claudeAgent', 'running', '1970-01-01T00:00:00.000Z',
        ${JSON.stringify({ providerInstanceId: "claude-work", modelSelection: { model: MODEL } })}
      )
    `;
  });

/** What the projection does when it applies a `provider-turn.updated` event. */
const applyTurn = (
  threadId: string,
  runId: string,
  turn: OrchestrationV2ProviderTurn,
  previous: OrchestrationV2ProviderTurn | undefined,
) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    yield* UsageSettlementQueue.queueProviderTurn(sql, {
      threadId: ThreadId.make(threadId),
      runId: RunId.make(runId),
      turn,
      previous:
        previous === undefined
          ? undefined
          : {
              status: previous.status,
              usageJson:
                previous.turnTokenUsage === undefined
                  ? null
                  : JSON.stringify(JSON.parse(encodeTurn(previous)).turnTokenUsage as unknown),
            },
      turnJson: encodeTurn(turn),
      driver: "claudeAgent",
      nowMs: 0,
    });
  });

const queued = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  return yield* sql<{ readonly thread_id: string; readonly seq: number; readonly kind: string }>`
    SELECT thread_id, seq, kind FROM usage_settlement_queue ORDER BY thread_id, seq
  `;
});

const ledgerRows = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  return yield* sql<{ readonly turn_id: string; readonly output_tokens: number | null }>`
    SELECT turn_id, output_tokens FROM usage_ledger_turns ORDER BY turn_id
  `;
});

const totals = (threadId: string) =>
  Effect.gen(function* () {
    const { sql } = yield* FleetDatabase.FleetDatabase;
    return yield* sql<{ readonly turns: number; readonly cost_micros: number | null }>`
      SELECT turns, cost_micros FROM thread_usage_totals WHERE thread_id = ${threadId}
    `;
  });

describe("UsageSettlement", () => {
  it.effect("settles a thread's ended turns once, in order, even when a delivery replays", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-1", "run-1");
      const running = providerTurn("turn-1", "running");
      const ended = providerTurn("turn-1", "completed", usage(100));
      const corrected = providerTurn("turn-1", "completed", usage(200));
      yield* applyTurn("thread-1", "run-1", running, undefined);
      expect(yield* queued).toEqual([]);
      yield* applyTurn("thread-1", "run-1", ended, running);
      // The same terminal state applied again queues nothing more.
      yield* applyTurn("thread-1", "run-1", ended, ended);
      // Usage reported again before settlement updates the waiting fact, and the provisional
      // cost with it.
      yield* applyTurn("thread-1", "run-1", corrected, ended);
      expect(yield* queued).toEqual([{ thread_id: "thread-1", seq: 1, kind: "turn" }]);

      const settlement = yield* UsageSettlement.make;
      const {
        turns: [pending],
      } = yield* settlement.pending(ThreadId.make("thread-1"));
      expect(pending?.turn.turn.turnTokenUsage?.outputTokens).toBe(200);

      const sql = yield* SqlClient.SqlClient;
      const [delivered] = yield* sql<{ readonly payload_json: string }>`
        SELECT payload_json FROM usage_settlement_queue
      `;
      expect(yield* settlement.drain).toEqual({ nextDueMs: null });
      expect(yield* queued).toEqual([]);
      // Acknowledging the turn brought the trigger-kept count of waiting turns back down.
      expect(yield* sql`SELECT turns FROM usage_settlement_detail`).toEqual([{ turns: 0 }]);
      expect(yield* ledgerRows).toEqual([{ turn_id: "turn-1", output_tokens: 200 }]);
      // 1,000 × 3 + 200 × 15 micro-dollars.
      expect(yield* totals("thread-1")).toEqual([{ turns: 1, cost_micros: 6_000 }]);

      // A report after settlement is a warning, never a change to the settled cost.
      yield* applyTurn(
        "thread-1",
        "run-1",
        providerTurn("turn-1", "completed", usage(300)),
        corrected,
      );
      expect(yield* queued).toEqual([{ thread_id: "thread-1", seq: 2, kind: "late_usage" }]);
      yield* settlement.drain;
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      expect(yield* fleet`SELECT turn_id FROM thread_usage_late_reports`).toEqual([
        { turn_id: "turn-1" },
      ]);
      expect(yield* totals("thread-1")).toEqual([{ turns: 1, cost_micros: 6_000 }]);

      // The lane committed in the fleet database and crashed before deleting the fact.
      yield* sql`
        INSERT INTO usage_settlement_queue (thread_id, seq, kind, provider_turn_id, queued_at_ms,
          deadline_ms, payload_json)
        VALUES ('thread-1', 1, 'turn', 'turn-1', 0, 0, ${delivered!.payload_json})
      `;
      // Even with the raw row rolled up, the watermark keeps the replay from counting again.
      yield* fleet`DELETE FROM usage_ledger_turns`;
      yield* settlement.drain;
      expect(yield* queued).toEqual([]);
      expect(yield* totals("thread-1")).toEqual([{ turns: 1, cost_micros: 6_000 }]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("gives up on a fact the ledger keeps refusing without holding up other threads", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-stuck", "run-stuck");
      yield* seedRun("thread-ok", "run-ok");
      const ended = providerTurn("turn-stuck", "completed", usage(100));
      yield* applyTurn("thread-stuck", "run-stuck", ended, providerTurn("turn-stuck", "running"));
      yield* applyTurn(
        "thread-ok",
        "run-ok",
        {
          ...providerTurn("turn-ok", "completed", usage(100)),
          providerThreadId: ProviderThreadId.make("provider-thread-2"),
        },
        providerTurn("turn-ok", "running"),
      );

      const ledger = yield* UsageLedger.UsageLedger;
      const refusing = UsageLedger.UsageLedger.of({
        ...ledger,
        settle: (input) =>
          input.threadId === "thread-stuck" && input.fact.kind === "turn"
            ? Effect.fail(
                new SqlError.SqlError({ reason: new SqlError.LockTimeoutError({ cause: null }) }),
              )
            : ledger.settle(input),
      });
      const settlement = yield* UsageSettlement.make.pipe(
        Effect.provideService(UsageLedger.UsageLedger, refusing),
      );

      // The stuck thread's head waits out its backoff; nothing else may wake the lane sooner.
      expect(yield* settlement.drain).toEqual({ nextDueMs: UsageSettlement.retryDelayMs(1) });
      // 1,000 × 3 + 100 × 15 micro-dollars.
      expect(yield* totals("thread-ok")).toEqual([{ turns: 1, cost_micros: 4_500 }]);
      // An hour of failures keeps the turn's detail: it is retried, never given up on early.
      for (let attempt = 1; attempt < UsageSettlement.MIN_GIVE_UP_ATTEMPTS - 1; attempt++) {
        yield* TestClock.adjust(UsageSettlement.retryDelayMs(attempt));
        yield* settlement.drain;
      }
      expect(yield* queued).toEqual([{ thread_id: "thread-stuck", seq: 1, kind: "turn" }]);
      // A fact still failing after the age limit, and that many failures, loses its detail and
      // settles as a gap.
      yield* TestClock.adjust(UsageSettlement.MAX_FACT_AGE_MS);
      yield* settlement.drain;
      expect(yield* queued).toEqual([{ thread_id: "thread-stuck", seq: 1, kind: "unaccounted" }]);
      yield* TestClock.adjust(UsageSettlement.retryDelayMs(UsageSettlement.MIN_GIVE_UP_ATTEMPTS));
      expect(yield* settlement.drain).toEqual({ nextDueMs: null });
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      expect(
        yield* fleet`SELECT unaccounted_turns FROM thread_usage_watermarks
          WHERE thread_id = 'thread-stuck'`,
      ).toEqual([{ unaccounted_turns: 1 }]);
      expect(yield* totals("thread-stuck")).toEqual([]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("keeps an old turn's detail through a failure on a machine back from a week off", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-1", "run-1");
      yield* applyTurn(
        "thread-1",
        "run-1",
        providerTurn("turn-1", "completed", usage(100)),
        providerTurn("turn-1", "running"),
      );
      // Queued, then the machine was off for longer than the age limit.
      yield* TestClock.setTime(UsageSettlement.MAX_FACT_AGE_MS + 1);
      const ledger = yield* UsageLedger.UsageLedger;
      let failures = 1;
      const flaky = UsageLedger.UsageLedger.of({
        ...ledger,
        settle: (input) =>
          failures-- > 0
            ? Effect.fail(
                new SqlError.SqlError({ reason: new SqlError.LockTimeoutError({ cause: null }) }),
              )
            : ledger.settle(input),
      });
      const settlement = yield* UsageSettlement.make.pipe(
        Effect.provideService(UsageLedger.UsageLedger, flaky),
      );
      yield* settlement.drain;
      expect(yield* queued).toEqual([{ thread_id: "thread-1", seq: 1, kind: "turn" }]);
      yield* TestClock.adjust(UsageSettlement.retryDelayMs(1));
      expect(yield* settlement.drain).toEqual({ nextDueMs: null });
      expect(yield* ledgerRows).toEqual([{ turn_id: "turn-1", output_tokens: 100 }]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("settles a deleted thread's waiting turns, then drops its totals but not history", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-1", "run-1");
      yield* applyTurn(
        "thread-1",
        "run-1",
        providerTurn("turn-1", "completed", usage(100)),
        providerTurn("turn-1", "running"),
      );
      const sql = yield* SqlClient.SqlClient;
      yield* UsageSettlementQueue.queueThreadDeleted(sql, {
        threadId: ThreadId.make("thread-1"),
        nowMs: 0,
      });
      expect((yield* queued).map((row) => row.kind)).toEqual(["turn", "thread_deleted"]);
      // The deletion commits with its fact, so every fact of the thread is delivered after it.
      yield* sql`
        INSERT INTO orchestration_v2_projection_threads (
          thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
          created_at, updated_at, deleted_at, payload_json
        )
        VALUES (
          'thread-1', 'project-1', 'Deleted', 'claudeAgent', 'full-access', 'default',
          '1970-01-01T00:00:00.000Z', '1970-01-01T00:00:00.000Z', '1970-01-01T00:00:00.000Z',
          '{"deletedAt":"1970-01-01T00:00:00.000Z"}'
        )
      `;

      yield* (yield* UsageSettlement.make).drain;
      expect(yield* queued).toEqual([]);
      expect(yield* sql`SELECT * FROM usage_settlement_sequences`).toEqual([]);
      // The waiting turn went to the ledger alone; no thread accounting was ever written.
      expect(yield* ledgerRows).toEqual([{ turn_id: "turn-1", output_tokens: 100 }]);
      expect(yield* totals("thread-1")).toEqual([]);
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      expect(yield* fleet`SELECT * FROM thread_usage_watermarks`).toEqual([]);
      expect(yield* fleet`SELECT * FROM provider_session_cost_baselines`).toEqual([]);
    }).pipe(Effect.provide(layerTest)),
  );

  // The provider reports again after the lane read the fact, before it acknowledges it.
  const deliverRacing = (
    report: ReturnType<typeof applyTurn>,
    during: UsageLedger.SettlementFact["kind"] = "turn",
  ) =>
    Effect.gen(function* () {
      const ledger = yield* UsageLedger.UsageLedger;
      const sql = yield* SqlClient.SqlClient;
      let reported = false;
      const racing = UsageLedger.UsageLedger.of({
        ...ledger,
        settle: (input) =>
          ledger.settle(input).pipe(
            Effect.tap(() => {
              if (input.fact.kind !== during || reported) return Effect.void;
              reported = true;
              return report;
            }),
            Effect.provideService(SqlClient.SqlClient, sql),
          ),
      });
      const settlement = yield* UsageSettlement.make.pipe(
        Effect.provideService(UsageLedger.UsageLedger, racing),
      );
      expect(yield* settlement.drain).toEqual({ nextDueMs: null });
      expect(yield* queued).toEqual([]);
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      return yield* fleet`SELECT turn_id FROM thread_usage_late_reports`;
    });

  it.effect("keeps a cost settled as delivered when usage changes during delivery", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-1", "run-1");
      const ended = providerTurn("turn-1", "completed", usage(100));
      yield* applyTurn("thread-1", "run-1", ended, providerTurn("turn-1", "running"));
      const lateReports = yield* deliverRacing(
        applyTurn("thread-1", "run-1", providerTurn("turn-1", "completed", usage(200)), ended),
      );
      expect(yield* ledgerRows).toEqual([{ turn_id: "turn-1", output_tokens: 100 }]);
      expect(lateReports).toEqual([{ turn_id: "turn-1" }]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("reports nothing late for a reopen during delivery that kept its usage", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-1", "run-1");
      const running = providerTurn("turn-1", "running");
      yield* applyTurn(
        "thread-1",
        "run-1",
        providerTurn("turn-1", "completed", usage(100)),
        running,
      );
      // Reopened and ended later with the same counts: the fact changed, its usage did not.
      const reended = {
        ...providerTurn("turn-1", "completed", usage(100)),
        completedAt: DateTime.makeUnsafe(3_000),
      };
      const lateReports = yield* deliverRacing(applyTurn("thread-1", "run-1", reended, running));
      expect(yield* ledgerRows).toEqual([{ turn_id: "turn-1", output_tokens: 100 }]);
      expect(lateReports).toEqual([]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("reports nothing late for a reopen during delivery that lost its usage", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-1", "run-1");
      const running = providerTurn("turn-1", "running");
      yield* applyTurn(
        "thread-1",
        "run-1",
        providerTurn("turn-1", "completed", unavailable),
        running,
      );
      const lateReports = yield* deliverRacing(
        applyTurn("thread-1", "run-1", providerTurn("turn-1", "completed"), running),
      );
      expect(lateReports).toEqual([]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("compares a late report updated while it was delivered", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-1", "run-1");
      const settled = providerTurn("turn-1", "completed", usage(100));
      yield* applyTurn("thread-1", "run-1", settled, providerTurn("turn-1", "running"));
      expect(yield* (yield* UsageSettlement.make).drain).toEqual({ nextDueMs: null });
      // The projection lost the usage on a reopen; the settled counts come again as a late report.
      yield* applyTurn("thread-1", "run-1", settled, providerTurn("turn-1", "completed"));
      // While that no-news report is delivered, the provider reports different counts.
      const lateReports = yield* deliverRacing(
        applyTurn("thread-1", "run-1", providerTurn("turn-1", "completed", usage(200)), settled),
        "late_usage",
      );
      expect(lateReports).toEqual([{ turn_id: "turn-1" }]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect(
    "prices a native child that reports no model at its own selection, not its parent's",
    () =>
      Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient;
        yield* seedRun("parent-1", "run-1");
        // The child runs under its parent's run; its own thread selects another model.
        yield* sql`
        INSERT INTO orchestration_v2_projection_threads (
          thread_id, project_id, title, default_provider, provider_instance_id, runtime_mode,
          interaction_mode, created_at, updated_at, payload_json
        )
        VALUES (
          'child-1', 'project-1', 'Child', 'codex', 'codex-work', 'full-access', 'default',
          '1970-01-01T00:00:00.000Z', '1970-01-01T00:00:00.000Z',
          ${JSON.stringify({ modelSelection: { model: "gpt-6.3-astra" } })}
        )
      `;
        const { model: _reported, ...unnamed } = providerTurn("turn-c", "completed", usage(100));
        yield* applyTurn("child-1", "run-1", unnamed, providerTurn("turn-c", "running"));
        // A child whose thread is unknown stays unpriced rather than taking the parent's price.
        const { model: _also, ...orphan } = providerTurn("turn-o", "completed", usage(100));
        yield* applyTurn("orphan-1", "run-1", orphan, providerTurn("turn-o", "running"));
        expect(
          yield* sql`
          SELECT thread_id, json_extract(payload_json, '$.requestedModel') AS requested
          FROM usage_settlement_queue ORDER BY thread_id
        `,
        ).toEqual([
          { thread_id: "child-1", requested: "gpt-6.3-astra" },
          { thread_id: "orphan-1", requested: UsageSettlementQueue.UNKNOWN_MODEL },
        ]);
        // Settled, an unknown model keeps a non-empty model, which fleet usage requires.
        expect(yield* (yield* UsageSettlement.make).drain).toEqual({ nextDueMs: null });
        const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
        // ...and stays unpriced, whatever card a price list might hold for the placeholder.
        expect(
          yield* fleet`SELECT turn_id, model, cost_micros IS NULL AS unpriced
            FROM usage_ledger_turns ORDER BY turn_id`,
        ).toEqual([
          { turn_id: "turn-c", model: "gpt-6.3-astra", unpriced: 0 },
          { turn_id: "turn-o", model: UsageSettlementQueue.UNKNOWN_MODEL, unpriced: 1 },
        ]);
      }).pipe(Effect.provide(layerTest)),
  );

  it.effect("bills each turn to the account it ran on across a steering restart", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      const routed = "00000000-0000-4000-8000-00000000000a";
      const pinned = "00000000-0000-4000-8000-00000000000b";
      // Routed to one account, then restarted on another: the run keeps its first route.
      // The interrupted turn's attempt ran on the routed account. The restart resumed the same
      // session on the new account, rewriting the provider thread in place, before it ended.
      yield* sql`
        INSERT INTO orchestration_v2_projection_provider_threads (
          provider_thread_id, provider, status, updated_at, payload_json
        )
        VALUES (
          'provider-thread-1', 'codex', 'running', '1970-01-01T00:00:00.000Z',
          ${JSON.stringify({ providerInstanceId: `account-${pinned}` })}
        )
      `;
      yield* sql`
        INSERT INTO orchestration_v2_projection_run_attempts (
          attempt_id, thread_id, run_id, attempt_ordinal, root_node_id, provider,
          provider_thread_id, status, payload_json
        )
        VALUES (
          'attempt-1', 'thread-1', 'run-thread-1', 1, 'node-1', 'codex', 'provider-thread-1',
          'interrupted', ${JSON.stringify({ providerInstanceId: `account-${routed}` })}
        )
      `;
      // Restarted onto another account, and onto the machine's own sign-in.
      for (const [thread, instance, providerThread] of [
        ["thread-1", `account-${pinned}`, "provider-thread-1"],
        ["thread-2", `account-${pinned}`, "provider-thread-2"],
        ["thread-3", "codex-local", "provider-thread-3"],
      ] as const) {
        yield* sql`
          INSERT INTO orchestration_v2_projection_runs (
            run_id, thread_id, ordinal, provider, status, requested_at, payload_json
          )
          VALUES (
            ${`run-${thread}`}, ${thread}, 1, 'codex', 'running', '1970-01-01T00:00:00.000Z',
            ${JSON.stringify({
              providerInstanceId: instance,
              modelSelection: { model: MODEL },
              accountRoute: { accountId: routed, accountKind: "codex" },
              // Thread 1's run has moved on to the restart's attempt; thread 2's has not.
              activeAttemptId:
                thread === "thread-1" ? "attempt-2" : thread === "thread-2" ? "attempt-x" : null,
            })}
          )
        `;
        // The interrupted turn reports no model of its own, as Codex can.
        const { model: _model, ...unnamed } = providerTurn(
          `turn-${thread}`,
          "completed",
          usage(100),
        );
        const ended = {
          ...(thread !== "thread-3"
            ? unnamed
            : providerTurn(`turn-${thread}`, "completed", usage(100))),
          providerThreadId: ProviderThreadId.make(providerThread),
          runAttemptId:
            thread === "thread-1"
              ? RunAttemptId.make("attempt-1")
              : thread === "thread-2"
                ? RunAttemptId.make("attempt-x")
                : null,
        };
        yield* applyTurn(thread, `run-${thread}`, ended, {
          ...ended,
          status: "running",
          completedAt: null,
        });
      }
      // The run now selects another attempt's model, which the interrupted turn may not have run.
      expect(
        yield* sql`
          SELECT thread_id, json_extract(payload_json, '$.requestedModel') AS requested
          FROM usage_settlement_queue ORDER BY thread_id
        `,
      ).toEqual([
        { thread_id: "thread-1", requested: UsageSettlementQueue.UNKNOWN_MODEL },
        { thread_id: "thread-2", requested: MODEL },
        { thread_id: "thread-3", requested: MODEL },
      ]);
      expect(yield* (yield* UsageSettlement.make).drain).toEqual({ nextDueMs: null });
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      // The interrupted turn keeps its account and the kind pinned when it was routed (the account
      // is gone from the store); turns on the new instances keep neither.
      expect(
        yield* fleet`SELECT thread_id, account_id, cost_kind, cost_micros IS NULL AS unpriced
          FROM usage_ledger_turns ORDER BY thread_id`,
      ).toEqual([
        // Its model unknown, the interrupted turn stays unpriced.
        { thread_id: "thread-1", account_id: routed, cost_kind: "subscription_equiv", unpriced: 1 },
        { thread_id: "thread-2", account_id: pinned, cost_kind: null, unpriced: 0 },
        { thread_id: "thread-3", account_id: null, cost_kind: null, unpriced: 0 },
      ]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("merges a thread's waiting gaps while the ledger refuses writes", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      yield* sql`
        INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms,
          attempts, payload_json)
        VALUES ('thread-1', 1, 'turn', 0, 0, ${UsageSettlement.MIN_GIVE_UP_ATTEMPTS - 1}, '{}'),
          ('thread-1', 2, 'unaccounted', 0, 0, 0, NULL),
          ('thread-1', 3, 'unaccounted', 0, 0, 0, '{"turns":4}')
      `;
      // The head has failed for longer than the age limit, so it gives up: the thread has a new
      // gap, and its gaps behind the head merge.
      yield* TestClock.setTime(UsageSettlement.MAX_FACT_AGE_MS);
      const ledger = yield* UsageLedger.UsageLedger;
      const refusing = UsageLedger.UsageLedger.of({
        ...ledger,
        settle: () =>
          Effect.fail(
            new SqlError.SqlError({ reason: new SqlError.LockTimeoutError({ cause: null }) }),
          ),
      });
      yield* (yield* UsageSettlement.make.pipe(
        Effect.provideService(UsageLedger.UsageLedger, refusing),
      )).drain;
      expect(
        yield* sql`SELECT seq, kind, payload_json FROM usage_settlement_queue ORDER BY seq`,
      ).toEqual([
        { seq: 1, kind: "unaccounted", payload_json: null },
        { seq: 2, kind: "unaccounted", payload_json: '{"turns":5}' },
      ]);

      yield* TestClock.adjust(UsageSettlement.retryDelayMs(UsageSettlement.MIN_GIVE_UP_ATTEMPTS));
      yield* (yield* UsageSettlement.make).drain;
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      expect(yield* fleet`SELECT unaccounted_turns FROM thread_usage_watermarks`).toEqual([
        { unaccounted_turns: 6 },
      ]);
      expect(
        yield* fleet`SELECT value FROM usage_ledger_meta WHERE key = 'unaccounted_turns'`,
      ).toEqual([{ value: 6 }]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("bills a turn that ends after its thread's deletion without its thread's totals", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-1", "run-1");
      const sql = yield* SqlClient.SqlClient;
      yield* UsageSettlementQueue.queueThreadDeleted(sql, {
        threadId: ThreadId.make("thread-1"),
        nowMs: 0,
      });
      yield* sql`
        INSERT INTO orchestration_v2_projection_threads (
          thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
          created_at, updated_at, deleted_at, payload_json
        )
        VALUES (
          'thread-1', 'project-1', 'Deleted', 'claudeAgent', 'full-access', 'default',
          '1970-01-01T00:00:00.000Z', '1970-01-01T00:00:00.000Z', '1970-01-01T00:00:00.000Z',
          '{"deletedAt":"1970-01-01T00:00:00.000Z"}'
        )
      `;
      // The run was still going when the thread was deleted; its turn ends afterwards.
      yield* applyTurn(
        "thread-1",
        "run-1",
        providerTurn("turn-1", "interrupted", usage(100)),
        providerTurn("turn-1", "running"),
      );
      // A turn that had ended before the deletion reports again: its late report is dropped.
      yield* applyTurn(
        "thread-1",
        "run-1",
        providerTurn("turn-0", "completed", usage(300)),
        providerTurn("turn-0", "completed", usage(100)),
      );
      expect((yield* queued).map((row) => row.kind)).toEqual([
        "thread_deleted",
        "turn",
        "late_usage",
      ]);
      yield* (yield* UsageSettlement.make).drain;
      expect(yield* queued).toEqual([]);
      // Billed, so the machine's ledger and the Usage page keep it; the thread's accounting is gone.
      expect(yield* ledgerRows).toEqual([{ turn_id: "turn-1", output_tokens: 100 }]);
      expect(yield* totals("thread-1")).toEqual([]);
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      expect(yield* fleet`SELECT * FROM thread_usage_watermarks`).toEqual([]);
      expect(yield* fleet`SELECT * FROM provider_session_cost_baselines`).toEqual([]);
      expect(yield* fleet`SELECT * FROM thread_usage_late_reports`).toEqual([]);
      expect(yield* sql`SELECT * FROM usage_settlement_sequences`).toEqual([]);

      // A gap of the deleted thread (a turn given up on) counts for the machine only.
      yield* sql`
        INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms)
        VALUES ('thread-1', 10, 'unaccounted', 0, 0)
      `;
      yield* (yield* UsageSettlement.make).drain;
      expect(yield* fleet`SELECT * FROM thread_usage_watermarks`).toEqual([]);
      expect(
        yield* fleet`SELECT value FROM usage_ledger_meta WHERE key = 'unaccounted_turns'`,
      ).toEqual([{ value: 1 }]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("turns usage changed before a crash's acknowledgement into one late report", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-1", "run-1");
      const ended = providerTurn("turn-1", "completed", usage(100));
      yield* applyTurn("thread-1", "run-1", ended, providerTurn("turn-1", "running"));
      const sql = yield* SqlClient.SqlClient;
      const [delivered] = yield* sql<{ readonly payload_json: string }>`
        SELECT payload_json FROM usage_settlement_queue
      `;
      yield* (yield* UsageSettlement.make).drain;
      // The ledger committed, the provider reported again, and the lane crashed before deleting
      // the fact: the restarted lane reads the corrected payload under the same sequence.
      yield* sql`
        INSERT INTO usage_settlement_queue (thread_id, seq, kind, provider_turn_id, queued_at_ms,
          deadline_ms, payload_json)
        VALUES ('thread-1', 1, 'turn', 'turn-1', 0, 0,
          json_set(${delivered!.payload_json}, '$.turn.turnTokenUsage.outputTokens', 300))
      `;
      yield* (yield* UsageSettlement.make).drain;
      expect(yield* queued).toEqual([]);
      expect(yield* totals("thread-1")).toEqual([{ turns: 1, cost_micros: 4_500 }]);
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      expect(yield* fleet`SELECT turn_id FROM thread_usage_late_reports`).toEqual([
        { turn_id: "turn-1" },
      ]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("never merges gaps into a head the ledger may already hold", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      // Seq 1 settled before a crash left it queued; seqs 2 and 3 were given up on since.
      yield* sql`
        INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms,
          attempts, payload_json)
        VALUES ('thread-1', 1, 'turn', 0, 0, ${UsageSettlement.MIN_GIVE_UP_ATTEMPTS - 1}, '{}'),
          ('thread-1', 2, 'unaccounted', 0, 0, 0, NULL),
          ('thread-1', 3, 'unaccounted', 0, 0, 0, '{"turns":2}')
      `;
      yield* TestClock.setTime(UsageSettlement.MAX_FACT_AGE_MS);
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      yield* fleet`
        INSERT INTO thread_usage_watermarks (thread_id, last_seq, unaccounted_turns)
        VALUES ('thread-1', 1, 1)
      `;
      const ledger = yield* UsageLedger.UsageLedger;
      const refusing = UsageLedger.UsageLedger.of({
        ...ledger,
        settle: () =>
          Effect.fail(
            new SqlError.SqlError({ reason: new SqlError.LockTimeoutError({ cause: null }) }),
          ),
      });
      yield* (yield* UsageSettlement.make.pipe(
        Effect.provideService(UsageLedger.UsageLedger, refusing),
      )).drain;
      expect(yield* sql`SELECT seq, payload_json FROM usage_settlement_queue ORDER BY seq`).toEqual(
        [
          { seq: 1, payload_json: null },
          { seq: 2, payload_json: '{"turns":3}' },
        ],
      );

      yield* TestClock.adjust(UsageSettlement.retryDelayMs(UsageSettlement.MIN_GIVE_UP_ATTEMPTS));
      yield* (yield* UsageSettlement.make).drain;
      expect(yield* fleet`SELECT unaccounted_turns FROM thread_usage_watermarks`).toEqual([
        { unaccounted_turns: 4 },
      ]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("drains a long backlog of one thread in batches", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      // More facts than one batch, all for one thread, as after a long fleet outage.
      // Queued as the projection queues them: only the first is due; the rest wait behind it,
      // and each acknowledgement makes the next due, across passes of 64.
      for (let seq = 1; seq <= 150; seq++) {
        yield* sql`
          INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms)
          VALUES (
            'thread-1', ${seq}, 'unaccounted', 0,
            ${seq === 1 ? 0 : UsageSettlementQueue.QUEUED_BEHIND_MS}
          )
        `;
      }
      expect(yield* (yield* UsageSettlement.make).drain).toEqual({ nextDueMs: null });
      expect(yield* queued).toEqual([]);
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      expect(yield* fleet`SELECT last_seq, unaccounted_turns FROM thread_usage_watermarks`).toEqual(
        [{ last_seq: 150, unaccounted_turns: 150 }],
      );
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("settles the corrected usage of a fact corrected while it waited its turn", () =>
    Effect.gen(function* () {
      yield* seedRun("thread-1", "run-1");
      const first = providerTurn("turn-1", "completed", usage(100));
      const second = providerTurn("turn-2", "completed", usage(100));
      yield* applyTurn("thread-1", "run-1", first, providerTurn("turn-1", "running"));
      yield* applyTurn("thread-1", "run-1", second, providerTurn("turn-2", "running"));
      const ledger = yield* UsageLedger.UsageLedger;
      const sql = yield* SqlClient.SqlClient;
      // The second turn reports again while the first is being delivered.
      const racing = UsageLedger.UsageLedger.of({
        ...ledger,
        settle: (input) =>
          ledger.settle(input).pipe(
            Effect.tap(() =>
              input.seq === 1
                ? applyTurn(
                    "thread-1",
                    "run-1",
                    providerTurn("turn-2", "completed", usage(300)),
                    second,
                  )
                : Effect.void,
            ),
            Effect.provideService(SqlClient.SqlClient, sql),
          ),
      });
      yield* (yield* UsageSettlement.make.pipe(
        Effect.provideService(UsageLedger.UsageLedger, racing),
      )).drain;
      expect(yield* queued).toEqual([]);
      expect(yield* ledgerRows).toEqual([
        { turn_id: "turn-1", output_tokens: 100 },
        { turn_id: "turn-2", output_tokens: 300 },
      ]);
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      expect(yield* fleet`SELECT * FROM thread_usage_late_reports`).toEqual([]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("settles a healthy thread beside a blocked one with a long backlog", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      // Late reports, which the backlog bound neither merges nor truncates.
      for (let seq = 1; seq <= 100; seq++) {
        yield* sql`
          INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms,
            payload_json)
          VALUES (
            'thread-blocked', ${seq}, 'late_usage', 0,
            ${seq === 1 ? 0 : UsageSettlementQueue.QUEUED_BEHIND_MS}, '{"observedAtMs":0}'
          )
        `;
      }
      yield* sql`
        INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms)
        VALUES ('thread-healthy', 1, 'unaccounted', 0, 0)
      `;
      const ledger = yield* UsageLedger.UsageLedger;
      const refusing = UsageLedger.UsageLedger.of({
        ...ledger,
        settle: (input) =>
          input.threadId === "thread-blocked"
            ? Effect.fail(
                new SqlError.SqlError({ reason: new SqlError.LockTimeoutError({ cause: null }) }),
              )
            : ledger.settle(input),
      });
      const settlement = yield* UsageSettlement.make.pipe(
        Effect.provideService(UsageLedger.UsageLedger, refusing),
      );
      // The blocked thread is tried once and waits out its backoff; its backlog is never tried.
      expect(yield* settlement.drain).toEqual({ nextDueMs: UsageSettlement.retryDelayMs(1) });
      expect((yield* queued).filter((row) => row.thread_id === "thread-blocked")).toHaveLength(100);
      const { sql: fleet } = yield* FleetDatabase.FleetDatabase;
      expect(
        yield* fleet`SELECT thread_id FROM thread_usage_watermarks ORDER BY thread_id`,
      ).toEqual([{ thread_id: "thread-healthy" }]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("returns from a drain whose failures each outlast the backoff", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      for (const threadId of ["thread-a", "thread-b", "thread-c"]) {
        yield* sql`
          INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms)
          VALUES (${threadId}, 1, 'unaccounted', 0, 0)
        `;
      }
      const ledger = yield* UsageLedger.UsageLedger;
      // Another process holds the fleet database: every write waits past the longest backoff.
      const locked = UsageLedger.UsageLedger.of({
        ...ledger,
        settle: () =>
          TestClock.adjust(Duration.minutes(11)).pipe(
            Effect.andThen(
              Effect.fail(
                new SqlError.SqlError({ reason: new SqlError.LockTimeoutError({ cause: null }) }),
              ),
            ),
          ),
      });
      const settlement = yield* UsageSettlement.make.pipe(
        Effect.provideService(UsageLedger.UsageLedger, locked),
      );
      const { nextDueMs } = yield* settlement.drain;
      expect(nextDueMs).not.toBeNull();
      expect(yield* queued).toHaveLength(3);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("makes due at start a first fact left waiting behind one that is gone", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      yield* sql`
        INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms)
        VALUES (
          'thread-1', 2, 'unaccounted', ${Number.MAX_SAFE_INTEGER},
          ${UsageSettlementQueue.QUEUED_BEHIND_MS}
        )
      `;
      // Its queue time is ahead of the clock, as after the clock was stepped back: still due now.
      // Building the lane repairs it, as a server start does.
      expect(yield* (yield* UsageSettlement.make).drain).toEqual({ nextDueMs: null });
      expect(yield* queued).toEqual([]);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("bounds the backlog that grows behind a head waiting out its backoff", () =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      yield* sql`
        INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms,
          payload_json)
        VALUES ('thread-1', 1, 'late_usage', 0, 0, '{"observedAtMs":0}')
      `;
      const ledger = yield* UsageLedger.UsageLedger;
      const refusing = UsageLedger.UsageLedger.of({
        ...ledger,
        settle: () =>
          Effect.fail(
            new SqlError.SqlError({ reason: new SqlError.LockTimeoutError({ cause: null }) }),
          ),
      });
      const settlement = yield* UsageSettlement.make.pipe(
        Effect.provideService(UsageLedger.UsageLedger, refusing),
      );
      yield* settlement.drain;
      // Turns keep ending behind the waiting head; none of them fails a delivery.
      yield* sql`
        WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i + 1 FROM n WHERE i < 10006)
        INSERT INTO usage_settlement_queue (thread_id, seq, kind, queued_at_ms, deadline_ms,
          payload_json)
        SELECT 'thread-1', i, 'turn', i, ${UsageSettlementQueue.QUEUED_BEHIND_MS}, '{}' FROM n
      `;
      // A wake before the head's retry is due still bounds the detail, and leaves the head be.
      expect(yield* settlement.drain).toEqual({ nextDueMs: UsageSettlement.retryDelayMs(1) });
      const [detail] = yield* sql<{ readonly turns: number }>`
        SELECT count(*) AS turns FROM usage_settlement_queue WHERE kind = 'turn'
      `;
      expect(detail?.turns).toBe(UsageSettlement.MAX_DETAILED_BACKLOG);
      // The bound reads the trigger-kept count, which must follow inserts and trims exactly.
      expect(yield* sql`SELECT turns FROM usage_settlement_detail`).toEqual([
        { turns: UsageSettlement.MAX_DETAILED_BACKLOG },
      ]);
      expect(yield* sql`SELECT attempts FROM usage_settlement_queue WHERE seq = 1`).toEqual([
        { attempts: 1 },
      ]);
    }).pipe(Effect.provide(layerTest)),
  );
});
