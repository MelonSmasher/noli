/**
 * Manual prewalk at the turn boundary: an armed turn plans in plan mode, then the server sends
 * the implementation turn with `sourcePlanRef` and a checklist. Pure, so the worker and the
 * orchestrator's guard share it.
 */
import {
  CommandId,
  MessageId,
  type ModelSelection,
  type OrchestrationV2Command,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2PlanArtifact,
  type OrchestrationV2PrewalkEndReason,
  type OrchestrationV2Run,
  type OrchestrationV2RunPrewalk,
  type OrchestrationV2ThreadProjection,
  type PrewalkPolicy,
} from "@noli/contracts";
import { latestExecutedRun, movedByFallback } from "@noli/shared/orchestrationV2ThreadError";

import { requestedSelection } from "../routing/AutoPrewalk.ts";
import { isActiveRun } from "./CommandPolicy.ts";
import { madeFileChanges } from "./FallbackPlan.ts";

type DispatchCommand = Extract<OrchestrationV2Command, { readonly type: "message.dispatch" }>;
type InterruptCommand = Extract<OrchestrationV2Command, { readonly type: "run.interrupt" }>;
type ProposedPlan = Extract<OrchestrationV2PlanArtifact, { readonly kind: "proposed_plan" }>;

/**
 * Automatic prewalk in `on` that plans on another model restarts the turn as Plan first: the plan
 * turn queues behind it, then the turn stops. Only while the turn is the thread's latest, is still
 * active and has changed no file; a restart would otherwise leave partial edits behind.
 */
export const autoPrewalkRestartCommands = (input: {
  readonly run: OrchestrationV2Run;
  readonly projection: Pick<OrchestrationV2ThreadProjection, "runs" | "turnItems" | "checkpoints">;
  readonly message: OrchestrationV2ConversationMessage | undefined;
}): readonly [DispatchCommand, InterruptCommand] | undefined => {
  const { run, message } = input;
  if (
    run.prewalkSuggested?.restart !== true ||
    message === undefined ||
    !isActiveRun(run) ||
    input.projection.runs.some(
      (candidate) => candidate.ordinal > run.ordinal && candidate.status !== "rolled_back",
    ) ||
    madeFileChanges(run, input.projection)
  ) {
    return undefined;
  }
  return [
    {
      type: "message.dispatch",
      commandId: CommandId.make(`prewalk-restart:${run.id}`),
      messageId: MessageId.make(`prewalk-restart:${run.id}`),
      threadId: run.threadId,
      text: message.text,
      ...(message.context === undefined ? {} : { context: message.context }),
      attachments: message.attachments,
      modelSelection: requestedSelection(run),
      planFirst: true,
      dispatchMode: { type: "queue_after_active" },
      createdBy: "agent",
      creationSource: "server",
    },
    {
      type: "run.interrupt",
      commandId: CommandId.make(`prewalk-restart-stop:${run.id}`),
      threadId: run.threadId,
      runId: run.id,
    },
  ];
};

/** An empty side of the policy is the selection the turn was sent on. */
export const armedPrewalk = (
  policy: Pick<PrewalkPolicy, "from" | "into">,
  own: ModelSelection,
): OrchestrationV2RunPrewalk => ({
  phase: "plan",
  from: policy.from ?? own,
  into: policy.into ?? own,
});

const implemented = (run: OrchestrationV2Run, runs: ReadonlyArray<OrchestrationV2Run>) =>
  runs.some((candidate) => candidate.prewalk?.ofRunId === run.id);

export type PrewalkDecision =
  | { readonly type: "none" }
  | { readonly type: "end"; readonly reason: OrchestrationV2PrewalkEndReason }
  | { readonly type: "implement"; readonly plan: ProposedPlan };

/**
 * What follows a settled plan run. A failure a fallback may still move waits for it: the moved
 * run carries the prewalk on. A turn sent after the plan run takes its place.
 */
export const decidePrewalk = (input: {
  readonly run: OrchestrationV2Run;
  readonly runs: ReadonlyArray<OrchestrationV2Run>;
  /** The run's latest proposed plan, if it proposed one. */
  readonly plan: ProposedPlan | null;
  readonly fallbackMayMove: boolean;
}): PrewalkDecision => {
  const { run, runs } = input;
  if (
    run.prewalk?.phase !== "plan" ||
    run.prewalkEnded !== undefined ||
    implemented(run, runs) ||
    movedByFallback(run, runs)
  ) {
    return { type: "none" };
  }
  switch (run.status) {
    case "failed":
      return input.fallbackMayMove ? { type: "none" } : { type: "end", reason: "failed" };
    case "cancelled":
    case "interrupted":
      return { type: "end", reason: "cancelled" };
    case "completed":
      break;
    default:
      return { type: "none" };
  }
  if (
    runs.some((candidate) => candidate.ordinal > run.ordinal && candidate.status !== "rolled_back")
  ) {
    return { type: "end", reason: "cancelled" };
  }
  if (input.plan === null || input.plan.status !== "active")
    return { type: "end", reason: "no_plan" };
  return { type: "implement", plan: input.plan };
};

const CHECKLIST_MAX_ITEMS = 12;
const CHECKLIST_ITEM_MAX_LENGTH = 160;
const LIST_ITEM = /^ {0,3}(?:[-*+]|\d{1,3}[.)])[ \t]+(?:\[[ xX]\][ \t]+)?(.+)$/;
const SUB_HEADING = /^ {0,3}#{2,6}[ \t]+(.+?)(?:[ \t]+#+)?[ \t]*$/;
const FENCE = /^ {0,3}(`{3,}|~{3,})/;

const checklistLine = (text: string) => {
  const line = text.replaceAll(/\s+/g, " ").trim();
  return line.length > CHECKLIST_ITEM_MAX_LENGTH
    ? `${line.slice(0, CHECKLIST_ITEM_MAX_LENGTH - 1)}…`
    : line;
};

/**
 * The plan's top-level steps: its list items, or its section headings when it has no list. The
 * plan itself is already in the conversation (or the handoff), so this only keeps the turn on it.
 */
export const prewalkChecklist = (markdown: string): ReadonlyArray<string> => {
  const items: Array<string> = [];
  const headings: Array<string> = [];
  let fence: string | null = null;
  for (const line of markdown.split(/\r\n?|\n/)) {
    const marker = FENCE.exec(line)?.[1];
    if (marker !== undefined) {
      if (fence === null) fence = marker;
      else if (marker[0] === fence[0] && marker.length >= fence.length) fence = null;
      continue;
    }
    if (fence !== null) continue;
    const item = LIST_ITEM.exec(line)?.[1];
    if (item !== undefined) items.push(checklistLine(item));
    const heading = SUB_HEADING.exec(line)?.[1];
    if (heading !== undefined) headings.push(checklistLine(heading));
  }
  return (items.length > 0 ? items : headings)
    .filter((line) => line.length > 0)
    .slice(0, CHECKLIST_MAX_ITEMS);
};

export const prewalkImplementationPrompt = (markdown: string): string => {
  const checklist = prewalkChecklist(markdown);
  return checklist.length === 0
    ? "Implement the proposed plan above, step by step."
    : [
        "Implement the proposed plan above. Work through this checklist in order:",
        ...checklist.map((item) => `- [ ] ${item}`),
      ].join("\n");
};

/** Sends the implementation on `into`. Each try has its own command id; the guard refuses a second. */
export const prewalkImplementationCommand = (
  run: OrchestrationV2Run & { readonly prewalk: OrchestrationV2RunPrewalk },
  plan: ProposedPlan,
  attempt: number,
): DispatchCommand => ({
  type: "message.dispatch",
  commandId: CommandId.make(`prewalk:${run.id}:${attempt}`),
  messageId: MessageId.make(`prewalk:${run.id}`),
  threadId: run.threadId,
  text: prewalkImplementationPrompt(plan.markdown),
  attachments: [],
  modelSelection: run.prewalk.into,
  sourcePlanRef: { threadId: plan.threadId, planId: plan.id },
  prewalk: { phase: "implement", from: run.prewalk.from, into: run.prewalk.into, ofRunId: run.id },
  dispatchMode: { type: "start_immediately" },
  createdBy: "agent",
  creationSource: "server",
});

/**
 * Whether a dispatch's prewalk fields stand. `planFirst` is the sender's; `prewalk` is the
 * server's own: a fallback re-sending a plan turn, or the implementation of the latest plan run
 * while nothing has happened since. A stale implementation is refused as a no-op.
 */
export const prewalkDispatchAllowed = (
  command: DispatchCommand,
  projection: Pick<OrchestrationV2ThreadProjection, "thread" | "runs">,
): boolean => {
  const prewalk = command.prewalk;
  if (prewalk === undefined) return true;
  if (
    command.planFirst === true ||
    command.createdBy !== "agent" ||
    command.creationSource !== "server" ||
    command.modelSelection === undefined
  ) {
    return false;
  }
  if (prewalk.phase === "plan") return command.fallback !== undefined;
  const source = projection.runs.find((run) => run.id === prewalk.ofRunId);
  return (
    source !== undefined &&
    source.status === "completed" &&
    source.prewalk?.phase === "plan" &&
    source.prewalkEnded === undefined &&
    !implemented(source, projection.runs) &&
    latestExecutedRun(projection.runs)?.id === source.id &&
    !projection.runs.some(isActiveRun) &&
    command.dispatchMode.type === "start_immediately" &&
    command.sourcePlanRef !== undefined &&
    command.fallback === undefined &&
    projection.thread.archivedAt === null &&
    projection.thread.deletedAt === null
  );
};
