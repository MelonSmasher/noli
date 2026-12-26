import * as NodeServices from "@effect/platform-node/NodeServices";
import { it } from "@effect/vitest";
import {
  AccountId,
  accountInstanceId,
  type ModelSelection,
  ProviderDriverKind,
  ProviderInstanceId,
  TextGenerationError,
  type UsageTokenTotals,
} from "@noli/contracts";
import type { ProviderInstance } from "@noli/provider-core/server/driver";
import * as TextGenerationOperations from "@noli/provider-core/server/textGenerationOperations";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as TestClock from "effect/testing/TestClock";
import { describe, expect } from "vite-plus/test";

import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";
import * as JudgeUsage from "../usage/JudgeUsage.ts";
import * as AccountResolver from "./AccountResolver.ts";
import * as Judge from "./Judge.ts";

const codexAccount = accountInstanceId(AccountId.make("00000000-0000-4000-8000-000000000001"));
const Effort = Schema.Struct({ effort: Schema.Literals(["low", "high"]) });

/** A registered instance of `driver`; the judge reads only its driver. */
const instanceOf = (instanceId: ProviderInstanceId, driver: string): ProviderInstance => ({
  instanceId,
  driverKind: ProviderDriverKind.make(driver),
  displayName: undefined,
  enabled: true,
  continuationIdentity: {
    driverKind: ProviderDriverKind.make(driver),
    continuationKey: instanceId,
  },
  get snapshot(): never {
    throw new Error("The judge must not read a provider snapshot.");
  },
  get orchestrationAdapter(): never {
    throw new Error("The judge must not start an adapter session.");
  },
  get textGeneration(): never {
    throw new Error("The judge asks through text generation.");
  },
});

/** A source whose warm session reports `tokens` with each answer. */
const withTokens = (
  textGeneration: TextGeneration.TextGeneration["Service"],
  tokens: UsageTokenTotals | undefined,
): TextGeneration.TextGeneration["Service"] =>
  tokens === undefined
    ? textGeneration
    : {
        ...textGeneration,
        judge: (input) =>
          Effect.map(textGeneration.judge(input), (answer) => ({ ...answer, tokens })),
      };

const layerJudge = (
  runner: TextGenerationOperations.Runner,
  settings: Parameters<typeof ServerSettings.layerTest>[0] = {},
  usage: {
    readonly calls?: Array<JudgeUsage.JudgeCallRecord>;
    readonly tokens?: UsageTokenTotals;
    /** Every account of the first judge is at its limit. */
    readonly firstOut?: boolean;
  } = {},
) =>
  Judge.layer.pipe(
    Layer.provide(
      Layer.mergeAll(
        ServerSettings.layerTest(settings),
        Layer.succeed(
          TextGeneration.TextGeneration,
          withTokens(TextGenerationOperations.fromRunner("FakeJudge", runner), usage.tokens),
        ),
        // "Any Codex account" is this one account; every other selection passes through.
        Layer.succeed(
          AccountResolver.AccountResolver,
          AccountResolver.AccountResolver.of({
            resolve: ({ selection }) =>
              Effect.succeed({
                selection:
                  selection.instanceId === "codex"
                    ? { ...selection, instanceId: codexAccount }
                    : selection,
                ...(usage.firstOut === true && selection.model === "first"
                  ? {
                      route: {
                        requestedInstanceId: selection.instanceId,
                        accountId: AccountId.make("00000000-0000-4000-8000-000000000001"),
                        schedule: "your_order" as const,
                        reason: "soonest_available" as const,
                        skipped: [],
                      },
                    }
                  : {}),
              }),
          }),
        ),
        // Each instance id names its driver, as `claudeAgent-work` does.
        // oxlint-disable-next-line noli/no-mock-soup-in-tests -- the judge reads only an instance's driver; building real drivers would test the registry, not the deadline.
        Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
          getInstance: (instanceId) =>
            Effect.succeed(
              instanceId === codexAccount
                ? instanceOf(instanceId, "codex")
                : instanceOf(instanceId, instanceId.split("-")[0] ?? instanceId),
            ),
        }),
        NodeServices.layer,
        JudgeUsage.layerTest(usage.calls),
      ),
    ),
  );

const ask = (
  runner: TextGenerationOperations.Runner,
  settings?: Parameters<typeof ServerSettings.layerTest>[0],
  budget: Duration.Duration = Duration.seconds(20),
  usage?: Parameters<typeof layerJudge>[2],
) =>
  Effect.gen(function* () {
    const judge = yield* Judge.Judge;
    return yield* judge.ask({
      system: 'Rate the effort the task needs. Return JSON: {"effort": "low" | "high"}.',
      prompt: "Rename one variable.",
      outputSchema: Effort,
      budget,
    });
  }).pipe(Effect.provide(layerJudge(runner, settings, usage)));

/** A source that answers `text` at once, recording each request. */
const replying =
  (
    text: string,
    seen: Array<TextGenerationOperations.Request<Schema.Top>> = [],
  ): TextGenerationOperations.Runner =>
  (request) =>
    Effect.suspend(() => {
      seen.push(request);
      return TextGenerationOperations.decodeJsonReply(request, "FakeJudge", text);
    });

const judgeOn = (instanceId: string): Parameters<typeof ServerSettings.layerTest>[0] => ({
  accountRouting: {
    roles: { judge: { instanceId: ProviderInstanceId.make(instanceId), model: "model" } },
  },
});

it.effect("returns the opinion that arrives within the deadline", () =>
  Effect.gen(function* () {
    const seen: Array<TextGenerationOperations.Request<Schema.Top>> = [];
    const verdict = yield* ask(replying('{"effort": "low"}', seen));
    expect(verdict).toMatchObject({
      _tag: "Opinion",
      opinion: { effort: "low" },
      source: { instanceId: codexAccount },
    });
    expect(seen).toHaveLength(1);
    // The default source is a Codex account, so Codex's deadline applies, not the 20 s budget.
    expect(seen[0]).toMatchObject({ operation: "judge", responseTimeout: "2500 millis" });
    // The fixed instructions lead, so every call shares one prefix.
    expect(seen[0]?.prompt.startsWith("Rate the effort")).toBe(true);
  }),
);

describe("the answering source's deadline", () => {
  const cases = [
    { instanceId: "claudeAgent-work", deadlineMs: 2500 },
    { instanceId: "codex-work", deadlineMs: 2500 },
    { instanceId: "antigravity-work", deadlineMs: 4000 },
    // An endpoint account answers from its endpoint, as a text generator does.
    { instanceId: "opencode-work", deadlineMs: 2000 },
  ];
  it.effect.each(cases)(
    "gives $instanceId $deadlineMs ms, then has no opinion",
    ({ instanceId, deadlineMs }) =>
      Effect.gen(function* () {
        const seen: Array<TextGenerationOperations.Request<Schema.Top>> = [];
        const fiber = yield* ask((request) => {
          seen.push(request);
          return Effect.never;
        }, judgeOn(instanceId)).pipe(Effect.forkChild);
        yield* TestClock.adjust(`${deadlineMs - 1} millis`);
        expect(fiber.pollUnsafe()).toBeUndefined();
        yield* TestClock.adjust("1 millis");
        expect(yield* Fiber.join(fiber)).toMatchObject({
          _tag: "NoOpinion",
          reason: "late",
          latencyMs: deadlineMs,
        });
        expect(seen[0]?.responseTimeout).toBe(`${deadlineMs} millis`);
      }),
  );

  it.effect("gives an API-key text generator 2 s", () =>
    Effect.gen(function* () {
      const fiber = yield* ask(() => Effect.never, {
        ...judgeOn("anthropic-key"),
        textGenerators: {
          [ProviderInstanceId.make("anthropic-key")]: {
            kind: "anthropic",
            baseUrl: "https://api.anthropic.com/v1",
            apiKey: "",
          },
        },
      }).pipe(Effect.forkChild);
      yield* TestClock.adjust("2 seconds");
      expect(yield* Fiber.join(fiber)).toMatchObject({ reason: "late", latencyMs: 2000 });
    }),
  );

  it.effect("keeps a caller's budget shorter than the source's deadline", () =>
    Effect.gen(function* () {
      const fiber = yield* ask(
        () => Effect.never,
        judgeOn("antigravity-work"),
        Duration.seconds(1),
      ).pipe(Effect.forkChild);
      yield* TestClock.adjust("1 second");
      expect(yield* Fiber.join(fiber)).toMatchObject({ reason: "late", latencyMs: 1000 });
    }),
  );
});

it.effect("records each call in usage with its source, outcome, latency and tokens", () =>
  Effect.gen(function* () {
    const calls: Array<JudgeUsage.JudgeCallRecord> = [];
    const tokens = {
      uncachedInputTokens: 30,
      cachedInputTokens: 900,
      cacheCreationTokens: 0,
      outputTokens: 8,
      reasoningTokens: 0,
    };
    yield* ask(replying('{"effort": "low"}'), judgeOn("claudeAgent-work"), undefined, {
      calls,
      tokens,
    });
    const late = yield* ask(() => Effect.never, judgeOn("claudeAgent-work"), undefined, {
      calls,
    }).pipe(Effect.forkChild);
    yield* TestClock.adjust("2500 millis");
    yield* Fiber.join(late);
    expect(calls).toEqual([
      {
        instanceId: ProviderInstanceId.make("claudeAgent-work"),
        accountId: undefined,
        model: "model",
        outcome: "opinion",
        latencyMs: 0,
        tokens,
      },
      {
        instanceId: ProviderInstanceId.make("claudeAgent-work"),
        accountId: undefined,
        model: "model",
        outcome: "late",
        latencyMs: 2500,
        tokens: undefined,
      },
    ]);
  }),
);

it.effect("has no opinion when the source fails", () =>
  Effect.gen(function* () {
    const verdict = yield* ask((request) =>
      Effect.fail(new TextGenerationError({ operation: request.operation, detail: "boom" })),
    );
    expect(verdict).toEqual({ _tag: "NoOpinion", reason: "failed", latencyMs: 0 });
  }),
);

it.effect("has no opinion when the answer does not decode", () =>
  Effect.gen(function* () {
    expect(yield* ask(replying("not json"))).toMatchObject({
      _tag: "NoOpinion",
      reason: "unreadable",
    });
    expect(yield* ask(replying('{"effort": "extreme"}'))).toMatchObject({
      _tag: "NoOpinion",
      reason: "unreadable",
    });
  }),
);

it.effect("asks the judge role's model, else the text generation model", () =>
  Effect.gen(function* () {
    const judgeModel: ModelSelection = {
      instanceId: ProviderInstanceId.make("claudeAgent-work"),
      model: "claude-haiku-4-5",
    };
    const withRole: Array<TextGenerationOperations.Request<Schema.Top>> = [];
    yield* ask(replying('{"effort": "high"}', withRole), {
      accountRouting: { roles: { judge: judgeModel } },
      textGenerationModelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "x" },
    });
    expect(withRole[0]?.modelSelection).toEqual(judgeModel);

    const withoutRole: Array<TextGenerationOperations.Request<Schema.Top>> = [];
    yield* ask(replying('{"effort": "high"}', withoutRole), {
      textGenerationModelSelection: {
        instanceId: ProviderInstanceId.make("codex"),
        model: "gpt-5.4-mini",
      },
    });
    // "Any Codex account" reaches the source as the account the router chose.
    expect(withoutRole[0]?.modelSelection).toMatchObject({
      instanceId: codexAccount,
      model: "gpt-5.4-mini",
    });
  }),
);

describe("the fallback judge", () => {
  const settings: Parameters<typeof ServerSettings.layerTest>[0] = {
    accountRouting: {
      roles: { judge: { instanceId: ProviderInstanceId.make("claudeAgent-work"), model: "first" } },
      autoEffort: {
        judgeFallback: { instanceId: ProviderInstanceId.make("codex-work"), model: "second" },
      },
    },
  };
  /** Each model answers after its delay, or fails at once. */
  const sources =
    (
      delays: { readonly first: Duration.Input | "fails"; readonly second: Duration.Input },
      asked: Array<string> = [],
    ): TextGenerationOperations.Runner =>
    (request) =>
      Effect.suspend(() => {
        const { model } = request.modelSelection;
        asked.push(model);
        const delay = model === "first" ? delays.first : delays.second;
        if (delay === "fails") {
          return Effect.fail(
            new TextGenerationError({ operation: request.operation, detail: "Usage limit" }),
          );
        }
        const text = `{"effort": "${model === "first" ? "low" : "high"}"}`;
        return Effect.sleep(delay).pipe(
          Effect.andThen(TextGenerationOperations.decodeJsonReply(request, "FakeJudge", text)),
        );
      });
  const budget = Duration.seconds(4);

  it.effect("is not asked when the judge answers in good time", () =>
    Effect.gen(function* () {
      const asked: Array<string> = [];
      const fiber = yield* ask(
        sources({ first: "1900 millis", second: "0 millis" }, asked),
        settings,
        budget,
      ).pipe(Effect.forkChild);
      yield* TestClock.adjust("1900 millis");
      expect(yield* Fiber.join(fiber)).toMatchObject({ opinion: { effort: "low" } });
      expect(asked).toEqual(["first"]);
    }),
  );

  it.effect("is asked at once when the judge cannot answer", () =>
    Effect.gen(function* () {
      const secondAsked = yield* Deferred.make<void>();
      const answers = sources({ first: "fails", second: "500 millis" });
      const fiber = yield* ask(
        (request) =>
          request.modelSelection.model === "second"
            ? Deferred.succeed(secondAsked, undefined).pipe(Effect.andThen(answers(request)))
            : answers(request),
        settings,
        budget,
      ).pipe(Effect.forkChild);
      // The clock moves only once the fallback is asked, or its answer would never come due.
      yield* Deferred.await(secondAsked);
      yield* TestClock.adjust("500 millis");
      expect(yield* Fiber.join(fiber)).toMatchObject({
        opinion: { effort: "high" },
        source: { model: "second" },
        latencyMs: 500,
      });
    }),
  );

  it.effect("is asked instead of a judge whose accounts are out, which alone still tries", () =>
    Effect.gen(function* () {
      const asked: Array<string> = [];
      const instant = { first: "0 millis", second: "0 millis" } as const;
      const withFallback = yield* ask(sources(instant, asked), settings, budget, {
        firstOut: true,
      });
      expect(withFallback).toMatchObject({ source: { model: "second" } });
      expect(asked).toEqual(["second"]);
      // Text generation can still find another account or model for a lone judge.
      const alone = {
        accountRouting: { roles: { judge: settings!.accountRouting!.roles!.judge! } },
      };
      const lone = yield* ask(sources(instant, asked), alone, budget, { firstOut: true });
      expect(lone).toMatchObject({ _tag: "Opinion", opinion: { effort: "low" } });
    }),
  );

  it.effect("is asked beside a slow judge, and the first answer wins", () =>
    Effect.gen(function* () {
      const calls: Array<JudgeUsage.JudgeCallRecord> = [];
      const fiber = yield* ask(
        sources({ first: "10 seconds", second: "500 millis" }),
        settings,
        budget,
        { calls },
      ).pipe(Effect.forkChild);
      yield* TestClock.adjust("2500 millis");
      expect(yield* Fiber.join(fiber)).toMatchObject({
        opinion: { effort: "high" },
        latencyMs: 2500,
      });
      // Both calls spent allowance, so usage counts both.
      expect(calls.map(({ model, outcome }) => [model, outcome]).toSorted()).toEqual([
        ["first", "late"],
        ["second", "opinion"],
      ]);

      const slowFirst = yield* ask(
        sources({ first: "3 seconds", second: "10 seconds" }),
        settings,
        budget,
      ).pipe(Effect.forkChild);
      yield* TestClock.adjust("3 seconds");
      expect(yield* Fiber.join(slowFirst)).toMatchObject({ opinion: { effort: "low" } });
    }),
  );

  it.effect("never makes a turn wait past the budget", () =>
    Effect.gen(function* () {
      const fiber = yield* ask(
        sources({ first: "10 seconds", second: "10 seconds" }),
        settings,
        budget,
      ).pipe(Effect.forkChild);
      yield* TestClock.adjust("4 seconds");
      expect(yield* Fiber.join(fiber)).toMatchObject({
        _tag: "NoOpinion",
        reason: "late",
        latencyMs: 4000,
      });
    }),
  );
});
