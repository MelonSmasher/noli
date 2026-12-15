/**
 * One small model call that answers a question before a turn runs. A judge never holds work up:
 * every caller passes a budget, the answering source's deadline can shorten it, and a late, failed
 * or unreadable answer is "no opinion", which the caller treats as its default.
 */
import {
  type ModelSelection,
  type ProjectId,
  type ProviderInstanceId,
  type ServerSettings as ServerSettingsValue,
  textGeneratorForSelection,
  type UsageTokenTotals,
} from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Predicate from "effect/Predicate";
import * as Schema from "effect/Schema";

import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";
import * as JudgeUsage from "../usage/JudgeUsage.ts";
import * as AccountResolver from "./AccountResolver.ts";

/** [ASSUMED] S14 did not measure this: one HTTP request to a model API, with no process to start. */
export const TEXT_GENERATOR_JUDGE_DEADLINE = Duration.seconds(2);
/**
 * Spike S14 (plan §15): a warm session's p90 plus about a quarter; Claude's also covers a cold
 * call. Keyed by the driver of the source that answers, never by the caller's harness. OpenCode
 * judges through its account's endpoint, as a text generator does.
 */
export const HARNESS_JUDGE_DEADLINES: Readonly<Record<string, Duration.Duration>> = {
  claudeAgent: Duration.seconds(1),
  codex: Duration.millis(2500),
  antigravity: Duration.seconds(4),
  opencode: TEXT_GENERATOR_JUDGE_DEADLINE,
};
/** A harness S14 did not measure gets the slowest measured deadline. */
const UNMEASURED_HARNESS_JUDGE_DEADLINE = Duration.seconds(4);

/** The answering source's deadline: an API-key text generator's, else its harness's. */
export const sourceDeadline = (
  settings: Pick<ServerSettingsValue, "textGenerators">,
  instanceId: ProviderInstanceId,
  driver: string | undefined,
): Duration.Duration =>
  textGeneratorForSelection(settings, instanceId) !== undefined
    ? TEXT_GENERATOR_JUDGE_DEADLINE
    : ((driver === undefined ? undefined : HARNESS_JUDGE_DEADLINES[driver]) ??
      UNMEASURED_HARNESS_JUDGE_DEADLINE);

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
  /** The most the caller can wait; the answering source's deadline applies when it is shorter. */
  readonly budget: Duration.Duration;
  /**
   * `budget` alone bounds a caller that waits outside any turn, such as Auto's one choice before a
   * thread's first launch. The source deadlines were measured for a one-word per-turn answer.
   */
  readonly deadlinePolicy?: "source" | "budget";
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
  const instances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  const usage = yield* JudgeUsage.JudgeUsage;

  const ask = Effect.fn("Judge.ask")(function* <A, I>(input: JudgeAskInput<A, I>) {
    const startedAt = yield* Clock.currentTimeMillis;
    const projectId = input.projectId ?? null;
    // The source is known only after resolving it, so its deadline is set from here on.
    let deadline = input.budget;
    let source: { readonly selection: ModelSelection; readonly accountId?: string } | undefined;
    const answer = yield* Effect.gen(function* () {
      const current = yield* settings.getSettings;
      const requested = current.accountRouting.roles.judge ?? current.textGenerationModelSelection;
      const { selection, route } = yield* accountResolver.resolve({
        selection: requested,
        projectId,
      });
      source = { selection, ...(route === undefined ? {} : { accountId: route.accountId }) };
      const driver = (yield* instances.getInstance(selection.instanceId))?.driverKind;
      deadline =
        input.deadlinePolicy === "budget"
          ? input.budget
          : Duration.min(input.budget, sourceDeadline(current, selection.instanceId, driver));
      const remaining = Duration.millis(
        Math.max(0, Duration.toMillis(deadline) - ((yield* Clock.currentTimeMillis) - startedAt)),
      );
      return yield* textGeneration
        .judge({
          system: input.system,
          prompt: input.prompt,
          outputSchema: input.outputSchema,
          modelSelection: selection,
          projectId,
          deadline: remaining,
        })
        .pipe(
          Effect.map((answer) => ({ ...answer, selection })),
          Effect.timeoutOption(remaining),
        );
    }).pipe(Effect.exit, Effect.timeoutOption(input.budget));
    const latencyMs = (yield* Clock.currentTimeMillis) - startedAt;
    const noOpinion = (reason: JudgeNoOpinionReason): JudgeVerdict<A> => ({
      _tag: "NoOpinion",
      reason,
      latencyMs,
    });
    let tokens: UsageTokenTotals | undefined;
    const verdict = Option.match(answer, {
      onNone: () => noOpinion("late"),
      onSome: (exit): JudgeVerdict<A> => {
        if (Exit.isSuccess(exit)) {
          return Option.match(exit.value, {
            onNone: () => noOpinion("late"),
            onSome: (value): JudgeVerdict<A> => {
              tokens = value.tokens;
              return {
                _tag: "Opinion",
                opinion: value.opinion,
                source: value.selection,
                latencyMs,
              };
            },
          });
        }
        // A source's own timer can fire with the deadline; that answer was late too.
        if (latencyMs >= Duration.toMillis(deadline)) return noOpinion("late");
        const error = Cause.squash(exit.cause);
        return noOpinion(
          Predicate.hasProperty(error, "cause") && Schema.isSchemaError(error.cause)
            ? "unreadable"
            : "failed",
        );
      },
    });
    const outcome = verdict._tag === "Opinion" ? "opinion" : verdict.reason;
    // Judge calls leave no transcript, so usage counts them here (plan §6.7 item 6).
    yield* usage.record({
      instanceId: source?.selection.instanceId,
      accountId: source?.accountId,
      model: source?.selection.model,
      outcome,
      latencyMs,
      tokens,
    });
    yield* Effect.annotateCurrentSpan({
      "judge.outcome": outcome,
      "judge.latency_ms": latencyMs,
      "judge.deadline_ms": Duration.toMillis(deadline),
      ...(verdict._tag === "Opinion" ? { "judge.instance_id": verdict.source.instanceId } : {}),
    });
    return verdict;
  });

  return Judge.of({ ask });
});

export const layer = Layer.effect(Judge, make);
