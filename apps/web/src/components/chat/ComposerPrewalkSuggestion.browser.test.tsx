import "~/index.css";

import { MessageId, type OrchestrationV2Run, RunId, ThreadId } from "@noli/contracts";
import type { ThreadStructure } from "@noli/client-runtime/state/shell";
import { useState } from "react";
import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { ComposerBannerStack } from "./ComposerBannerStack";
import {
  prewalkRestartInputs,
  prewalkSuggestionBannerItem,
  prewalkSuggestionFor,
} from "./ComposerPrewalkSuggestion";

const threadId = ThreadId.make("thread:prewalk");
const runId = RunId.make("run:2");
const messageId = MessageId.make("message:2");

type Projection = Pick<ThreadStructure, "runs" | "turnItems" | "messages" | "checkpoints">;

const projection = (
  run: Partial<OrchestrationV2Run> = {},
  turnItems: ReadonlyArray<unknown> = [],
): Projection =>
  ({
    runs: [
      {
        id: runId,
        threadId,
        ordinal: 2,
        status: "running",
        userMessageId: messageId,
        prewalkSuggested: { probability: 0.8 },
        ...run,
      },
    ],
    turnItems,
    messages: [{ id: messageId, text: "Add an export command", attachments: [] }],
    checkpoints: [],
  }) as unknown as Projection;

function Harness({
  thread,
  onPlanFirst,
}: {
  readonly thread: Projection;
  readonly onPlanFirst: () => void;
}) {
  const [dismissed, setDismissed] = useState(false);
  const suggestion = prewalkSuggestionFor(thread);
  return (
    <ComposerBannerStack
      items={
        suggestion === null || dismissed
          ? []
          : [prewalkSuggestionBannerItem({ onPlanFirst, onDismiss: () => setDismissed(true) })]
      }
    />
  );
}

it("offers Plan first for the running turn, restarts on click and hides on dismiss", async () => {
  const onPlanFirst = vi.fn();
  await using screen = await render(<Harness thread={projection()} onPlanFirst={onPlanFirst} />, {
    router: false,
  });
  await expect.element(screen.getByText("This task may go better planned first")).toBeVisible();
  await screen.getByRole("button", { name: "Plan first" }).click();
  expect(onPlanFirst).toHaveBeenCalledTimes(1);
  await screen.getByRole("button", { name: "Keep this turn running" }).click();
  await expect
    .element(screen.getByText("This task may go better planned first"))
    .not.toBeInTheDocument();
});

it("restarts with the same prompt queued as Plan first, then stops the turn", () => {
  const suggestion = prewalkSuggestionFor(projection());
  expect(suggestion).not.toBeNull();
  const next = MessageId.make("message:3");
  expect(prewalkRestartInputs(suggestion!, next)).toEqual({
    start: {
      threadId,
      message: { messageId: next, role: "user", text: "Add an export command", attachments: [] },
      planFirst: true,
      dispatchMode: "queue",
    },
    interrupt: { threadId, runId },
  });
});

it("offers nothing once the turn edits a file, is steered, settles, or the server restarts it", () => {
  expect(prewalkSuggestionFor(projection({}, [{ runId, type: "file_change" }]))).toBeNull();
  expect(
    prewalkSuggestionFor(projection({}, [{ runId, type: "user_message", inputIntent: "steer" }])),
  ).toBeNull();
  expect(prewalkSuggestionFor(projection({ status: "completed" }))).toBeNull();
  expect(
    prewalkSuggestionFor(projection({ prewalkSuggested: { probability: 0.8, restart: true } })),
  ).toBeNull();
  expect(prewalkSuggestionFor(projection({ prewalkSuggested: undefined }))).toBeNull();
});
