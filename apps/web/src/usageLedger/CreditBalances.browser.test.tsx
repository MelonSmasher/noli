import "~/index.css";

import type { CreditBalance } from "@noli/contracts";
import { expect, it } from "vite-plus/test";

import { render } from "../../test/render";
import { CreditBalances } from "./CreditBalances";

const now = Date.parse("2026-12-12T12:00:00.000Z");

it("shows reported amounts, keeps unknown and disabled apart, and marks old readings stale", async () => {
  const credits: ReadonlyArray<CreditBalance> = [
    {
      label: "Extra usage",
      used: 46.31,
      limit: 500,
      unit: "USD",
      enabled: true,
      observedAt: "2026-12-12T11:55:00.000Z",
    },
    {
      label: "Credits",
      balance: 0,
      unit: "credits",
      enabled: true,
      unlimited: false,
      observedAt: "2026-12-12T11:59:30.000Z",
    },
    {
      label: "Team credits",
      unit: "credits",
      enabled: false,
      observedAt: "2026-12-12T09:00:00.000Z",
    },
    {
      label: "Workspace",
      unit: "credits",
      unlimited: true,
      observedAt: "2026-12-12T11:00:30.000Z",
    },
    { label: "Spend", unit: "credits", observedAt: "2026-12-12T11:58:00.000Z" },
  ];
  await using screen = await render(<CreditBalances credits={credits} now={now} />, {
    router: false,
  });
  const rows = screen.getByRole("listitem");
  const shows = (row: number, text: string) =>
    expect.element(rows.nth(row).getByText(text, { exact: true })).toBeVisible();
  await shows(0, "Used $46.31");
  await shows(0, "Limit $500.00");
  await shows(0, "Reported 5m ago");
  await expect.element(rows.nth(0)).not.toHaveTextContent("remaining");
  await shows(1, "0 credits remaining");
  await shows(1, "Reported just now");
  await shows(2, "Disabled");
  await expect.element(rows.nth(2)).not.toHaveTextContent("not reported");
  await shows(2, "Stale · last reported 3h ago");
  await shows(3, "Unlimited");
  await shows(4, "Amount not reported");
  await expect.element(rows.nth(4)).not.toHaveTextContent("0");
});
