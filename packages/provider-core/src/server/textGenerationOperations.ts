import * as NodeOS from "node:os";

import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as RcMap from "effect/RcMap";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";

import {
  type ChatAttachment,
  ModelSelection,
  TextGenerationError,
  type UsageTokenTotals,
} from "@noli/contracts";
import { formatGeneratedBranchName, sanitizeFeatureBranchName } from "@noli/shared/git";
import { extractJsonObject } from "@noli/shared/schemaJson";

import type {
  JudgeInput,
  JudgingTextGeneration,
  ProviderJudge,
  ProviderTextGeneration,
} from "./textGeneration.ts";
import {
  buildBranchNamePrompt,
  buildCommitMessagePrompt,
  buildPrContentPrompt,
  buildReviewGuidePrompt,
  buildThreadTitlePrompt,
} from "./textGenerationPrompts.ts";
import {
  sanitizeCommitSubject,
  sanitizePrTitle,
  sanitizeThreadTitle,
} from "./textGenerationUtils.ts";

export const TranscriptionPostProcessingOutput = Schema.Struct({ transcription: Schema.String });

// Only for runners that decode JSON from plain text: with an enforced schema, also asking for
// a JSON object makes some models put a JSON string inside the "transcription" field.
const TRANSCRIPTION_JSON_REPLY_INSTRUCTION =
  'Return only a JSON object with a single "transcription" string containing the cleaned transcript. This response format overrides any output-format instructions above. Do not include Markdown fences or commentary.';

export type Operation = keyof ProviderTextGeneration;
/** Every operation but Noli's judge: what upstream's runners, written before it, accept. */
export type GenerationOperation = Exclude<Operation, "judge">;

export interface Request<S extends Schema.Top, O extends Operation = GenerationOperation> {
  readonly operation: O;
  readonly cwd: string;
  readonly prompt: string;
  readonly outputSchema: S;
  readonly modelSelection: ModelSelection;
  readonly attachments?: ReadonlyArray<ChatAttachment> | undefined;
  /** Bounds the model's answer; a runner that times it itself excludes its provider's startup. */
  readonly responseTimeout?: `${number} ${Duration.Unit}` | undefined;
  /** Investigate cwd with read-only tools across turns; fail if the runner cannot guarantee read-only access. */
  readonly investigate?:
    | {
        readonly timeoutMs: number;
        /** cwd holds the content under review; paths the user configured resolve here instead. */
        readonly projectCwd: string;
      }
    | undefined;
}

const INVESTIGATION_TIMEOUT_MS = 15 * 60_000;

export const investigationUnsupported = (operation: Operation, provider: string) =>
  new TextGenerationError({
    operation,
    detail: `${provider} cannot investigate a checkout read-only. Choose another review guide model, or source control writer model when none is set.`,
  });

export type Runner<O extends Operation = GenerationOperation> = <S extends Schema.Top>(
  request: Request<S, O>,
) => Effect.Effect<S["Type"], TextGenerationError, S["DecodingServices"]>;

export const withoutInvestigation =
  <O extends Operation>(provider: string, run: Runner<O>): Runner<O> =>
  (request) =>
    request.investigate
      ? Effect.fail(investigationUnsupported(request.operation, provider))
      : run(request);

export const timeoutResponse =
  (request: Pick<Request<Schema.Top, Operation>, "operation" | "responseTimeout">) =>
  <A, E, R>(effect: Effect.Effect<A, E, R>): Effect.Effect<A, E | TextGenerationError, R> => {
    const duration = request.responseTimeout;
    return duration === undefined
      ? effect
      : effect.pipe(
          Effect.timeoutOrElse({
            duration,
            orElse: () =>
              Effect.fail(
                new TextGenerationError({
                  operation: request.operation,
                  detail: `Timed out after ${duration}.`,
                }),
              ),
          }),
        );
  };

export const decodeJsonReply = <S extends Schema.Top>(
  request: Pick<Request<S, Operation>, "operation" | "outputSchema">,
  provider: string,
  text: string,
) => {
  const decodeOutput = Schema.decodeEffect(Schema.fromJsonString(request.outputSchema));
  return decodeOutput(extractJsonObject(text)).pipe(
    Effect.mapError(
      (cause) =>
        new TextGenerationError({
          operation: request.operation,
          detail: `${provider} returned invalid structured output.`,
          cause,
        }),
    ),
  );
};

export const generatedThreadTitle = (raw: string) => {
  const title = sanitizeThreadTitle(raw);
  // Some models echo the output schema's key instead of a title.
  return title.toLowerCase() === "title"
    ? Effect.fail(
        new TextGenerationError({
          operation: "generateThreadTitle",
          detail: 'The model returned the placeholder title "title".',
        }),
      )
    : Effect.succeed(title);
};

export function fromRunner(
  name: string,
  runner: Runner,
  options?: {
    readonly timesResponse?: boolean;
    /** The runner makes the model reply in `outputSchema`, so prompts need not ask for JSON. */
    readonly enforcesOutputSchema?: boolean;
  },
): JudgingTextGeneration {
  const run: Runner = options?.timesResponse
    ? runner
    : (request) => runner(request).pipe(timeoutResponse(request));
  // Typed for upstream's runners, which predate the judge. Noli's harnesses replace this judge with
  // a warm one, and the restored unqualified drivers' instances are never registered to be asked.
  const runJudge = run as Runner<Operation>;

  const generateCommitMessage: ProviderTextGeneration["generateCommitMessage"] = Effect.fn(
    `${name}.generateCommitMessage`,
  )(function* (input) {
    const generated = yield* run({
      operation: "generateCommitMessage",
      cwd: input.cwd,
      modelSelection: input.modelSelection,
      ...buildCommitMessagePrompt({
        branch: input.branch,
        stagedSummary: input.stagedSummary,
        stagedPatch: input.stagedPatch,
        includeBranch: input.includeBranch === true,
        policy: input.policy,
      }),
    });
    return {
      subject: sanitizeCommitSubject(generated.subject),
      body: generated.body.trim(),
      ...("branch" in generated && typeof generated.branch === "string"
        ? { branch: sanitizeFeatureBranchName(generated.branch) }
        : {}),
    };
  });

  const generatePrContent: ProviderTextGeneration["generatePrContent"] = Effect.fn(
    `${name}.generatePrContent`,
  )(function* (input) {
    const generated = yield* run({
      operation: "generatePrContent",
      cwd: input.cwd,
      modelSelection: input.modelSelection,
      ...buildPrContentPrompt({
        baseBranch: input.baseBranch,
        headBranch: input.headBranch,
        commitSummary: input.commitSummary,
        diffSummary: input.diffSummary,
        diffPatch: input.diffPatch,
        policy: input.policy,
        changeRequestTemplate: input.changeRequestTemplate,
        threadContext: input.threadContext,
        producedBy: input.producedBy,
      }),
    });
    return { title: sanitizePrTitle(generated.title), body: generated.body.trim() };
  });

  const generateBranchName: ProviderTextGeneration["generateBranchName"] = Effect.fn(
    `${name}.generateBranchName`,
  )(function* (input) {
    const generated = yield* run({
      operation: "generateBranchName",
      cwd: input.cwd,
      modelSelection: input.modelSelection,
      attachments: input.attachments,
      responseTimeout: input.responseTimeout,
      ...buildBranchNamePrompt({
        message: input.message,
        attachments: input.attachments,
        naming: input.naming,
      }),
    });
    return { branch: formatGeneratedBranchName(generated.branch, input.naming) };
  });

  const generateThreadTitle: ProviderTextGeneration["generateThreadTitle"] = Effect.fn(
    `${name}.generateThreadTitle`,
  )(function* (input) {
    const generated = yield* run({
      operation: "generateThreadTitle",
      cwd: input.cwd,
      modelSelection: input.modelSelection,
      attachments: input.attachments,
      ...buildThreadTitlePrompt({
        message: input.message,
        projectTitle: input.projectTitle,
        previousTitle: input.previousTitle,
        forkSource: input.forkSource,
        linkedContext: input.linkedContext,
        attachments: input.attachments,
        instructions: input.instructions,
      }),
    });
    return {
      title: yield* generatedThreadTitle(generated.title),
      ...(generated.needsRefinement ? { needsRefinement: true } : {}),
    };
  });

  const generateTranscriptionPostProcessing: ProviderTextGeneration["generateTranscriptionPostProcessing"] =
    Effect.fn(`${name}.generateTranscriptionPostProcessing`)(function* (input) {
      return yield* run({
        operation: "generateTranscriptionPostProcessing",
        cwd: input.cwd,
        prompt: options?.enforcesOutputSchema
          ? input.prompt
          : `${input.prompt}\n\n${TRANSCRIPTION_JSON_REPLY_INSTRUCTION}`,
        outputSchema: TranscriptionPostProcessingOutput,
        modelSelection: input.modelSelection,
      });
    });

  const generateReviewGuide: ProviderTextGeneration["generateReviewGuide"] = Effect.fn(
    `${name}.generateReviewGuide`,
  )(function* (input) {
    return yield* run({
      operation: "generateReviewGuide",
      cwd: input.cwd,
      modelSelection: input.modelSelection,
      investigate: { timeoutMs: INVESTIGATION_TIMEOUT_MS, projectCwd: input.projectCwd },
      ...buildReviewGuidePrompt(input),
    });
  });

  const judge: ProviderJudge = Effect.fn(`${name}.judge`)(function* <A, I>(
    input: JudgeInput<A, I>,
  ) {
    const opinion = yield* runJudge({
      operation: "judge",
      // A judge reads nothing; only a runner without a warm session, such as a model API, gets here.
      cwd: NodeOS.tmpdir(),
      prompt: `${input.system}\n\n${input.prompt}`,
      outputSchema: input.outputSchema,
      modelSelection: input.modelSelection,
      responseTimeout: `${Duration.toMillis(input.deadline)} millis`,
    });
    return { opinion };
  });

  return {
    generateCommitMessage,
    generatePrContent,
    generateBranchName,
    generateThreadTitle,
    generateReviewGuide,
    generateTranscriptionPostProcessing,
    judge,
  } satisfies JudgingTextGeneration;
}

/** A warm judge session closes after this long without a call. */
export const WARM_JUDGE_IDLE_TIME_TO_LIVE = Duration.minutes(10);
/** Every call adds to a session's history, so a session is replaced after this many calls. */
export const WARM_JUDGE_MAX_CALLS = 20;
/** A call outlives its caller's deadline in the background; one this slow replaces the session. */
const WARM_JUDGE_CALL_LIMIT = Duration.minutes(1);

/** One client session kept open for judge calls (plan §6.7 item 3). */
export interface WarmJudgeSession {
  /**
   * Asks one question and returns the reply text, which the judge's instructions ask to be JSON,
   * with the call's tokens when the session reports them. The pool never overlaps a session's calls.
   */
  readonly ask: (prompt: string) => Effect.Effect<WarmJudgeReply, TextGenerationError>;
}

export interface WarmJudgeReply {
  readonly text: string;
  readonly tokens?: UsageTokenTotals | undefined;
}

interface WarmJudgeEntry {
  readonly session: WarmJudgeSession;
  readonly scope: Scope.Closeable;
  readonly permit: Semaphore.Semaphore;
  calls: number;
}

export interface WarmJudge {
  readonly judge: ProviderJudge;
  /**
   * Closes every session now, including one mid-call, whose caller then has no opinion. Before a
   * harness update, so no judge holds the binary being replaced or runs under the old one.
   */
  readonly close: Effect.Effect<void>;
}

const decodeSelectionKey = Schema.decodeEffect(Schema.fromJsonString(ModelSelection));
const encodeSelectionKey = Schema.encodeEffect(Schema.fromJsonString(ModelSelection));
const invalidSelection = (cause: unknown) =>
  new TextGenerationError({ operation: "judge", detail: "Invalid model selection.", cause });

/**
 * A judge on warm sessions for one source and account. A session is opened for a model selection;
 * two can stay open, for a judge and its fallback, and a third ends them. Opening and each call run in the session's
 * own fibers, so a caller's deadline never interrupts them: a missed call still leaves the session
 * warm for the next one. Sessions close with the scope this is made in, or on `close`.
 */
export const makeWarmJudge = Effect.fn("makeWarmJudge")(function* (
  name: string,
  open: (
    modelSelection: ModelSelection,
    /** The pool's one private folder, made on first use, for a session that needs a cwd. */
    directory: Effect.Effect<string, TextGenerationError>,
  ) => Effect.Effect<WarmJudgeSession, TextGenerationError, Scope.Scope>,
): Effect.fn.Return<WarmJudge, never, Scope.Scope | FileSystem.FileSystem> {
  const fileSystem = yield* FileSystem.FileSystem;
  const poolScope = yield* Scope.Scope;
  const directory = yield* Effect.cached(
    fileSystem.makeTempDirectoryScoped({ prefix: "noli-judge-" }).pipe(
      // A cwd through a symlinked temp folder (Arch's /tmp) is one Codex cannot open.
      Effect.flatMap((created) => fileSystem.realPath(created)),
      Effect.provideService(Scope.Scope, poolScope),
      Effect.mapError(
        (cause) =>
          new TextGenerationError({
            operation: "judge",
            detail: "Could not make the judge's folder.",
            cause,
          }),
      ),
    ),
  );
  const live = new Set<WarmJudgeEntry>();
  const sessions = yield* RcMap.make({
    lookup: Effect.fn("WarmJudge.open")(function* (key: string) {
      const modelSelection = yield* decodeSelectionKey(key).pipe(Effect.mapError(invalidSelection));
      // Its own scope, so `close` can end a session the map still lends out.
      const scope = yield* Scope.make();
      yield* Effect.addFinalizer((exit) => Scope.close(scope, exit));
      const entry: WarmJudgeEntry = {
        session: yield* open(modelSelection, directory).pipe(Scope.provide(scope)),
        scope,
        permit: yield* Semaphore.make(1),
        calls: 0,
      };
      live.add(entry);
      yield* Scope.addFinalizer(
        scope,
        Effect.sync(() => live.delete(entry)),
      );
      return entry;
    }),
    idleTimeToLive: WARM_JUDGE_IDLE_TIME_TO_LIVE,
  });
  const ask = Effect.fn("WarmJudge.ask")(function* (key: string, prompt: string) {
    const stale = Array.from(yield* RcMap.keys(sessions)).filter((other) => other !== key);
    // A judge and its fallback can be two models of one account; both stay warm.
    if (stale.length > 1) {
      yield* Effect.forEach(stale, (other) => RcMap.invalidate(sessions, other), { discard: true });
    }
    return yield* Effect.gen(function* () {
      const entry = yield* RcMap.get(sessions, key);
      entry.calls += 1;
      // The session's last call retires it; the call after opens a new one.
      if (entry.calls >= WARM_JUDGE_MAX_CALLS) yield* RcMap.invalidate(sessions, key);
      const call = yield* entry.permit
        .withPermits(1)(entry.session.ask(prompt))
        .pipe(
          Effect.timeoutOrElse({
            duration: WARM_JUDGE_CALL_LIMIT,
            orElse: () =>
              Effect.fail(
                new TextGenerationError({
                  operation: "judge",
                  detail: `${name} stopped answering the judge.`,
                }),
              ),
          }),
          Effect.forkIn(entry.scope),
        );
      return yield* Fiber.join(call);
    }).pipe(
      Effect.scoped,
      // A failed open stays in the map and a failed session keeps failing; the next call reopens.
      Effect.tapError(() => RcMap.invalidate(sessions, key)),
    );
  });
  const judge = Effect.fn(`${name}.judge`)(function* <A, I>(input: JudgeInput<A, I>) {
    const key = yield* encodeSelectionKey(input.modelSelection).pipe(
      Effect.mapError(invalidSelection),
    );
    const reply = yield* ask(key, `${input.system}\n\n${input.prompt}`);
    const opinion = yield* decodeJsonReply(
      { operation: "judge", outputSchema: input.outputSchema },
      name,
      reply.text,
    );
    return { opinion, tokens: reply.tokens };
  });
  const close = Effect.gen(function* () {
    const keys = Array.from(yield* RcMap.keys(sessions));
    yield* Effect.forEach(keys, (key) => RcMap.invalidate(sessions, key), { discard: true });
    yield* Effect.forEach(Array.from(live), (entry) => Scope.close(entry.scope, Exit.void), {
      discard: true,
    });
  }).pipe(Effect.withSpan("WarmJudge.close"));
  return { judge, close } satisfies WarmJudge;
});
