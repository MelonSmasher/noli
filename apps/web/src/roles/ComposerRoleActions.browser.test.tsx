import { scopeThreadRef } from "@noli/client-runtime/environment";
import { EnvironmentId, ThreadId } from "@noli/contracts";
import { ScanSearchIcon, UsersRoundIcon } from "lucide-react";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import { render } from "../../test/render";
import { readComposerDraftPrompt, useComposerDraftStore } from "../composerDraftStore";
import { ComposerRoleActionsMenu } from "./ComposerRoleActions";
import type { RoleActionEntry } from "./useRoleActions";

const environmentId = EnvironmentId.make("environment:roles");

function entries(disabledReason: string | null) {
  const run = vi.fn(async (_note?: string) => true);
  const actions: ReadonlyArray<RoleActionEntry> = [
    {
      action: "review",
      title: "Review changes",
      icon: ScanSearchIcon,
      searchTerms: [],
      disabledReason,
      run,
    },
    {
      action: "council",
      title: "Council review",
      icon: UsersRoundIcon,
      searchTerms: [],
      disabledReason,
      run,
    },
  ];
  return { actions, run };
}

it("sends a review turn with the composer's text as its note, then clears the prompt", async () => {
  const threadRef = scopeThreadRef(environmentId, ThreadId.make("thread:review"));
  const { actions, run } = entries(null);
  useComposerDraftStore.getState().setPrompt(threadRef, "focus on the migration");
  // The menu uses no links or navigation.
  await using screen = await render(
    <ComposerRoleActionsMenu threadRef={threadRef} actions={actions} />,
    { router: false },
  );

  await screen.getByRole("button", { name: "Review" }).click();
  await page.getByRole("menuitem", { name: "Review changes" }).click();

  await vi.waitFor(() => expect(readComposerDraftPrompt(threadRef)).toBe(""));
  expect(run).toHaveBeenCalledExactlyOnceWith("focus on the migration");
});

it("shows why an action cannot start and does not start it", async () => {
  const threadRef = scopeThreadRef(environmentId, ThreadId.make("thread:blocked"));
  const reason = "Set all three council seats in Settings to start a council.";
  const { actions, run } = entries(reason);
  // The menu uses no links or navigation.
  await using screen = await render(
    <ComposerRoleActionsMenu threadRef={threadRef} actions={actions} />,
    { router: false },
  );

  await screen.getByRole("button", { name: "Review" }).click();
  const council = page.getByRole("menuitem", { name: /Council review/ });
  await expect.element(council).toHaveAttribute("aria-disabled", "true");
  await expect.element(council.getByText(reason)).toBeVisible();
  expect(run).not.toHaveBeenCalled();
});
