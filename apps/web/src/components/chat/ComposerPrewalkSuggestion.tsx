import {
  type ChatAttachment,
  type MessageId,
  type OrchestrationMessageContext,
  type OrchestrationV2Run,
  type RunId,
  type ThreadId,
} from "@noli/contracts";
import type { ThreadStructure } from "@noli/client-runtime/state/models";
import { mSource, msg } from "gt-react";
import { ListChecksIcon } from "lucide-react";

import type { MessageResolver } from "../../i18n/messages";
import { Button } from "../ui/button";
import type { ComposerBannerStackItem } from "./ComposerBannerStack";

export const PREWALK_SUGGESTION_BANNER_ID = "prewalk-suggestion";

export interface PrewalkSuggestion {
  readonly runId: RunId;
  readonly threadId: ThreadId;
  readonly text: string;
  readonly attachments: ReadonlyArray<ChatAttachment>;
  readonly context: OrchestrationMessageContext | undefined;
}

const ACTIVE: Partial<Record<OrchestrationV2Run["status"], true>> = {
  starting: true,
  running: true,
};

/**
 * The running turn automatic prewalk offers to restart as Plan first (`suggest`). Only while it
 * has changed no file and was not steered: restarting would leave partial edits or drop a steer.
 */
export function prewalkSuggestionFor(
  projection: Pick<ThreadStructure, "runs" | "turnItems" | "messages" | "checkpoints">,
): PrewalkSuggestion | null {
  const run = projection.runs.findLast((candidate) => ACTIVE[candidate.status] === true);
  if (
    run === undefined ||
    run.prewalkSuggested === undefined ||
    run.prewalkSuggested.restart === true ||
    projection.runs.some(
      (candidate) => candidate.ordinal > run.ordinal && candidate.status !== "rolled_back",
    ) ||
    projection.turnItems.some(
      (item) =>
        item.runId === run.id &&
        (item.type === "file_change" ||
          (item.type === "user_message" && item.inputIntent === "steer")),
    ) ||
    projection.checkpoints.some(
      (checkpoint) =>
        checkpoint.runId === run.id &&
        checkpoint.conversationOnly !== true &&
        checkpoint.files.length > 0,
    )
  ) {
    return null;
  }
  const message = projection.messages.find((candidate) => candidate.id === run.userMessageId);
  if (message === undefined) return null;
  return {
    runId: run.id,
    threadId: run.threadId,
    text: message.text,
    attachments: message.attachments,
    context: message.context,
  };
}

/** The restart a click sends: the same prompt queued as Plan first, then the running turn stops. */
export function prewalkRestartInputs(suggestion: PrewalkSuggestion, messageId: MessageId) {
  return {
    start: {
      threadId: suggestion.threadId,
      message: {
        messageId,
        role: "user" as const,
        text: suggestion.text,
        attachments: suggestion.attachments,
        ...(suggestion.context === undefined ? {} : { context: suggestion.context }),
      },
      planFirst: true,
      dispatchMode: "queue" as const,
    },
    interrupt: { threadId: suggestion.threadId, runId: suggestion.runId },
  };
}

/** Offers Plan first for the running turn; one click restarts it, dismissing keeps it. */
export function prewalkSuggestionBannerItem(
  input: { readonly onPlanFirst: () => void; readonly onDismiss: () => void },
  resolve: MessageResolver = mSource,
): ComposerBannerStackItem {
  return {
    id: PREWALK_SUGGESTION_BANNER_ID,
    variant: "info",
    icon: <ListChecksIcon />,
    title: resolve(msg("This task may go better planned first")),
    description: resolve(msg("Plan first restarts it: it plans, then implements the plan.")),
    actions: (
      <Button size="xs" variant="ghost" onClick={input.onPlanFirst}>
        {resolve(msg({ context: "restart the running turn as Plan first" })`Plan first`)}
      </Button>
    ),
    dismissLabel: resolve(msg("Keep this turn running")),
    onDismiss: input.onDismiss,
  };
}
