/**
 * One small model call that answers a question before a turn runs. A judge never holds work up:
 * every caller passes a deadline, and a late, failed or unreadable answer is "no opinion", which
 * the caller treats as its default.
 */
import type { ModelSelection, ProjectId } from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Predicate from "effect/Predicate";
import * as Schema from "effect/Schema";

import * as ServerSettings from "../serverSettings.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";
import * as AccountResolver from "./AccountResolver.ts";

/**
 * Spike S14 measures how fast each harness answers, cold and warm, and replaces this value; until
 * then callers use the S14 script's own deadline.
 */
export const DEFAULT_JUDGE_DEADLINE = Duration.millis(4000);

export type JudgeNoOpinionReason =
  /** The deadline passed first. */
  | "late"
  /** The source failed, or nothing could serve the judge. */
  | "failed"
  /** The answer did not decode as the output schema. */
  | "unreadable";

export type JudgeVerdict<A> =
  | {
      readonly _tag: "Opinion";
      readonly opinion: A;
      /** The source that answered, with "any account" resolved to the account. */
      readonly source: ModelSelection;
      readonly latencyMs: number;
    }
  | {
      readonly _tag: "NoOpinion";
      readonly reason: JudgeNoOpinionReason;
      readonly latencyMs: number;
    };

export interface JudgeAskInput<A, I> {
  /** Fixed instructions, including the JSON shape to return; they stay the same across calls. */
  readonly system: string;
  readonly prompt: string;
  readonly outputSchema: Schema.Codec<A, I>;
  readonly deadline: Duration.Duration;
  readonly projectId?: ProjectId | null | undefined;
}

export class Judge extends Context.Service<
  Judge,
  {
    /** Never fails: anything but a readable answer within the deadline is "no opinion". */
    readonly ask: <A, I>(input: JudgeAskInput<A, I>) => Effect.Effect<JudgeVerdict<A>>;
  }
>()("noli/routing/Judge") {}

const make = Effect.gen(function* () {
  const settings = yield* ServerSettings.ServerSettingsService;
  const textGeneration = yield* TextGeneration.TextGeneration;
  const accountResolver = yield* AccountResolver.AccountResolver;
  const fileSystem = yield* FileSystem.FileSystem;

  const ask = Effect.fn("Judge.ask")(function* <A, I>(input: JudgeAskInput<A, I>) {
    const startedAt = yield* Clock.currentTimeMillis;
    const projectId = input.projectId ?? null;
    const answer = yield* Effect.gen(function* () {
      const current = yield* settings.getSettings;
      const requested = current.accountRouting.roles.judge ?? current.textGenerationModelSelection;
      const { selection } = yield* accountResolver.resolve({ selection: requested, projectId });
      // A judge reads nothing from a checkout, so the source runs in an empty directory.
      const cwd = yield* fileSystem.makeTempDirectoryScoped({ prefix: "noli-judge-" });
      const opinion = yield* textGeneration.judge({
        cwd,
        system: input.system,
        prompt: input.prompt,
        outputSchema: input.outputSchema,
        modelSelection: selection,
        projectId,
        deadline: input.deadline,
      });
      return { opinion, selection };
    }).pipe(Effect.scoped, Effect.exit, Effect.timeoutOption(input.deadline));
    const latencyMs = (yield* Clock.currentTimeMillis) - startedAt;
    const noOpinion = (reason: JudgeNoOpinionReason): JudgeVerdict<A> => ({
      _tag: "NoOpinion",
      reason,
      latencyMs,
    });
    const verdict = Option.match(answer, {
      onNone: () => noOpinion("late"),
      onSome: (exit): JudgeVerdict<A> => {
        if (Exit.isSuccess(exit)) {
          return {
            _tag: "Opinion",
            opinion: exit.value.opinion,
            source: exit.value.selection,
            latencyMs,
          };
        }
        // A source's own timer can fire with the deadline; that answer was late too.
        if (latencyMs >= Duration.toMillis(input.deadline)) return noOpinion("late");
        const error = Cause.squash(exit.cause);
        return noOpinion(
          Predicate.hasProperty(error, "cause") && Schema.isSchemaError(error.cause)
            ? "unreadable"
            : "failed",
        );
      },
    });
    yield* Effect.annotateCurrentSpan({
      "judge.outcome": verdict._tag === "Opinion" ? "opinion" : verdict.reason,
      "judge.latency_ms": latencyMs,
      ...(verdict._tag === "Opinion" ? { "judge.instance_id": verdict.source.instanceId } : {}),
    });
    return verdict;
  });

  return Judge.of({ ask });
});

export const layer = Layer.effect(Judge, make);
