import "~/index.css";

import {
  EnvironmentId,
  ProviderDriverKind,
  ProviderInstanceId,
  type UsageJudgeSource,
  type UsageSummary,
} from "@noli/contracts";
import { expect, it } from "vite-plus/test";

import { render } from "../../../test/render";
import { judgeRows } from "./judgeSources";
import { UsageJudge } from "./UsageJudge";

const instanceId = ProviderInstanceId.make("account-0001");
const source = (overrides: Partial<UsageJudgeSource> = {}): UsageJudgeSource => ({
  instanceId,
  model: "claude-haiku-4-5",
  calls: 3,
  outcomes: { opinion: 2, late: 1, failed: 0, unreadable: 0 },
  averageLatencyMs: 2140,
  maxLatencyMs: 4000,
  callsWithTokens: 0,
  tokens: {
    uncachedInputTokens: 0,
    cachedInputTokens: 0,
    cacheCreationTokens: 0,
    outputTokens: 0,
    reasoningTokens: 0,
  },
  ...overrides,
});

it("adds an account's calls up over machines, waiting as long as its average call", () => {
  const laptop = EnvironmentId.make("laptop");
  const server = EnvironmentId.make("server");
  const claude = ProviderDriverKind.make("claudeAgent");
  const answered = source({
    calls: 1,
    outcomes: { opinion: 0, late: 0, failed: 0, unreadable: 1 },
    averageLatencyMs: 100,
    callsWithTokens: 1,
    tokens: {
      uncachedInputTokens: 5,
      cachedInputTokens: 4,
      cacheCreationTokens: 3,
      outputTokens: 2,
      reasoningTokens: 1,
    },
  });
  const rows = judgeRows(
    [
      { environmentId: laptop, summary: { judge: [source()] } },
      { environmentId: server, summary: { judge: [answered, source({ model: "gpt-6" })] } },
    ],
    new Map([[server, [{ instanceId, driver: claude, displayName: "Work" }]]]),
  );
  expect(rows).toMatchObject([
    {
      account: "Work",
      driver: claude,
      model: "claude-haiku-4-5",
      calls: 4,
      answered: 2,
      late: 1,
      failed: 1,
      averageLatencyMs: 1630,
      tokens: 14,
    },
    { account: "Work", model: "gpt-6", calls: 3, tokens: null },
  ]);
});

it("shows the average wait in seconds and leaves missing tokens blank", async () => {
  const summary = { judge: [source()] } as unknown as UsageSummary;
  await using screen = await render(
    <UsageJudge environments={[{ environmentId: EnvironmentId.make("local"), summary }]} />,
    { router: false },
  );
  await expect.element(screen.getByText("2.1 s")).toBeVisible();
  await expect.element(screen.getByText("Claude Haiku 4.5")).toBeVisible();
  const cells = screen.container.querySelectorAll("tbody td");
  expect(cells[cells.length - 1]?.textContent).toBe("");
});
