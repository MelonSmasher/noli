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
  MessageId,
  type ModelSelection,
  ORCHESTRATION_V2_MAX_FALLBACKS_PER_TURN,
  ORCHESTRATION_V2_MAX_STALLED_FALLBACKS,
  type OrchestrationV2Command,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2ProviderFailureReason,
  type OrchestrationV2ProviderThread,
  type OrchestrationV2Run,
  type OrchestrationV2RunFallback,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2TurnItem,
  type ProviderDriverKind,
  type ProviderInstanceId,
  type RoutingPolicy,
  type SwitchBack,
  type UsageLimitAction,
} from "@noli/contracts";
import {
  latestExecutedRun,
  latestRootProviderFailure,
  movedByFallback,
} from "@noli/shared/orchestrationV2ThreadError";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";

import { isActiveRun } from "./CommandPolicy.ts";
import { isBufferedProviderNotification } from "./NotificationMailbox.ts";

export interface FallbackPolicy {
  readonly switchWhen: RoutingPolicy["switchWhen"];
  readonly onUsageLimit: UsageLimitAction;
}

/** The fallback policy from settings: routing's triggers, and the usage-limit choice beside them. */
export const fallbackPolicyOf = (settings: {
  readonly accountRouting: RoutingPolicy;
  readonly onUsageLimit: UsageLimitAction;
}): FallbackPolicy => ({
  switchWhen: settings.accountRouting.switchWhen,
  onUsageLimit: settings.onUsageLimit,
});

/** Whether the policy moves a turn that failed for `reason`; a rejected request or prompt never moves. */
export const fallbackTriggered = (
  reason: OrchestrationV2ProviderFailureReason,
  policy: FallbackPolicy,
): boolean => {
  const switchWhen = policy.switchWhen;
  switch (reason) {
    case "usage_limit":
      return policy.onUsageLimit !== "wait";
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
 * have written files unseen.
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

/** Items a run records only by doing work; assistant text is not one, as a limit arrives as text. */
export const FALLBACK_WORK_ITEM_TYPES = [
  "command_execution",
  "file_change",
  "dynamic_tool",
  "web_search",
  "file_search",
  "subagent",
] as const satisfies ReadonlyArray<OrchestrationV2TurnItem["type"]>;

const WORK_ITEM_TYPES: ReadonlySet<string> = new Set(FALLBACK_WORK_ITEM_TYPES);

/**
 * A run that did work: a re-sent prompt would repeat it, so the turn continues instead. A command
 * can still have changed things unseen; that is the accepted risk of keeping work moving.
 */
export const madeProgress = (
  run: OrchestrationV2Run,
  projection: Pick<OrchestrationV2ThreadProjection, "turnItems" | "checkpoints">,
) =>
  projection.turnItems.some((item) => item.runId === run.id && WORK_ITEM_TYPES.has(item.type)) ||
  madeFileChanges(run, projection);

/**
 * A `/` command and compaction are not turns to move. A notification's text is no command, however
 * it starts, and neither is a prompt this chain already re-sent.
 */
const resendable = (
  message: OrchestrationV2ConversationMessage | undefined,
  run: Pick<OrchestrationV2Run, "fallback">,
): message is OrchestrationV2ConversationMessage =>
  message !== undefined &&
  message.role === "user" &&
  message.idleCompaction === undefined &&
  (message.notification !== undefined ||
    message.delegatedCompletion !== undefined ||
    run.fallback !== undefined ||
    !message.text.trimStart().startsWith("/")) &&
  (message.text.trim().length > 0 || message.attachments.length > 0);

/** A turn that did work continues whatever started it, except compaction, which is not a task. */
const continuable = (
  message: OrchestrationV2ConversationMessage | undefined,
): message is OrchestrationV2ConversationMessage =>
  message !== undefined && message.role === "user" && message.idleCompaction === undefined;

export interface FallbackSource {
  readonly run: OrchestrationV2Run;
  readonly reason: OrchestrationV2ProviderFailureReason;
  readonly message: OrchestrationV2ConversationMessage;
  /** The new run's place in the user turn's chain of fallbacks. */
  readonly count: number;
  /** `continue` when the failed run did work, so the new run picks up instead of starting over. */
  readonly mode: "resend" | "continue";
  /**
   * Fallbacks in a row, the new one included, that follow runs which did no work. A run refused
   * for its account's sign-in does not count.
   */
  readonly stalled: number;
}

/**
 * The failed run a fallback may move, or null: the latest run, failed for a reason the policy
 * moves, not moved yet, under the caps, on an open thread with nothing pending. One that did work
 * continues; one that did none re-sends its prompt. A user cancel is never `failed`, so never moves.
 */
export const fallbackSource = (
  projection: Pick<
    OrchestrationV2ThreadProjection,
    "thread" | "runs" | "turnItems" | "messages" | "checkpoints" | "runtimeRequests"
  >,
  policy: FallbackPolicy,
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
  if (reason === undefined || !fallbackTriggered(reason, policy)) return null;
  const message = projection.messages.find((candidate) => candidate.id === run.userMessageId);
  if (madeProgress(run, projection)) {
    return continuable(message)
      ? { run, reason, message, count, mode: "continue", stalled: 0 }
      : null;
  }
  const previous = run.fallback === undefined ? 0 : (run.fallback.stalled ?? run.fallback.count);
  // An account refused for its sign-in did nothing and is not tried again, so finding the next
  // usable account never runs out of stalled moves; the per-turn cap still bounds the chain.
  const stalled = reason === "auth" ? previous : previous + 1;
  if (stalled > ORCHESTRATION_V2_MAX_STALLED_FALLBACKS || !resendable(message, run)) return null;
  return { run, reason, message, count, mode: "resend", stalled };
};

/** How long a move waits for a command the agent is waiting for. */
const AWAITED_COMMAND_GRACE_MS = 2 * 60_000;

/**
 * How much longer the failed run's move waits, counted from when that run ended. Agents, monitors,
 * timers and commands nobody waits for hold nothing: they may never end, and the account that runs
 * them is spent.
 */
export const awaitedCommandWaitMs = (input: {
  readonly failed: Pick<
    OrchestrationV2Run,
    "providerInstanceId" | "providerThreadId" | "completedAt"
  >;
  readonly providerThreads: ReadonlyArray<
    Pick<OrchestrationV2ProviderThread, "providerInstanceId" | "pendingBackgroundTasks">
  >;
  readonly openItems: ReadonlyArray<OrchestrationV2TurnItem>;
  readonly nowMs: number;
}): number => {
  const { failed, providerThreads, openItems, nowMs } = input;
  const awaited =
    providerThreads.some(
      (row) =>
        row.providerInstanceId === failed.providerInstanceId &&
        row.pendingBackgroundTasks?.some(
          (task) => task.kind === "command" && task.awaited === true && task.finished === undefined,
        ),
    ) ||
    openItems.some(
      (item) =>
        item.type === "command_execution" &&
        item.providerThreadId === failed.providerThreadId &&
        item.monitor !== true &&
        item.completionWake === "always",
    );
  if (!awaited || failed.completedAt === null) return 0;
  return Math.max(0, DateTime.toEpochMillis(failed.completedAt) + AWAITED_COMMAND_GRACE_MS - nowMs);
};

export interface FallbackTarget {
  readonly step: OrchestrationV2RunFallback["step"];
  /** A real instance: "any account" is already routed. */
  readonly selection: ModelSelection;
}

export interface FallbackRoute {
  readonly selection: ModelSelection;
  /** Nothing can serve now; the router only named what frees up first, at `availableAt`. */
  readonly soonestOnly: boolean;
  readonly availableAt?: number | undefined;
}

export interface FallbackPlan {
  /** Where the turn moves now. */
  readonly target?: FallbackTarget;
  /** Nothing serves now: the harness's account that frees up first, other than the failed one. */
  readonly soonest?: FallbackTarget & { readonly availableAt: number };
}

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
 * The selections this attempt already failed on: the failed run's, and those of the runs before it
 * that did no work either. A run that did work starts afresh, so an account that has reset since
 * can take the turn again; each spent account cools until its reset meanwhile.
 */
export const triedSelections = (
  source: Pick<FallbackSource, "run" | "mode">,
  runs: ReadonlyArray<OrchestrationV2Run>,
): ReadonlyArray<ModelSelection> => {
  const tried = [source.run.modelSelection];
  if (source.mode === "continue") return tried;
  for (const ranRun of fallbackChain(source.run, runs)) {
    // A continue followed a run that did work: the attempt starts there.
    if (ranRun.fallback === undefined || ranRun.fallback.mode === "continue") break;
    const previous = runs.find((candidate) => candidate.id === ranRun.fallback?.ofRunId);
    if (previous !== undefined) tried.push(previous.modelSelection);
  }
  return tried;
};

/**
 * The first step that can serve: the same model on another account (never one this attempt
 * failed on), each chain model on the harness, then each on another harness. Steps that serve only
 * after a reset, or that this attempt ran on, are skipped; `soonest` names the account freeing up first.
 */
export const planFallback = Effect.fnUntraced(function* <E, R>(input: {
  readonly source: FallbackSource;
  readonly runs: ReadonlyArray<OrchestrationV2Run>;
  readonly chain: ReadonlyArray<ModelSelection>;
  /** The harness of an enabled instance or of "any account"; undefined skips the entry. */
  readonly driverOf: (instanceId: ProviderInstanceId) => ProviderDriverKind | undefined;
  /** The slug a selection's model resolves to on its instance, so an alias matches its slug. */
  readonly modelOf?: (selection: ModelSelection) => string;
  /**
   * The failure cools the whole failed account. Its cooldown may not be recorded yet, so every
   * later entry skips that account too.
   */
  readonly failedAccountOut?: boolean;
  /** Step 1 asks the router to skip these accounts, whether or not they are cooling yet. */
  readonly route: (
    selection: ModelSelection,
    options: { readonly excludeInstanceIds: ReadonlyArray<ProviderInstanceId> },
  ) => Effect.Effect<FallbackRoute | undefined, E, R>;
}) {
  const { run } = input.source;
  const driver = input.driverOf(run.providerInstanceId);
  if (driver === undefined) return {} satisfies FallbackPlan;
  const modelOf = input.modelOf ?? ((selection: ModelSelection) => selection.model);
  const keyOf = (selection: ModelSelection) => `${selection.instanceId}\u0000${modelOf(selection)}`;
  const triedRuns = triedSelections(input.source, input.runs);
  const tried = new Set(triedRuns.map(keyOf));
  const onDriver = (selection: ModelSelection) => input.driverOf(selection.instanceId) === driver;
  const accountStep = ANY_ACCOUNT_DRIVERS.includes(driver);
  const triedAccounts = [
    ...new Set(
      triedRuns
        // An alias can name different models on different accounts: resolve it on each one.
        .filter(
          (selection) =>
            modelOf(selection) ===
            modelOf({ ...run.modelSelection, instanceId: selection.instanceId }),
        )
        .map((selection) => selection.instanceId),
    ),
  ];
  const requests: ReadonlyArray<ModelSelection> = [
    ...(accountStep ? [{ ...run.modelSelection, instanceId: anyAccountInstanceId(driver) }] : []),
    ...input.chain.filter(onDriver),
    ...input.chain.filter(
      (selection) => !onDriver(selection) && input.driverOf(selection.instanceId) !== undefined,
    ),
  ];
  let soonest: FallbackPlan["soonest"];
  for (const [index, requested] of requests.entries()) {
    const routed = yield* input.route(requested, {
      excludeInstanceIds:
        accountStep && index === 0
          ? triedAccounts
          : input.failedAccountOut === true
            ? [run.providerInstanceId]
            : [],
    });
    if (
      accountStep &&
      index === 0 &&
      routed?.soonestOnly === true &&
      routed.availableAt !== undefined &&
      Number.isFinite(routed.availableAt) &&
      !tried.has(keyOf(routed.selection))
    ) {
      soonest = { step: "account", selection: routed.selection, availableAt: routed.availableAt };
    }
    if (routed === undefined || routed.soonestOnly || tried.has(keyOf(routed.selection))) {
      continue;
    }
    const step: FallbackTarget["step"] = !onDriver(requested)
      ? "driver"
      : routed.selection.model === run.modelSelection.model
        ? "account"
        : "model";
    return { target: { step, selection: routed.selection } } satisfies FallbackPlan;
  }
  return (soonest === undefined ? {} : { soonest }) satisfies FallbackPlan;
});

/** What upstream's reset resume sends; a turn that did work picks up with it on the new target. */
export const FALLBACK_CONTINUE_TEXT = "Continue where you left off.";

/**
 * A buffered wake prompted nothing: its text only labels what the provider's own transcript holds.
 * The label goes along, since this turn may yet move to a harness without that transcript.
 */
const resentText = (message: OrchestrationV2ConversationMessage): string =>
  isBufferedProviderNotification(message)
    ? `${message.text}\n\n${FALLBACK_CONTINUE_TEXT}`
    : message.text;

/**
 * Re-sends the failed turn's prompt on the target, or continues a turn that did work. Each try needs
 * its own `tryId`, or a stored refusal answers it; the orchestrator refuses a second move of a run.
 */
export const fallbackCommand = (
  threadId: OrchestrationV2Run["threadId"],
  source: FallbackSource,
  target: FallbackTarget,
  tryId: string,
): Extract<OrchestrationV2Command, { readonly type: "message.dispatch" }> => ({
  type: "message.dispatch",
  commandId: CommandId.make(`fallback:${source.run.id}:${tryId}`),
  messageId: MessageId.make(`fallback:${source.run.id}`),
  threadId,
  ...(source.mode === "continue"
    ? { text: FALLBACK_CONTINUE_TEXT, attachments: [] }
    : {
        text: resentText(source.message),
        ...(source.message.context === undefined ? {} : { context: source.message.context }),
        attachments: source.message.attachments,
      }),
  modelSelection: target.selection,
  fallback: {
    ofRunId: source.run.id,
    reason: source.reason,
    step: target.step,
    count: source.count,
    to: target.selection,
    mode: source.mode,
    stalled: source.stalled,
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
