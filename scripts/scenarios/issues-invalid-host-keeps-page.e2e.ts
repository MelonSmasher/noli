import { expect } from "e2e";

import { test, WEB } from "./noli.ts";

test("An invalid host filter keeps the Issues page open", WEB, async ({ noli, app, browser }) => {
  await noli.project("demo");
  await noli.open("/issues?host=true");

  await app.screenshot("issues-invalid-host");
  await expect(browser.locator("h1")).toHaveText("Issues");
});
