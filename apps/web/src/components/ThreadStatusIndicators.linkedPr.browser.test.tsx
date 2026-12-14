import { EnvironmentId, type ThreadPullRequestLink } from "@noli/contracts";
import { expect, it, vi } from "vite-plus/test";

import { render } from "../../test/render";
import { AppAtomRegistryProvider } from "../rpc/atomRegistry";
import { makeThreadFixture } from "../test-fixtures";
import { ThreadRowLeadingStatus } from "./ThreadStatusIndicators";

const environmentId = EnvironmentId.make("environment-test");

vi.mock(import("../state/entities"), async (original) => ({
  ...(await original()),
  useProject: () => null,
  useServerConfigs: (() =>
    new Map([
      [environmentId, { environment: { capabilities: { threadPullRequests: true } } }],
    ])) as never,
}));

it("updates palette PR status from linked snapshots without a legacy link or branch PR", async () => {
  const link: ThreadPullRequestLink = {
    host: "github.com",
    repository: "example/repo",
    number: 7,
    url: "https://github.com/example/repo/pull/7",
    source: "manual",
    linkedAt: "2026-01-01T00:00:00Z",
    stack: null,
    snapshot: {
      state: "merged",
      title: "Linked change",
      headBranch: "deleted-branch",
      baseBranch: "main",
      isDraft: false,
      updatedAt: null,
      syncedAt: "2026-01-03T00:00:00Z",
    },
  };
  const row = (pullRequest: ThreadPullRequestLink) => (
    <AppAtomRegistryProvider>
      <ThreadRowLeadingStatus
        thread={makeThreadFixture({
          environmentId,
          linkedPullRequest: null,
          branchPullRequest: null,
          pullRequests: [pullRequest],
        })}
      />
    </AppAtomRegistryProvider>
  );
  await using screen = await render(row(link));
  await expect.element(screen.getByLabelText("PR #7 - Merged: Linked change")).toBeVisible();
  await expect.element(screen.getByLabelText("PR #7, status pending")).not.toBeInTheDocument();

  await screen.rerender(row({ ...link, snapshot: null }));
  await expect.element(screen.getByLabelText("PR #7, status pending")).toBeVisible();
  await expect
    .element(screen.getByLabelText("PR #7 - Merged: Linked change"))
    .not.toBeInTheDocument();

  await screen.rerender(
    row({ ...link, snapshot: { ...link.snapshot!, state: "open", isDraft: true } }),
  );
  await expect.element(screen.getByLabelText("PR #7 - Draft: Linked change")).toBeVisible();
  await expect.element(screen.getByLabelText("PR #7, status pending")).not.toBeInTheDocument();
});

it.each([
  {
    label: "Pending Approval",
    glyph: "svg[data-braille-glyph]",
    state: { hasPendingApprovals: true },
  },
  {
    label: "Awaiting Input",
    glyph: "svg[data-braille-glyph]",
    state: { hasPendingUserInput: true },
  },
  {
    label: "Guest Request",
    glyph: "svg[data-braille-glyph]",
    state: { pendingGuestMessageCount: 1 },
  },
  {
    label: "Plan Ready",
    glyph: "svg[data-braille-glyph]",
    state: { hasActionableProposedPlan: true },
  },
])(
  "names the $label glyph through its parent and keeps the drawn glyph out of the tree",
  async ({ label, glyph, state }) => {
    await using screen = await render(
      <AppAtomRegistryProvider>
        <ThreadRowLeadingStatus
          thread={{
            ...makeThreadFixture({
              environmentId,
              linkedPullRequest: null,
              branchPullRequest: null,
              pullRequests: [],
            }),
            ...state,
          }}
        />
      </AppAtomRegistryProvider>,
    );
    const status = screen.getByRole("img", { name: label });
    await expect.element(status).toBeVisible();
    const drawn = status.element().querySelector(glyph);
    expect(drawn?.getAttribute("aria-hidden")).toBe("true");
  },
);
