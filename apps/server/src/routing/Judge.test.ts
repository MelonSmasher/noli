import * as NodeServices from "@effect/platform-node/NodeServices";
import { it } from "@effect/vitest";
import {
  AccountId,
  accountInstanceId,
  type ModelSelection,
  ProviderInstanceId,
  TextGenerationError,
} from "@noli/contracts";
import * as TextGenerationOperations from "@noli/provider-core/server/textGenerationOperations";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as TestClock from "effect/testing/TestClock";
import { expect } from "vite-plus/test";

import * as ServerSettings from "../serverSettings.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";
import * as AccountResolver from "./AccountResolver.ts";
import * as Judge from "./Judge.ts";

const codexAccount = accountInstanceId(AccountId.make("00000000-0000-4000-8000-000000000001"));
const Effort = Schema.Struct({ effort: Schema.Literals(["low", "high"]) });

const layerJudge = (
  runner: TextGenerationOperations.Runner,
  settings: Parameters<typeof ServerSettings.layerTest>[0] = {},
) =>
  Judge.layer.pipe(
    Layer.provide(
      Layer.mergeAll(
        ServerSettings.layerTest(settings),
        Layer.succeed(
          TextGeneration.TextGeneration,
          TextGenerationOperations.fromRunner("FakeJudge", runner),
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
              }),
          }),
        ),
        NodeServices.layer,
      ),
    ),
  );

const ask = (
  runner: TextGenerationOperations.Runner,
  settings?: Parameters<typeof ServerSettings.layerTest>[0],
) =>
  Effect.gen(function* () {
    const judge = yield* Judge.Judge;
    return yield* judge.ask({
      system: 'Rate the effort the task needs. Return JSON: {"effort": "low" | "high"}.',
      prompt: "Rename one variable.",
      outputSchema: Effort,
      deadline: Judge.DEFAULT_JUDGE_DEADLINE,
    });
  }).pipe(Effect.provide(layerJudge(runner, settings)));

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
    expect(seen[0]).toMatchObject({ operation: "judge", responseTimeout: "4000 millis" });
    // The fixed instructions lead, so every call shares one prefix.
    expect(seen[0]?.prompt.startsWith("Rate the effort")).toBe(true);
  }),
);

it.effect("has no opinion when the deadline passes first", () =>
  Effect.gen(function* () {
    const fiber = yield* ask(() => Effect.never).pipe(Effect.forkChild);
    yield* TestClock.adjust("5 seconds");
    expect(yield* Fiber.join(fiber)).toMatchObject({ _tag: "NoOpinion", reason: "late" });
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
