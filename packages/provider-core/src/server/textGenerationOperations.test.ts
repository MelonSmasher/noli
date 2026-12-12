import * as NodeServices from "@effect/platform-node/NodeServices";
import { it as effectIt } from "@effect/vitest";
import { ProviderInstanceId } from "@noli/contracts";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as TestClock from "effect/testing/TestClock";
import { describe, expect, it } from "vite-plus/test";

import {
  decodeJsonReply,
  fromRunner,
  makeWarmJudge,
  WARM_JUDGE_MAX_CALLS,
} from "./textGenerationOperations.ts";

const cleanupPromptSentBy = (options?: { readonly enforcesOutputSchema?: boolean }) => {
  let prompt = "";
  const textGeneration = fromRunner(
    "test",
    (request) => {
      prompt = request.prompt;
      return decodeJsonReply(request, "test", '{"transcription":"Hello world."}');
    },
    options,
  );
  return textGeneration
    .generateTranscriptionPostProcessing({
      cwd: "/",
      prompt: "Clean up the transcript.",
      modelSelection: { instanceId: ProviderInstanceId.make("test"), model: "test" },
    })
    .pipe(
      Effect.map(() => prompt),
      Effect.runPromise,
    );
};

describe("generateTranscriptionPostProcessing", () => {
  it("asks prompt-only runners for the JSON reply they decode", async () => {
    expect(await cleanupPromptSentBy()).toContain(
      'Return only a JSON object with a single "transcription"',
    );
  });

  it("does not ask for JSON when the runner enforces the output schema", async () => {
    expect(await cleanupPromptSentBy({ enforcesOutputSchema: true })).toBe(
      "Clean up the transcript.",
    );
  });
});

describe("makeWarmJudge", () => {
  const Answer = Schema.Struct({ session: Schema.Number });
  const question = {
    system: 'Return JSON: {"session": <number>}.',
    prompt: "Which session answers?",
    outputSchema: Answer,
    modelSelection: { instanceId: ProviderInstanceId.make("test"), model: "test" },
    deadline: Duration.seconds(1),
  };
  const tokens = {
    uncachedInputTokens: 40,
    cachedInputTokens: 200,
    cacheCreationTokens: 0,
    outputTokens: 12,
    reasoningTokens: 0,
  };
  /** Each session answers with its own number; `warmUp` is how long one takes to open. */
  const makeJudge = (warmUp: Duration.Input = Duration.zero) => {
    let opened = 0;
    const closed: Array<number> = [];
    return makeWarmJudge("Test", () =>
      Effect.gen(function* () {
        const session = ++opened;
        yield* Effect.addFinalizer(() => Effect.sync(() => closed.push(session)));
        yield* Effect.sleep(warmUp);
        return { ask: () => Effect.succeed({ text: JSON.stringify({ session }), tokens }) };
      }),
    ).pipe(
      Effect.map((warm) => ({
        judge: warm.judge,
        close: warm.close,
        opened: () => opened,
        closed,
      })),
    );
  };

  effectIt.effect("reuses the warm session, and the call after its last opens a new one", () =>
    Effect.gen(function* () {
      const { judge, opened } = yield* makeJudge();
      const answers: Array<number> = [];
      for (let call = 0; call <= WARM_JUDGE_MAX_CALLS; call++) {
        answers.push((yield* judge(question)).opinion.session);
      }
      expect(WARM_JUDGE_MAX_CALLS).toBe(20);
      expect(answers.slice(0, 20)).toEqual(Array.from({ length: 20 }, () => 1));
      expect(answers[20]).toBe(2);
      expect(opened()).toBe(2);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  effectIt.effect("keeps warming past a missed deadline, so the next call is warm", () =>
    Effect.gen(function* () {
      const { judge, opened } = yield* makeJudge("3 seconds");
      const missed = yield* judge(question).pipe(
        Effect.timeoutOption("1 second"),
        Effect.forkChild,
      );
      yield* TestClock.adjust("1 second");
      expect(yield* Fiber.join(missed)).toEqual(Option.none());
      yield* TestClock.adjust("2 seconds");
      // Warm: it answers without waiting for the clock.
      const next = yield* judge(question).pipe(Effect.forkChild);
      yield* TestClock.adjust("1 millis");
      expect(next.pollUnsafe()).toBeDefined();
      expect(yield* Fiber.join(next)).toEqual({ opinion: { session: 1 }, tokens });
      expect(opened()).toBe(1);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  effectIt.effect("closes an idle session before an update; the next call opens a new one", () =>
    Effect.gen(function* () {
      const { judge, close, closed } = yield* makeJudge();
      expect(yield* judge(question)).toEqual({ opinion: { session: 1 }, tokens });
      expect(closed).toEqual([]);
      yield* close;
      expect(closed).toEqual([1]);
      expect(yield* judge(question)).toEqual({ opinion: { session: 2 }, tokens });
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );
});
