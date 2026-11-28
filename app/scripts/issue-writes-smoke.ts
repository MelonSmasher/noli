#!/usr/bin/env bun
// Run only in the final integrated window against an isolated native Pool harness.
// No IPC interception, synthesized replies, provider sends, or live user profile.
import assert from "node:assert/strict";
import { dirname, join, resolve } from "node:path";
import { lstatSync, mkdirSync, readFileSync } from "node:fs";
import { chromium } from "playwright";

const args = process.argv.slice(2);
function arg(name: string): string {
  const index = args.indexOf(`--${name}`);
  const value = index < 0 ? undefined : args[index + 1];
  assert(value && !value.startsWith("--"), `Missing --${name}`);
  return value;
}
const origin = new URL(arg("native-browser-url"));
assert(origin.protocol === "http:" && origin.hostname === "127.0.0.1" && origin.port && origin.pathname === "/" && !origin.search && !origin.hash && !origin.username && !origin.password, "Use the exact private native fixture origin");
const capabilityPath = arg("native-browser-capability");
assert(/^\/(private\/)?tmp\/noli-preferences-runtime-[^/]+\/frontend-capability$/.test(capabilityPath), "Use the native fixture's private capability file");
const directory = lstatSync(dirname(capabilityPath)), file = lstatSync(capabilityPath);
assert(directory.isDirectory() && (directory.mode & 0o777) === 0o700 && file.isFile() && (file.mode & 0o777) === 0o600 && directory.uid === process.getuid!() && file.uid === directory.uid, "Fixture capability must be private and owned by this user");
const capability = readFileSync(capabilityPath, "utf8");
assert(/^[a-f0-9]{64}$/.test(capability), "Invalid private fixture capability");
const project = arg("project"), account = arg("account"), output = resolve(arg("out"));
mkdirSync(output, { recursive: true });
const browser = await chromium.launch({ executablePath: arg("chromium"), headless: true });
const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, reducedMotion: "reduce" });
const page = await context.newPage();
const errors: string[] = [];
page.on("pageerror", error => errors.push(error.message));
const title = `Local-only issue ${crypto.randomUUID()}`;
const body = "Exact draft text. <img src=x onerror=alert(1)> must remain untrusted text.";
try {
  let supplied = false;
  await page.route("**/*", async route => {
    const request = route.request(), headers = { ...request.headers() };
    delete headers["x-noli-fixture-bootstrap"];
    if (!supplied && request.isNavigationRequest() && request.frame() === page.mainFrame() && request.url() === origin.href && !request.redirectedFrom()) {
      supplied = true; headers["x-noli-fixture-bootstrap"] = capability;
      const response = await route.fetch({ headers, maxRedirects: 0 });
      assert.equal(response.status(), 200, "Native bootstrap rejected capability");
      await route.fulfill({ response });
    } else await route.continue({ headers });
  });
  await page.goto(origin.href);
  await page.unroute("**/*");
  assert(supplied);
  assert((await context.cookies(origin.href)).some(cookie => cookie.name === `noli_preference_fixture_${origin.port}` && cookie.httpOnly && cookie.sameSite === "Strict"));
  await page.waitForFunction(() => "__TAURI_INTERNALS__" in window);
  async function openTasks() {
    const button = page.getByRole("button", { name: "Tasks", exact: true });
    if (await button.getAttribute("aria-pressed") !== "true") await button.click();
    await page.getByLabel("Task repository", { exact: true }).selectOption(project);
    await page.getByLabel("Acting account", { exact: true }).selectOption(account);
    await page.locator(".tasks .browser[aria-busy=false]").waitFor();
  }
  await openTasks();
  await page.getByRole("button", { name: "Cached", exact: true }).click();
  await page.getByRole("button", { name: "New issue", exact: true }).click();
  const editor = page.locator(".issue-editor");
  await editor.getByLabel("Title", { exact: true }).fill(title);
  await editor.getByLabel("Description", { exact: true }).fill(body);
  assert(await editor.getByRole("button", { name: "Review changes" }).isDisabled());
  await editor.getByRole("button", { name: "Save local draft" }).click();
  await editor.getByText("Saved on this machine. Nothing will send automatically.", { exact: true }).waitFor();
  await page.screenshot({ path: join(output, "offline-draft.png"), fullPage: true });
  await page.reload();
  await openTasks();
  await page.getByRole("button", { name: "Local drafts", exact: true }).click();
  const row = page.locator(".draft-row").filter({ hasText: title });
  await row.getByRole("button", { name: `New issue: ${title}`, exact: true }).click();
  assert.equal(await editor.getByLabel("Title", { exact: true }).inputValue(), title);
  assert.equal(await editor.getByLabel("Description", { exact: true }).inputValue(), body);
  await editor.getByRole("button", { name: "Review changes" }).click();
  await editor.getByRole("heading", { name: "Draft rebase", exact: true }).waitFor();
  assert(await editor.getByRole("button", { name: "Request approval" }).isEnabled());
  await editor.getByRole("button", { name: "Request approval" }).click();
  await editor.getByText(/Awaiting approval in the input dock/).waitFor();
  const approval = page.locator(".forge-approval").filter({ hasText: title });
  await approval.getByText(body, { exact: true }).waitFor();
  assert.equal(await approval.locator("img").count(), 0, "Provider text must not create HTML elements");
  await page.setViewportSize({ width: 390, height: 844 });
  await page.screenshot({ path: join(output, "exact-approval-narrow.png"), fullPage: true });
  await approval.getByRole("button", { name: "Deny", exact: true }).click();
  await approval.getByRole("button", { name: "Deny", exact: true }).waitFor({ state: "hidden" });
  await row.getByRole("button", { name: "Delete draft", exact: true }).click();
  await row.waitFor({ state: "hidden" });
  assert.deepEqual(errors, []);
  await Bun.write(join(output, "evidence.json"), JSON.stringify({ browser: browser.version(), rendererReload: true, cachedDraftSaved: true, exactDraftResumed: true, freshRebaseRequired: true, canonicalApprovalDenied: true, draftDeleted: true, errors, exclusions: ["Runtime restart and provider failure boundaries are covered separately by forge_issue_writes_smoke", "No provider write is approved by this browser scenario", "No packaged or live-provider qualification"] }, null, 2));
  console.log("ISSUE_WRITES_BROWSER_OK");
} finally { await browser.close(); }
