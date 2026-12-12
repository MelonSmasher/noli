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
import { judgeSourceName, UsageJudge } from "./UsageJudge";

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

it("names a source by its account label, else its harness, else its model", () => {
  const claude = ProviderDriverKind.make("claudeAgent");
  expect(judgeSourceName(source(), [{ instanceId, driver: claude, displayName: "Work" }])).toBe(
    "Work · claude-haiku-4-5",
  );
  expect(judgeSourceName(source(), [{ instanceId, driver: claude }])).toBe(
    "Claude · claude-haiku-4-5",
  );
  expect(judgeSourceName(source(), [])).toBe("claude-haiku-4-5");
  expect(judgeSourceName(source({ model: undefined }), [])).toBeUndefined();
});

it("shows the average wait in seconds and leaves missing tokens blank", async () => {
  const summary = { judge: [source()] } as unknown as UsageSummary;
  await using screen = await render(
    <UsageJudge environments={[{ environmentId: EnvironmentId.make("local"), summary }]} />,
    { router: false },
  );
  await expect.element(screen.getByText("2.1 s")).toBeVisible();
  await expect.element(screen.getByText("claude-haiku-4-5")).toBeVisible();
  const cells = screen.container.querySelectorAll("tbody td");
  expect(cells[cells.length - 1]?.textContent).toBe("");
});
