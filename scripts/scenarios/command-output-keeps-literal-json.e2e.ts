import { expect } from "e2e";

import { test, WEB } from "./noli.ts";

test(
  "An expanded command shows the JSON line it printed, keys and all",
  WEB,
  async ({ noli, app, screen }) => {
    const project = await noli.project("demo");
    const thread = await noli.thread({
      project,
      title: "JSON output",
      messages: ["Print the JSON"],
      model: "command-output",
    });
    await noli.open(thread);

    await expect(screen.getByText("The command printed one JSON line.")).toBeVisible();
    await screen.getByRole("button", "Worked for", { exact: false }).tap();
    await screen.getByRole("button", "node -e", { exact: false }).first().tap();
    await app.screenshot("expanded");
    await expect(screen.getByText('"requestId":"keep-me"', { exact: false })).toBeVisible();
  },
);
