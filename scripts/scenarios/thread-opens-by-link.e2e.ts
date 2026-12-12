import { expect } from "e2e";

import { test, WEB } from "./noli.ts";

test(
  "A seeded thread opens by its link and shows its history",
  WEB,
  async ({ noli, app, screen }) => {
    const project = await noli.project("demo");
    const thread = await noli.thread({
      project,
      title: "Earlier work",
      messages: ["first", "second"],
    });
    await noli.open(thread);

    await expect(screen.getByText("second fixture turn complete", { exact: false })).toBeVisible();
    await app.screenshot("thread");
  },
);
