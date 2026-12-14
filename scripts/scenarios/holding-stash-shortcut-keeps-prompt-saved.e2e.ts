import { expect } from "e2e";

import { test, WEB } from "./noli.ts";

test(
  "holding the stash shortcut keeps the prompt saved",
  WEB,
  async ({ noli, app, screen, browser }) => {
    await noli.project("demo");
    await noli.open();

    const composer = screen.getByRole("textbox");
    await composer.fill("Save for later");
    const stash = screen.getByRole("button", /Stashed prompts: 1/);
    await browser.keyboard.down("ControlOrMeta");
    await browser.keyboard.down("s");
    await stash.waitFor();
    // A second keydown while S is still down represents native key repeat.
    await browser.keyboard.down("s");
    await browser.keyboard.up("s");
    await browser.keyboard.up("ControlOrMeta");

    await app.screenshot("after-holding-stash-shortcut");
    await expect(stash).toBeVisible();
  },
);
