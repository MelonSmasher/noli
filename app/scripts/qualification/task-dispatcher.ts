import assert from "node:assert/strict";
import type { Page } from "playwright";

/** Run against the qualification harness's real connected Tasks view, never a routed
 * or mocked renderer. The harness owns the scratch HOME, native server/OMP, native
 * forge sandbox changes and process restart. This scenario does not launch or replace
 * any of those services, create credentials, or alter a live user's configuration. */
export async function taskDispatcherSmoke(page: Page, options: {
  phase: "manual" | "enable-waiting" | "admitted" | "ready" | "stop" | "after-restart";
  issueNumber: string;
  model?: string;
  requiredLabel?: string;
  expectedAttemptId?: string;
  expectedRestartState?: string;
  screenshotPath: string;
}) {
  const settings = page.locator("article.repository-row").first();
  await settings.waitFor({ state: "visible" });
  if (options.phase === "manual") {
    assert.equal(await settings.getByRole("switch", { name: /^Automatic start for / }).isChecked(), false);
    assert.equal(await page.getByRole("region", { name: "Automatic Start status" }).count(), 0);
  }
  if (options.phase === "enable-waiting") {
    assert.ok(options.model && options.requiredLabel, "Use an explicit native model and isolated upstream label");
    await settings.getByRole("button", { expanded: false }).first().click();
    await settings.getByLabel("Model", { exact: true }).selectOption(options.model);
    const labels = settings.getByLabel("Required labels", { exact: true });
    await labels.fill(options.requiredLabel);
    await labels.press("Enter");
    await settings.getByRole("switch", { name: /^Enable automatic start for / }).check();
    await settings.getByRole("button", { name: "Save", exact: true }).click();
    await settings.getByRole("status").filter({ hasText: /^Saved$/ }).waitFor({ state: "visible" });
    assert.equal(await settings.getByRole("switch", { name: /^Automatic start for / }).isChecked(), true);
  }
  const status = page.getByRole("region", { name: "Automatic Start status" });
  const issue = page.getByText(`Issue #${options.issueNumber}`, { exact: true });
  const row = status.locator("li").filter({ has: issue });
  if (options.phase === "stop") {
    await status.getByRole("button", { name: "Stop automatic Start", exact: true }).click();
    await status.getByRole("button", { name: "Resume admissions", exact: true }).waitFor({ state: "visible" });
  }
  const expected = options.phase === "enable-waiting" ? "waiting_for_dependency"
    : options.phase === "ready" ? "ready_to_merge"
    : options.phase === "stop" ? "stopped"
    : options.phase === "after-restart" ? options.expectedRestartState : null;
  if (options.phase !== "manual") {
    if (expected) {
      await status.locator(`li[data-state="${expected}"]`).filter({ has: issue }).waitFor({ state: "visible", timeout: 90_000 });
    } else {
      await status.locator('li[data-attempt-id]').filter({ has: issue }).waitFor({ state: "visible", timeout: 90_000 });
    }
    const attemptId = await row.getAttribute("data-attempt-id");
    if (options.phase === "enable-waiting") assert.equal(attemptId, null, "Blocked issues must have no admitted attempt");
    else assert.ok(attemptId, "Require the real durable canonical attempt association");
    if (options.phase === "after-restart") {
      assert.ok(options.expectedAttemptId && options.expectedRestartState, "Restart evidence requires a pre-restart witness");
      assert.equal(attemptId, options.expectedAttemptId, "Restart must not create a second attempt");
    }
    if (options.phase === "ready") {
      assert.match(await status.innerText(), /will not merge or close it automatically/);
      assert.equal(await status.getByRole("button", { name: /merge|close/i }).count(), 0);
    }
    await page.screenshot({ path: options.screenshotPath, fullPage: true });
    return { phase: options.phase, attemptId, state: await row.getAttribute("data-state"), text: await status.innerText() };
  }
  await page.screenshot({ path: options.screenshotPath, fullPage: true });
  return { phase: options.phase, attemptId: null, state: "manual", text: await settings.locator(".policy-summary").innerText() };
}
