/**
 * One small model call that answers a question before a turn runs. A judge never holds work up:
 * every caller passes a budget, and a late, failed or unreadable answer is "no opinion", which the
 * caller treats as its default. A fallback judge is asked at once when the first cannot answer,
 * and beside it when it is slow.
 */
import {
  type ModelSelection,
  type ProjectId,
  type ProviderInstanceId,
  type ServerSettings as ServerSettingsValue,
  TextGenerationError,
  textGeneratorForSelection,
  type UsageTokenTotals,
} from "@noli/contracts";
import { modelSelectionsEqual } from "@noli/shared/model";
import * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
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
 * Codex and Antigravity: spike S14 (plan §15), a warm session's p90 plus about a quarter. Claude:
 * `evals/auto-effort` on Haiku 5.5 and Sonnet 5.6, whose slowest cold call took 2.2 s. Keyed by the driver of the source that answers, never by the caller's harness. OpenCode
 * judges through its account's endpoint, as a text generator does.
 */
export const HARNESS_JUDGE_DEADLINES: Readonly<Record<string, Duration.Duration>> = {
  claudeAgent: Duration.millis(2500),
  codex: Duration.millis(2500),
  antigravity: Duration.seconds(4),
  opencode: TEXT_GENERATOR_JUDGE_DEADLINE,
};
/** A judge still quiet after this has its fallback asked too; nine in ten warm calls answer sooner. */
export const JUDGE_FALLBACK_DELAY = Duration.seconds(2);
/** A harness S14 did not measure gets the slowest measured deadline. */
const UNMEASURED_HARNESS_JUDGE_DEADLINE = Duration.seconds(4);

/** One source's deadline: an API-key text generator's, else its harness's. */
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
  /**
   * The most the caller can wait. A lone judge stops at its source's deadline when that is
   * shorter; with a fallback set, whichever answers first within the budget wins.
   */
  readonly budget: Duration.Duration;
  readonly projectId?: ProjectId | null | undefined;
}

export class Judge extends Context.Service<
  Judge,
  {
    /** Never fails: anything but a readable answer within the deadline is "no opinion". */
    readonly ask: <A, I>(input: JudgeAskInput<A, I>) => Effect.Effect<JudgeVerdict<A>>;
  }
>()("noli/routing/Judge") {}

const unreadable = (error: unknown): boolean =>
  Predicate.hasProperty(error, "cause") && Schema.isSchemaError(error.cause);

const make = Effect.gen(function* () {
  const settings = yield* ServerSettings.ServerSettingsService;
  const textGeneration = yield* TextGeneration.TextGeneration;
  const accountResolver = yield* AccountResolver.AccountResolver;
  const instances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  const usage = yield* JudgeUsage.JudgeUsage;

  /** Asks one source. Never fails, and records the call in usage even when it is interrupted. */
  const askSource = Effect.fn("Judge.askSource")(function* <A, I>(
    input: JudgeAskInput<A, I>,
    requested: ModelSelection,
    options: {
      /** Without one, the source's own deadline within the budget applies. */
      readonly limit?: Duration.Duration;
      /** Fails when its account is out rather than waiting on it or borrowing another model. */
      readonly refuseOut?: boolean;
    } = {},
  ) {
    const { limit, refuseOut = false } = options;
    const startedAt = yield* Clock.currentTimeMillis;
    const projectId = input.projectId ?? null;
    // The source is known only after resolving it, so its deadline is set from here on.
    let deadline = limit ?? input.budget;
    let source: { readonly selection: ModelSelection; readonly accountId?: string } | undefined;
    let recorded = false;
    const record = Effect.fnUntraced(function* (
      outcome: JudgeNoOpinionReason | "opinion",
      tokens?: UsageTokenTotals,
    ) {
      const latencyMs = (yield* Clock.currentTimeMillis) - startedAt;
      // The other judge can win while this one is being recorded.
      if (recorded) return latencyMs;
      recorded = true;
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
        ...(source === undefined ? {} : { "judge.instance_id": source.selection.instanceId }),
      });
      return latencyMs;
    }, Effect.uninterruptible);
    return yield* Effect.gen(function* () {
      const answer = yield* Effect.gen(function* () {
        const current = yield* settings.getSettings;
        const { selection, route } = yield* accountResolver.resolve({
          selection: requested,
          projectId,
          refuseOutPin: refuseOut,
        });
        source = { selection, ...(route === undefined ? {} : { accountId: route.accountId }) };
        // Every account is at its limit; the router only named the one that frees up first.
        if (refuseOut && route?.reason === "soonest_available") {
          return yield* new TextGenerationError({
            operation: "judge",
            detail: "No account can serve the judge now.",
          });
        }
        const driver = (yield* instances.getInstance(selection.instanceId))?.driverKind;
        if (limit === undefined) {
          deadline = Duration.min(
            input.budget,
            sourceDeadline(current, selection.instanceId, driver),
          );
        }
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
            Effect.map((reply) => ({ ...reply, selection })),
            Effect.timeoutOption(remaining),
          );
      }).pipe(Effect.exit, Effect.timeoutOption(deadline), Effect.map(Option.getOrUndefined));
      if (answer !== undefined && Exit.isSuccess(answer) && Option.isSome(answer.value)) {
        const { opinion, selection, tokens } = answer.value.value;
        const latencyMs = yield* record("opinion", tokens);
        return { _tag: "Opinion", opinion, source: selection, latencyMs } as JudgeVerdict<A>;
      }
      const elapsedMs = (yield* Clock.currentTimeMillis) - startedAt;
      // A source's own timer can fire with the deadline; that answer was late too.
      const reason: JudgeNoOpinionReason =
        answer === undefined || Exit.isSuccess(answer) || elapsedMs >= Duration.toMillis(deadline)
          ? "late"
          : unreadable(Cause.squash(answer.cause))
            ? "unreadable"
            : "failed";
      return { _tag: "NoOpinion", reason, latencyMs: yield* record(reason) } as JudgeVerdict<A>;
      // The other judge answered first.
    }).pipe(Effect.onInterrupt(() => record("late")));
  });

  const ask = Effect.fn("Judge.ask")(function* <A, I>(input: JudgeAskInput<A, I>) {
    const startedAt = yield* Clock.currentTimeMillis;
    const current = yield* settings.getSettings.pipe(Effect.orDie);
    const judge = current.accountRouting.roles.judge ?? current.textGenerationModelSelection;
    const fallback = current.accountRouting.autoEffort.judgeFallback;
    if (fallback === undefined || modelSelectionsEqual(fallback, judge)) {
      return yield* askSource(input, judge);
    }
    const first = yield* askSource(input, judge, {
      limit: input.budget,
      refuseOut: true,
    }).pipe(Effect.forkChild);
    const early = yield* Fiber.await(first).pipe(Effect.timeoutOption(JUDGE_FALLBACK_DELAY));
    if (
      Option.isSome(early) &&
      Exit.isSuccess(early.value) &&
      early.value.value._tag === "Opinion"
    ) {
      return early.value.value;
    }
    const remaining = Duration.millis(
      Math.max(0, Duration.toMillis(input.budget) - ((yield* Clock.currentTimeMillis) - startedAt)),
    );
    if (Duration.toMillis(remaining) === 0) return yield* Fiber.join(first);
    const second = yield* askSource(input, fallback, { limit: remaining }).pipe(Effect.forkChild);
    const opinionOf = (fiber: typeof first) =>
      Fiber.join(fiber).pipe(
        Effect.filterOrFail(
          (verdict) => verdict._tag === "Opinion",
          (verdict) => verdict,
        ),
      );
    const verdict: JudgeVerdict<A> = yield* Effect.race(opinionOf(first), opinionOf(second)).pipe(
      Effect.catch(Effect.succeed),
      Effect.ensuring(Fiber.interruptAll([first, second])),
    );
    // What the caller waited, whichever judge answered.
    return { ...verdict, latencyMs: (yield* Clock.currentTimeMillis) - startedAt };
  });

  return Judge.of({ ask });
});

export const layer = Layer.effect(Judge, make);
