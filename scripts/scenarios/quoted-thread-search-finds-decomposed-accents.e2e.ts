import { expect } from "e2e";

import { test, WEB } from "./noli.ts";

test(
  "Quoted search finds messages with a decomposed accent before a space",
  WEB,
  async ({ noli, app, browser, screen }) => {
    const project = await noli.project("demo");
    await noli.open("/");
    await screen.getByRole("button", "New thread in demo", { exact: true }).first().waitFor();
    for (const [title, message] of [
      ["First notes", "Café install"],
      ["Second notes", "Cafe\u0301 install"],
    ] as const) {
      const thread = await noli.thread({ project, title, messages: ["Start"] });
      await noli.open(thread);
      await screen.getByText("first fixture turn complete").waitFor();
      const composer = screen.getByRole("textbox");
      await composer.fill(message);
      await composer.press("Enter");
      await screen.getByText("second fixture turn complete").waitFor();
    }

    await browser.keyboard.press("Control+k");
    const palette = screen.getByRole("dialog", "Command palette");
    await palette.getByRole("combobox").fill('"cafe install"');
    await palette.getByText("First notes", { exact: true }).waitFor();

    await app.screenshot("quoted-message-results");
    await expect(palette.getByText("Second notes", { exact: true })).toBeVisible();
  },
);
