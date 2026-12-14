/**
 * Decides whether a failed turn moves and where: another account of the same harness, then the
 * next model on that harness, then another harness. Pure apart from the routing callback, so the
 * worker and the orchestrator's guard share it.
 */
import {
  ANY_ACCOUNT_DRIVERS,
  anyAccountDriverOf,
  anyAccountInstanceId,
  CommandId,
  type FallbackTriggers,
  MessageId,
  type ModelSelection,
  ORCHESTRATION_V2_MAX_FALLBACKS_PER_TURN,
  type OrchestrationV2Command,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2ProviderFailureReason,
  type OrchestrationV2Run,
  type OrchestrationV2RunFallback,
  type OrchestrationV2ThreadProjection,
  type ProviderDriverKind,
  type ProviderInstanceId,
  type SwitchBack,
} from "@noli/contracts";
import {
  latestExecutedRun,
  latestRootProviderFailure,
  movedByFallback,
} from "@noli/shared/orchestrationV2ThreadError";
import * as Effect from "effect/Effect";

import { isActiveRun } from "./CommandPolicy.ts";

/** Which `switchWhen` trigger covers a failure reason; a rejected request or prompt has none. */
export const fallbackTriggered = (
  reason: OrchestrationV2ProviderFailureReason,
  switchWhen: FallbackTriggers,
): boolean => {
  switch (reason) {
    case "usage_limit":
    case "rate_limited":
      return switchWhen.limitReached;
    case "auth":
    case "forbidden":
    case "not_found":
    case "transient":
      return switchWhen.unavailable;
    case "overloaded":
      return switchWhen.overloaded;
    case "validation":
    case "refused_prompt":
    case "other":
      return false;
  }
};

/**
 * File edits are recorded as `file_change` items or in the run's checkpoint. A command can still
 * have written files unseen; re-sending such a turn is the accepted risk of keeping work moving.
 */
export const madeFileChanges = (
  run: OrchestrationV2Run,
  projection: Pick<OrchestrationV2ThreadProjection, "turnItems" | "checkpoints">,
) =>
  projection.turnItems.some((item) => item.runId === run.id && item.type === "file_change") ||
  projection.checkpoints.some(
    (checkpoint) =>
      checkpoint.runId === run.id &&
      checkpoint.conversationOnly !== true &&
      checkpoint.files.length > 0,
  );

/** Only a prompt someone wrote is re-sent; wakes, `/` commands and resumes are not turns to move. */
const resendable = (
  message: OrchestrationV2ConversationMessage | undefined,
): message is OrchestrationV2ConversationMessage =>
  message !== undefined &&
  message.role === "user" &&
  message.notification === undefined &&
  message.delegatedCompletion === undefined &&
  message.idleCompaction === undefined &&
  !message.text.trimStart().startsWith("/") &&
  (message.text.trim().length > 0 || message.attachments.length > 0);

export interface FallbackSource {
  readonly run: OrchestrationV2Run;
  readonly reason: OrchestrationV2ProviderFailureReason;
  readonly message: OrchestrationV2ConversationMessage;
  /** The new run's place in the user turn's chain of fallbacks. */
  readonly count: number;
}

/**
 * The failed run a fallback may re-send, or null. It must be the thread's latest run, failed for a
 * reason `switchWhen` enables, with no fallback yet, no file changes, fewer than three fallbacks
 * before it, nothing live after it, and a thread that is open with no question pending. A stopped
 * run is `interrupted` or `cancelled`, never `failed`, so a user cancel never moves.
 */
export const fallbackSource = (
  projection: Pick<
    OrchestrationV2ThreadProjection,
    "thread" | "runs" | "turnItems" | "messages" | "checkpoints" | "runtimeRequests"
  >,
  switchWhen: FallbackTriggers,
): FallbackSource | null => {
  const { thread, runs } = projection;
  if (thread.archivedAt !== null || thread.deletedAt !== null) return null;
  if (thread.settledOverride === "settled") return null;
  if (projection.runtimeRequests.some((request) => request.status === "pending")) return null;
  const run = latestExecutedRun(runs);
  if (run?.status !== "failed" || movedByFallback(run, runs)) return null;
  if (runs.some(isActiveRun)) return null;
  const count = (run.fallback?.count ?? 0) + 1;
  if (count > ORCHESTRATION_V2_MAX_FALLBACKS_PER_TURN) return null;
  const reason = latestRootProviderFailure(run, projection.turnItems)?.reason;
  if (reason === undefined || !fallbackTriggered(reason, switchWhen)) return null;
  if (madeFileChanges(run, projection)) return null;
  const message = projection.messages.find((candidate) => candidate.id === run.userMessageId);
  if (!resendable(message)) return null;
  return { run, reason, message, count };
};

export interface FallbackTarget {
  readonly step: OrchestrationV2RunFallback["step"];
  /** A real instance: "any account" is already routed. */
  readonly selection: ModelSelection;
}

export interface FallbackRoute {
  readonly selection: ModelSelection;
  /** Nothing can serve now; the router only named what frees up first. */
  readonly soonestOnly: boolean;
}

const selectionKey = (selection: ModelSelection) =>
  `${selection.instanceId}\u0000${selection.model}`;

/** The runs of one user turn's prompt: `run` and each run it moved from, newest first. */
export const fallbackChain = (
  run: OrchestrationV2Run,
  runs: ReadonlyArray<OrchestrationV2Run>,
): ReadonlyArray<OrchestrationV2Run> => {
  const chain: Array<OrchestrationV2Run> = [];
  let current: OrchestrationV2Run | undefined = run;
  while (current !== undefined && chain.length <= ORCHESTRATION_V2_MAX_FALLBACKS_PER_TURN) {
    chain.push(current);
    const previousId: OrchestrationV2Run["id"] | undefined = current.fallback?.ofRunId;
    current =
      previousId === undefined ? undefined : runs.find((candidate) => candidate.id === previousId);
  }
  return chain;
};

/**
 * The first step that can serve, in order: the same model on another account of the harness
 * (never the account that just failed), each model of the chain on the
 * same harness, then each chain entry on another harness. A step the router can only serve once
 * something resets, or one this turn already ran on, is skipped.
 */
export const planFallback = Effect.fnUntraced(function* <E, R>(input: {
  readonly source: FallbackSource;
  readonly runs: ReadonlyArray<OrchestrationV2Run>;
  readonly chain: ReadonlyArray<ModelSelection>;
  /** The harness of an enabled instance or of "any account"; undefined skips the entry. */
  readonly driverOf: (instanceId: ProviderInstanceId) => ProviderDriverKind | undefined;
  /** Step 1 asks the router to skip the failed account, whether or not it is cooling yet. */
  readonly route: (
    selection: ModelSelection,
    options: { readonly excludeFailedAccount: boolean },
  ) => Effect.Effect<FallbackRoute | undefined, E, R>;
}) {
  const { run } = input.source;
  const driver = input.driverOf(run.providerInstanceId);
  if (driver === undefined) return undefined;
  const tried = new Set(
    fallbackChain(run, input.runs).map((ranRun) => selectionKey(ranRun.modelSelection)),
  );
  const onDriver = (selection: ModelSelection) => input.driverOf(selection.instanceId) === driver;
  const accountStep = ANY_ACCOUNT_DRIVERS.includes(driver);
  const requests: ReadonlyArray<ModelSelection> = [
    ...(accountStep ? [{ ...run.modelSelection, instanceId: anyAccountInstanceId(driver) }] : []),
    ...input.chain.filter(onDriver),
    ...input.chain.filter(
      (selection) => !onDriver(selection) && input.driverOf(selection.instanceId) !== undefined,
    ),
  ];
  for (const [index, requested] of requests.entries()) {
    const routed = yield* input.route(requested, {
      excludeFailedAccount: accountStep && index === 0,
    });
    if (routed === undefined || routed.soonestOnly || tried.has(selectionKey(routed.selection))) {
      continue;
    }
    const step: FallbackTarget["step"] = !onDriver(requested)
      ? "driver"
      : routed.selection.model === run.modelSelection.model
        ? "account"
        : "model";
    return { step, selection: routed.selection } satisfies FallbackTarget;
  }
  return undefined;
});

/**
 * Re-sends the failed turn's prompt on the target. Each try has its own command id; the
 * orchestrator's guard refuses a second fallback of the same run.
 */
export const fallbackCommand = (
  threadId: OrchestrationV2Run["threadId"],
  source: FallbackSource,
  target: FallbackTarget,
  attempt: number,
): Extract<OrchestrationV2Command, { readonly type: "message.dispatch" }> => ({
  type: "message.dispatch",
  commandId: CommandId.make(`fallback:${source.run.id}:${attempt}`),
  messageId: MessageId.make(`fallback:${source.run.id}`),
  threadId,
  text: source.message.text,
  ...(source.message.context === undefined ? {} : { context: source.message.context }),
  attachments: source.message.attachments,
  modelSelection: target.selection,
  fallback: {
    ofRunId: source.run.id,
    reason: source.reason,
    step: target.step,
    count: source.count,
    to: target.selection,
  },
  // A plan turn that moved still plans, then hands off as armed.
  ...(source.run.prewalk?.phase === "plan" ? { prewalk: source.run.prewalk } : {}),
  dispatchMode: { type: "start_immediately" },
  createdBy: "agent",
  creationSource: "server",
});

/**
 * The thread's own pick after a fallback. `when_available` keeps it, so the next user turn goes
 * back to it. `never` stays on the fallback; a thread on "any account" keeps that while the
 * harness is the same, since the router keeps the account it last ran on.
 */
export const threadSelectionAfterFallback = (input: {
  readonly thread: ModelSelection;
  readonly ranOn: ModelSelection;
  readonly step: OrchestrationV2RunFallback["step"];
  readonly switchBack: SwitchBack;
}): ModelSelection =>
  input.switchBack === "when_available"
    ? input.thread
    : input.step !== "driver" && anyAccountDriverOf(input.thread.instanceId) !== undefined
      ? { ...input.ranOn, instanceId: input.thread.instanceId }
      : input.ranOn;
