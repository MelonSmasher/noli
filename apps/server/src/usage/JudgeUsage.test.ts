import { expect, it } from "@effect/vitest";
import { ProviderInstanceId, UsageDay } from "@noli/contracts";
import * as Effect from "effect/Effect";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as JudgeUsage from "./JudgeUsage.ts";

const day = UsageDay.make("1970-01-01");

it.effect("keeps each judge call's source, outcome, latency and tokens for the usage page", () =>
  Effect.gen(function* () {
    const usage = yield* JudgeUsage.make;
    const instanceId = ProviderInstanceId.make("claude-work");
    yield* usage.write({
      instanceId,
      accountId: "acct_work",
      model: "claude-haiku-4-5",
      outcome: "opinion",
      latencyMs: 600,
      tokens: {
        uncachedInputTokens: 40,
        cachedInputTokens: 900,
        cacheCreationTokens: 0,
        outputTokens: 12,
        reasoningTokens: 0,
      },
    });
    yield* usage.write({
      instanceId,
      accountId: "acct_work",
      model: "claude-haiku-4-5",
      outcome: "late",
      latencyMs: 1000,
      tokens: undefined,
    });
    yield* usage.write({
      instanceId: undefined,
      accountId: undefined,
      model: undefined,
      outcome: "failed",
      latencyMs: 3,
      tokens: undefined,
    });

    expect(yield* usage.summarize({ sinceDay: day, untilDay: day, timeZone: "UTC" })).toEqual([
      {
        instanceId,
        accountId: "acct_work",
        model: "claude-haiku-4-5",
        calls: 2,
        outcomes: { opinion: 1, late: 1, failed: 0, unreadable: 0 },
        averageLatencyMs: 800,
        maxLatencyMs: 1000,
        callsWithTokens: 1,
        tokens: {
          uncachedInputTokens: 40,
          cachedInputTokens: 900,
          cacheCreationTokens: 0,
          outputTokens: 12,
          reasoningTokens: 0,
        },
      },
      {
        calls: 1,
        outcomes: { opinion: 0, late: 0, failed: 1, unreadable: 0 },
        averageLatencyMs: 3,
        maxLatencyMs: 3,
        callsWithTokens: 0,
        tokens: {
          uncachedInputTokens: 0,
          cachedInputTokens: 0,
          cacheCreationTokens: 0,
          outputTokens: 0,
          reasoningTokens: 0,
        },
      },
    ]);
    const nextDay = UsageDay.make("1970-01-02");
    expect(
      yield* usage.summarize({ sinceDay: nextDay, untilDay: nextDay, timeZone: "UTC" }),
    ).toEqual([]);
  }).pipe(Effect.scoped, Effect.provide(FleetDatabase.layerMemory)),
);
