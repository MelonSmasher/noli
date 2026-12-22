// oxlint-disable effecttsgo/node-builtin-import -- node:sqlite and lstat read the native session log.
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

import type {
  OrchestrationV2ProviderFailure,
  OrchestrationV2ProviderFailureReason,
  ServerProviderUsageLimits,
} from "@noli/contracts";
import { makeProviderFailure } from "@noli/provider-core/server/failure";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import type * as EffectAcpSchema from "effect-acp/compat";

import { antigravityBucketMeters } from "../antigravityUsageLimits.ts";
import { antigravityPlannerStepHasToolCalls } from "./AntigravityChildWork.ts";
import { antigravityManagedPath, antigravityProfileRoot } from "./AntigravityProfilePaths.ts";

// CORTEX_STEP_TYPE_USER_INPUT in the native trajectory.
const USER_INPUT_STEP_TYPE = 14;
// CORTEX_STEP_TYPE_ERROR_MESSAGE in the native trajectory.
const ERROR_STEP_TYPE = 17;
// CORTEX_STEP_TYPE_PLANNER_RESPONSE: the model answered within this turn.
const PLANNER_RESPONSE_STEP_TYPE = 15;
// CORTEX_STEP_STATUS_DONE.
const DONE_STEP_STATUS = 3;
// The harness error text leads the payload; a Go stack trace follows it.
const MAX_ERROR_PAYLOAD_BYTES = 16_384;
// Match AntigravityChildWork's per-step cap when inspecting a planner response for tool calls.
const MAX_PLANNER_PAYLOAD_BYTES = 1024 * 1024;
// The Go harness's rendering of a Google API error, as the agent's api_errors.py reads it.
// Status is a gRPC code, or an HTTP status line such as "502 Bad Gateway". A message
// stops at the next error, so each start scans its own span and the match stays linear.
const API_ERROR =
  /Error (\d{3}), Message: ((?:(?!, Status: |Error \d{3}, Message: ).)+), Status: ([A-Z_]+|\d{3}[^,\n]*)/s;
// Antigravity 1.5 with a Google account writes "STATUS (code NNN): message".
const STATUS_ERROR = /(?<![A-Z_])([A-Z_]+) \(code (\d{3})\): (\P{Cc}+)/u;
// Newer Antigravity builds attach the HTTP JSON body (pretty-printed or compact) to the error step.
const ERROR_JSON_START = /\{\s*"error"\s*:/g;
const decodeVerificationError = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      error: Schema.Struct({
        code: Schema.Literal(403),
        status: Schema.Literal("PERMISSION_DENIED"),
        details: Schema.Array(Schema.Unknown),
      }),
    }),
  ),
);
const decodeVerificationErrorInfo = Schema.decodeUnknownOption(
  Schema.Struct({
    "@type": Schema.Literal("type.googleapis.com/google.rpc.ErrorInfo"),
    domain: Schema.Literal("cloudcode-pa.googleapis.com"),
    reason: Schema.Literal("VALIDATION_REQUIRED"),
    metadata: Schema.optionalKey(
      Schema.NullOr(Schema.Struct({ validation_url: Schema.optionalKey(Schema.Unknown) })),
    ),
  }),
);
// Details arrive as a Go map (`reason:QUOTA_EXHAUSTED`) or as the HTTP JSON body (`"reason": "QUOTA_EXHAUSTED"`).
const QUOTA_EXHAUSTED = /\breason"?\s*:\s*"?QUOTA_EXHAUSTED\b/;
// Claude rejects a saved thinking block without a valid signature. It sits in the native
// history, so every later prompt to that session fails the same way.
const INVALID_THINKING_SIGNATURE =
  /\bmessages\.\d+\.content\.\d+(?:\.thinking\.signature: Field required|: Invalid `signature` in `thinking` block)/;
// The harness refuses a history whose inline media outgrew its request budget, before any model
// call. The media sits in the native history, so every later prompt fails the same way.
const INLINE_MEDIA_BUDGET_EXCEEDED = /\bmediaresolve: request inline media budget exceeded\b/;
const RESET_TIMESTAMP = /\bquotaResetTimeStamp"?\s*:\s*"?([^\s\]",}]+)/;
const RESET_DELAY =
  /\bquotaResetDelay"?\s*:\s*"?((?:\d+(?:\.\d+)?(?:ns|us|µs|μs|ms|h|m|s))+)(?=[\s\]",}])/;
// google.rpc.RetryInfo, which plain rate limits carry instead of a quota reset.
const RETRY_DELAY =
  /\bretryDelay"?\s*:\s*"?((?:\d+(?:\.\d+)?(?:ns|us|µs|μs|ms|h|m|s))+)(?=[\s\]",}])/;
// Antigravity 1.5 may state the reset only in the message: "... Resets in 4m42s.".
const RESETS_IN = /\bResets in ((?:\d+(?:\.\d+)?(?:ns|us|µs|μs|ms|h|m|s))+)(?!\w|\.\d)/;
// Antigravity's own word that a quota group is spent, unlike Google's content-triggered 429 (§5.6).
const INDIVIDUAL_QUOTA = /^Individual quota reached\b/;
// Read as a model cooldown by AccountCooldowns: Claude/GPT on the account use another group.
const QUOTA_GROUP_WINDOW = "antigravity_quota_group";
const GO_DURATION_PART = /(\d+(?:\.\d+)?)(ns|us|µs|μs|ms|h|m|s)/g;
const GO_DURATION_UNIT_MS: Record<string, number> = {
  ns: 1e-6,
  us: 1e-3,
  µs: 1e-3,
  μs: 1e-3,
  ms: 1,
  s: 1_000,
  m: 60_000,
  h: 3_600_000,
};
// Go's HTTP client and Antigravity's stream reader write transport drops without an HTTP status.
// Protobuf field tags (such as `0x32` = '2') can follow strings directly, so avoid `\b` at the end.
const STREAM_IDLE_TIMEOUT = /\brequest failed: stream idle timeout\b/;
const NETWORK_ISSUE_BANNER =
  /There was a network issue connecting to the server, please try again\./;
const TRANSPORT_ERROR_LINE =
  /\b(?:stream reading error|request failed: (?:Post|Get) "https?:\/\/[^"\n]{1,512}"): [^\n]{0,256}(?:unexpected EOF|(?<![A-Za-z0-9_])EOF|connection reset by peer|broken pipe|network is unreachable|no such host|TLS handshake timeout|i\/o timeout|context deadline exceeded|connection refused|use of closed network connection)(?![A-Za-z_])/;
// Go's oauth2 once the access token expires: a session's token file has no refresh token (§6.1).
const EXPIRED_ACCESS_TOKEN = /\boauth2: token expired and refresh token is not set/;
const NATIVE_SESSION_ID = /^[\w-]+$/;

interface LastStep {
  readonly type: number;
  readonly status: number | null;
  readonly payload: Uint8Array | null;
  readonly reachedModel: boolean;
  readonly plannerFinal: boolean;
}

class AntigravitySessionLogError extends Schema.TaggedError<AntigravitySessionLogError>()(
  "AntigravitySessionLogError",
  { cause: Schema.Defect() },
) {
  override get message(): string {
    return "Could not read the Antigravity session log.";
  }
}

const sessionLogError = (cause: unknown) => new AntigravitySessionLogError({ cause });

const readSteps = <A>(file: string, read: (database: NodeSqlite.DatabaseSync) => A) =>
  Effect.try({
    try: () => {
      const database = new NodeSqlite.DatabaseSync(file, { readOnly: true });
      try {
        database.exec("PRAGMA busy_timeout = 100");
        const hasSteps =
          database
            .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'steps'")
            .get() !== undefined;
        return hasSteps ? read(database) : undefined;
      } finally {
        database.close();
      }
    },
    catch: sessionLogError,
  });

const lastStepIndex = (database: NodeSqlite.DatabaseSync) => {
  const index = database.prepare("SELECT max(idx) AS idx FROM steps").get()?.idx;
  return typeof index === "number" ? index : -1;
};

// The final step is the current prompt's own; whether the model answered spans the whole turn.
const lastStepAfter =
  (index: number, turnStartIndex: number, steered: boolean) =>
  (database: NodeSqlite.DatabaseSync): LastStep | undefined => {
    const columns = new Set(
      database
        .prepare("SELECT name FROM pragma_table_info('steps')")
        .all()
        .flatMap((column) => (typeof column.name === "string" ? [column.name] : [])),
    );
    const hasStatus = columns.has("status");
    const hasFormat = columns.has("step_format");
    const row = database
      .prepare(
        `SELECT idx, step_type AS type, ${hasStatus ? "status" : "NULL"} AS status,
           ${hasFormat ? "step_format" : "NULL"} AS format,
           substr(step_payload, 1, ?) AS payload
         FROM steps WHERE idx > ? ORDER BY idx DESC LIMIT 1`,
      )
      .get(MAX_ERROR_PAYLOAD_BYTES, index);
    if (typeof row?.type !== "number") return undefined;
    const status = typeof row.status === "number" ? row.status : null;
    // A DONE planner step with tool calls still expects tool execution, not turn completion.
    let plannerFinal = row.type === PLANNER_RESPONSE_STEP_TYPE && status === DONE_STEP_STATUS;
    // A steer's reply only counts once agy has read the steer.
    if (plannerFinal && steered) {
      plannerFinal =
        typeof row.idx === "number" &&
        database
          .prepare("SELECT 1 FROM steps WHERE idx > ? AND idx < ? AND step_type = ? LIMIT 1")
          .get(index, row.idx, USER_INPUT_STEP_TYPE) !== undefined;
    }
    if (plannerFinal && hasFormat) {
      if (row.format !== 0 || typeof row.idx !== "number") {
        plannerFinal = false;
      } else {
        const full = database
          .prepare(
            "SELECT step_payload AS payload FROM steps WHERE idx = ? AND length(step_payload) <= ?",
          )
          .get(row.idx, MAX_PLANNER_PAYLOAD_BYTES);
        plannerFinal =
          full?.payload instanceof Uint8Array &&
          antigravityPlannerStepHasToolCalls(full.payload) === false;
      }
    }
    const reachedModel =
      database
        .prepare("SELECT 1 FROM steps WHERE idx > ? AND step_type = ? LIMIT 1")
        .get(turnStartIndex, PLANNER_RESPONSE_STEP_TYPE) !== undefined;
    return {
      type: row.type,
      status,
      payload: row.payload instanceof Uint8Array ? row.payload : null,
      reachedModel,
      plannerFinal,
    };
  };

function resetAtFrom(text: string, now: DateTime.Utc | undefined): string | undefined {
  // makeProviderFailure drops a timestamp that does not parse, so fall back to the delay.
  const timestamp = RESET_TIMESTAMP.exec(text)?.[1];
  if (timestamp !== undefined && Option.isSome(DateTime.make(timestamp))) return timestamp;
  const delay =
    RESET_DELAY.exec(text)?.[1] ?? RETRY_DELAY.exec(text)?.[1] ?? RESETS_IN.exec(text)?.[1];
  if (delay === undefined || now === undefined) return undefined;
  let delayMs = 0;
  for (const [, amount, unit] of delay.matchAll(GO_DURATION_PART)) {
    delayMs += Number(amount) * (GO_DURATION_UNIT_MS[unit!] ?? 0);
  }
  return delayMs > 0 ? DateTime.formatIso(DateTime.add(now, { milliseconds: delayMs })) : undefined;
}

// Reorders STATUS_ERROR's groups to API_ERROR's: HTTP status, message, status name.
function statusError(text: string) {
  const match = STATUS_ERROR.exec(text);
  return match === null ? null : ([match[0], match[2], match[3], match[1]] as const);
}

function balancedJsonObject(text: string, start: number): string | undefined {
  let depth = 0;
  let inString = false;
  let escaped = false;
  for (let i = start; i < text.length; i += 1) {
    const ch = text[i];
    if (inString) {
      if (escaped) {
        escaped = false;
      } else if (ch === "\\") {
        escaped = true;
      } else if (ch === '"') {
        inString = false;
      }
      continue;
    }
    if (ch === '"') {
      inString = true;
    } else if (ch === "{") {
      depth += 1;
    } else if (ch === "}") {
      depth -= 1;
      if (depth === 0) return text.slice(start, i + 1);
    }
  }
  return undefined;
}

function verificationErrorInfo(text: string) {
  for (const match of text.matchAll(ERROR_JSON_START)) {
    const json = balancedJsonObject(text, match.index);
    if (json === undefined) continue;
    const response = Option.getOrUndefined(decodeVerificationError(json));
    if (response === undefined) continue;
    for (const detail of response.error.details) {
      const info = Option.getOrUndefined(decodeVerificationErrorInfo(detail));
      if (info !== undefined) return info;
    }
  }
  return undefined;
}

/** The router's cooldown reason for a Google API error that is not a spent quota. */
function apiErrorReason(
  httpStatus: number,
  status: string,
  transientNotFound: boolean,
): OrchestrationV2ProviderFailureReason {
  if (httpStatus === 404 || status === "NOT_FOUND") {
    return transientNotFound ? "transient" : "not_found";
  }
  if (httpStatus === 401 || status === "UNAUTHENTICATED") return "auth";
  if (httpStatus === 403 || status === "PERMISSION_DENIED") return "forbidden";
  if (httpStatus === 503 || status === "UNAVAILABLE") return "overloaded";
  if (httpStatus >= 500 || status === "INTERNAL" || status === "DEADLINE_EXCEEDED") {
    return "transient";
  }
  if (httpStatus >= 400 || status === "INVALID_ARGUMENT" || status === "FAILED_PRECONDITION") {
    return "validation";
  }
  return "other";
}

/** How an Antigravity turn failed, read from its session log. */
interface AntigravityTurnFailure {
  readonly failure: OrchestrationV2ProviderFailure;
  readonly threadDisposition: "reusable" | "broken";
  readonly resumeWith?: string;
}

function turnFailure(
  stopReason: EffectAcpSchema.StopReason,
  step: LastStep | undefined,
  now: DateTime.Utc | undefined,
): AntigravityTurnFailure | undefined {
  const errorText =
    step?.type === ERROR_STEP_TYPE
      ? new TextDecoder().decode(step.payload ?? new Uint8Array())
      : undefined;
  // The agent maps only the SDK's QUOTA_EXHAUSTED stop reason to `refusal`.
  if (errorText === undefined && stopReason !== "refusal") return undefined;
  const text = errorText ?? "";
  const apiError = API_ERROR.exec(text) ?? statusError(text);
  const reusable = (failure: OrchestrationV2ProviderFailure) =>
    ({ failure, threadDisposition: "reusable" }) as const;
  const quotaMessage = apiError?.[2]?.trim();
  if (
    apiError?.[1] === "429" &&
    apiError[3] === "RESOURCE_EXHAUSTED" &&
    quotaMessage !== undefined &&
    INDIVIDUAL_QUOTA.test(quotaMessage) &&
    RESETS_IN.test(quotaMessage)
  ) {
    return reusable({
      ...makeProviderFailure({
        class: "usage_limit",
        reason: "usage_limit",
        message: "You have reached your Antigravity quota for this period.",
        code: "RESOURCE_EXHAUSTED",
        retryable: true,
        // The group's own reset outranks a generic retry hint elsewhere in the payload.
        resetAt: resetAtFrom(quotaMessage, now) ?? resetAtFrom(text, now) ?? null,
      }),
      usageLimitWindow: QUOTA_GROUP_WINDOW,
    });
  }
  if (stopReason === "refusal" || QUOTA_EXHAUSTED.test(text)) {
    return reusable(
      makeProviderFailure({
        class: "usage_limit",
        reason: "usage_limit",
        message: "You have reached your Antigravity quota for this period.",
        code: apiError?.[3] ?? "QUOTA_EXHAUSTED",
        retryable: true,
        resetAt: resetAtFrom(text, now) ?? null,
      }),
    );
  }
  if (INVALID_THINKING_SIGNATURE.test(text)) {
    return {
      failure: makeProviderFailure({
        class: "provider_error",
        // The broken saved session refuses the request; the account is fine.
        reason: "validation",
        message:
          "Antigravity's saved conversation can no longer be sent to the model. The next message starts a fresh Antigravity session with this thread's context.",
        code: "INVALID_THINKING_SIGNATURE",
        retryable: true,
      }),
      threadDisposition: "broken",
    };
  }
  if (INLINE_MEDIA_BUDGET_EXCEEDED.test(text)) {
    return {
      failure: makeProviderFailure({
        class: "provider_error",
        // The broken saved session refuses the request; the account is fine.
        reason: "validation",
        message:
          "Antigravity's saved conversation holds more images, audio or video than it can send to the model. The next message starts a fresh Antigravity session with this thread's context.",
        code: "INLINE_MEDIA_BUDGET_EXCEEDED",
        retryable: true,
      }),
      threadDisposition: "broken",
    };
  }
  const verification = verificationErrorInfo(text);
  if (verification !== undefined) {
    return reusable(
      makeProviderFailure({
        class: "permission_error",
        reason: "auth",
        message: "Verify your Google account, then retry this turn.",
        code: "VALIDATION_REQUIRED",
        retryable: false,
        verificationUrl: verification.metadata?.validation_url,
      }),
    );
  }
  if (EXPIRED_ACCESS_TOKEN.test(text)) {
    return reusable(
      makeProviderFailure({
        class: "permission_error",
        reason: "auth",
        message:
          "Antigravity's Google sign-in expired before it was renewed. Retry, or sign in again.",
        code: "TOKEN_EXPIRED",
        retryable: true,
      }),
    );
  }
  if (apiError === null) {
    const streamIdleTimeout = STREAM_IDLE_TIMEOUT.test(text);
    if (streamIdleTimeout || NETWORK_ISSUE_BANNER.test(text) || TRANSPORT_ERROR_LINE.test(text)) {
      const failure = makeProviderFailure({
        class: "transport_error",
        message: streamIdleTimeout
          ? "Antigravity timed out waiting for a response from the server. Retry this turn."
          : "There was a network issue connecting to Antigravity. Retry this turn.",
        code: streamIdleTimeout ? "STREAM_IDLE_TIMEOUT" : "NETWORK_ERROR",
        retryable: true,
      });
      return step?.reachedModel === true
        ? { failure, threadDisposition: "reusable", resumeWith: "continue" }
        : reusable(failure);
    }
    return reusable(
      makeProviderFailure({
        class: "provider_error",
        message: "Antigravity stopped this turn because of an error.",
      }),
    );
  }
  const [, httpStatus, message, status] = apiError;
  const rateLimited = httpStatus === "429" || status === "RESOURCE_EXHAUSTED";
  // A 404 before the model answered is an unknown or unentitled model; after, a transient edge error.
  const transientNotFound = httpStatus === "404" && step?.reachedModel === true;
  const failure = makeProviderFailure({
    class: rateLimited ? "usage_limit" : "provider_error",
    reason: rateLimited
      ? "usage_limit"
      : apiErrorReason(Number.parseInt(httpStatus!, 10), status!, transientNotFound),
    message: message!.trim(),
    code: status ?? null,
    retryable: rateLimited || transientNotFound || Number(httpStatus) >= 500,
    resetAt: resetAtFrom(text, now) ?? null,
  });
  return transientNotFound
    ? { failure, threadDisposition: "reusable", resumeWith: "continue" }
    : reusable(failure);
}

const REFUSED_PROMPT_MESSAGE =
  "Google refused this prompt as RESOURCE_EXHAUSTED, but the account still has quota. Rephrase the request or start a new thread; switching accounts does not help.";

/**
 * Google answers RESOURCE_EXHAUSTED to some prompts on accounts with quota left (port plan §5.6), so
 * a quota failure stays a usage limit only while `usage --json` shows the model's group spent (or
 * cannot tell). "Individual quota reached" skips the read. A confirmed spend cools only that model.
 */
const refusedPromptUnlessSpent = (
  outcome: AntigravityTurnFailure | undefined,
  quotaSpent: Effect.Effect<boolean | undefined> | undefined,
): Effect.Effect<AntigravityTurnFailure | undefined> =>
  outcome?.failure.reason !== "usage_limit" ||
  outcome.failure.usageLimitWindow === QUOTA_GROUP_WINDOW ||
  quotaSpent === undefined
    ? Effect.succeed(outcome)
    : Effect.map(quotaSpent, (spent): AntigravityTurnFailure =>
        spent === false
          ? {
              failure: makeProviderFailure({
                class: "provider_error",
                reason: "refused_prompt",
                message: REFUSED_PROMPT_MESSAGE,
                code: outcome.failure.code,
                retryable: false,
              }),
              threadDisposition: "reusable",
            }
          : spent === true
            ? { ...outcome, failure: { ...outcome.failure, usageLimitWindow: QUOTA_GROUP_WINDOW } }
            : outcome,
      );

const QUOTA_READ_TIMEOUT = "10 seconds";
// Google cuts a group off short of 100% used (`gemini-weekly` read 99.58%). A false "spent" only
// cools the failed model on the account and moves the turn; a false "quota left" strands it.
const QUOTA_SPENT_PERCENT = 95;

/**
 * Whether `usage --json` shows the group that meters `model` spent, for `watchAntigravityPromptOutcome`.
 * A read that times out or fails, or has no group for the model, answers undefined: the limit stands.
 */
export const quotaSpentFromUsage = (
  readUsage: Effect.Effect<ServerProviderUsageLimits>,
  model: string | undefined,
): Effect.Effect<boolean | undefined> =>
  model === undefined
    ? Effect.logWarning(
        "Antigravity quota read skipped for an unknown model; keeping the usage limit.",
      ).pipe(Effect.as(undefined))
    : readUsage.pipe(
        Effect.timeoutOption(QUOTA_READ_TIMEOUT),
        Effect.flatMap((read) => {
          if (Option.isNone(read)) {
            return Effect.logWarning(
              "Antigravity quota read timed out; keeping the usage limit.",
            ).pipe(Effect.as(undefined));
          }
          const usage = read.value;
          const groups = usage.windows.filter(
            (window) => antigravityBucketMeters(window.id, model) === true,
          );
          if (usage.unavailable !== undefined || groups.length === 0) {
            return Effect.logWarning("Antigravity quota read failed; keeping the usage limit.", {
              reason: usage.unavailable?.reason ?? "no quota group for the model",
            }).pipe(Effect.as(undefined));
          }
          return Effect.succeed(groups.some((window) => window.usedPercent >= QUOTA_SPENT_PERCENT));
        }),
      );

const conversationSegments = ["antigravity-acp", "conversations"];

type PromptOutcomeCheck = (
  result: EffectAcpSchema.PromptResponse,
  options?: { readonly retired?: boolean },
) => Effect.Effect<AntigravityTurnFailure | undefined | "completed">;

interface PromptBaseline {
  readonly root: string;
  readonly sessionId: string;
  readonly identity: { readonly dev: number; readonly ino: number } | undefined;
  readonly startIndex: number;
}

// Where each check's prompt started, so a prompt-steer can read the whole turn.
const promptBaselines = new WeakMap<PromptOutcomeCheck, PromptBaseline>();

/**
 * Antigravity reports an upstream API failure as a chat message and `end_turn`. Its
 * session log ends that turn with an error step, so the check reads only steps the
 * current prompt added, read-only, from this session's own unlinked database. Without
 * that evidence a typed `refusal` still fails the turn.
 */
export const watchAntigravityPromptOutcome = Effect.fn("AntigravityTurnOutcome.watch")(function* (
  profileDirectory: string,
  sessionId: string,
  turnStart?: PromptOutcomeCheck,
  // Whether `usage --json` shows the model's group spent (`quotaSpentFromUsage`); read only for quota failures.
  quotaSpent?: Effect.Effect<boolean | undefined>,
) {
  const typedOnly: PromptOutcomeCheck = (result) =>
    DateTime.now.pipe(
      Effect.flatMap((now) =>
        refusedPromptUnlessSpent(turnFailure(result.stopReason, undefined, now), quotaSpent),
      ),
    );
  if (!NATIVE_SESSION_ID.test(sessionId)) return typedOnly;
  const segments = [...conversationSegments, `${sessionId}.db`];
  const before = yield* Effect.tryPromise({
    try: async () => {
      const root = await antigravityProfileRoot(profileDirectory);
      if (root === undefined) return undefined;
      if ((await antigravityManagedPath(root, conversationSegments, "directory")) === undefined) {
        return undefined;
      }
      const database = await antigravityManagedPath(root, segments, "file");
      // A path that exists but fails the proof is a link or other foreign entry.
      if (database === undefined) {
        const present = await NodeFSP.lstat(NodePath.join(root, ...segments)).then(
          () => true,
          () => false,
        );
        return present ? undefined : { root, identity: undefined, startIndex: -1 };
      }
      return { root, identity: database.info, startIndex: undefined };
    },
    catch: sessionLogError,
  }).pipe(Effect.orElseSucceed(() => undefined));
  if (before === undefined) {
    yield* Effect.logWarning("The Antigravity session log is not this session's own file.");
    return typedOnly;
  }
  const startIndex =
    before.startIndex ??
    (yield* readSteps(NodePath.join(before.root, ...segments), lastStepIndex).pipe(
      Effect.map((index) => index ?? -1),
      Effect.orElseSucceed(() => undefined),
    ));
  if (startIndex === undefined) {
    yield* Effect.logWarning("Could not read the Antigravity session log before the prompt.");
    return typedOnly;
  }
  // A turn baseline from an earlier copy of this session's log has no bearing on this one.
  const turnBaseline = turnStart === undefined ? undefined : promptBaselines.get(turnStart);
  const turnStartIndex =
    turnBaseline !== undefined &&
    turnBaseline.root === before.root &&
    turnBaseline.sessionId === sessionId &&
    turnBaseline.startIndex <= startIndex &&
    (turnBaseline.identity === undefined ||
      (before.identity !== undefined &&
        turnBaseline.identity.dev === before.identity.dev &&
        turnBaseline.identity.ino === before.identity.ino))
      ? turnBaseline.startIndex
      : startIndex;
  const check: PromptOutcomeCheck = Effect.fn("AntigravityTurnOutcome.check")(function* (
    result: EffectAcpSchema.PromptResponse,
    options?: { readonly retired?: boolean },
  ) {
    // The same file as before the prompt, or one this prompt created, still unlinked.
    const after = yield* Effect.tryPromise({
      try: () => antigravityManagedPath(before.root, segments, "file"),
      catch: sessionLogError,
    }).pipe(Effect.orElseSucceed(() => undefined));
    const sameFile =
      after !== undefined &&
      (before.identity === undefined ||
        (after.info.dev === before.identity.dev && after.info.ino === before.identity.ino));
    const step = sameFile
      ? yield* readSteps(
          after.path,
          lastStepAfter(startIndex, turnStartIndex, turnStart !== undefined),
        ).pipe(
          Effect.tapError(() =>
            Effect.logWarning("Could not read the Antigravity session log after the prompt."),
          ),
          Effect.orElseSucceed(() => undefined),
        )
      : undefined;
    // A retired prompt's check runs long after the error, so a relative delay has no anchor.
    const retired = options?.retired === true;
    const now = retired ? undefined : yield* DateTime.now;
    const failure = yield* refusedPromptUnlessSpent(
      turnFailure(result.stopReason, step, now),
      quotaSpent,
    );
    // The reply finished but session/prompt never answered.
    const finished = retired && failure === undefined && step?.plannerFinal === true;
    return finished ? ("completed" as const) : failure;
  });
  promptBaselines.set(check, {
    root: before.root,
    sessionId,
    identity: before.identity,
    startIndex,
  });
  return check;
});
