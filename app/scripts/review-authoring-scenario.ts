#!/usr/bin/env bun
// Uses an already-mounted isolated Noli app and its real authenticated Pool bridge.
// Never manufactures provider replies, approval cards, native inputs or credentials.
import { chromium, type Page } from "playwright";
import { mkdtemp, chmod, realpath } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve, sep } from "node:path";
import type { ForgeApprovalView, ForgeApprovalsRequest, ForgeApprovalsResponse, ForgeReviewAction } from "@melonsmasher/noli-contracts";

interface Scenario {
  appUrl: string;
  bridgeUrl: string;
  isolationRoot: string;
  machineId: string;
  threadId: string;
  reviewButtonName: string;
  provider: "github" | "gitlab";
  disposableProviderRepository: string;
  expectedActor: string;
  cases: { action: ForgeReviewAction; decision: "approve" | "deny"; expectedState: "acknowledged" | "prepared" | "unknown" | "conflict" }[];
}
const args = process.argv.slice(2);
const manifestPath = args[args.indexOf("--manifest") + 1];
if (!args.includes("--manifest") || !manifestPath) throw new Error("Pass --manifest from the scheduled disposable native provider qualifier.");
const scenario: Scenario = await Bun.file(manifestPath).json();
const root = await realpath(scenario.isolationRoot);
if (![await realpath(tmpdir()), await realpath("/tmp")].some(temporary => root.startsWith(temporary + sep))) throw new Error("The qualifier must use an isolated temporary data directory.");
if (!resolve(manifestPath).startsWith(root + sep)) throw new Error("The native manifest must be inside its isolated data directory.");
for (const address of [scenario.appUrl, scenario.bridgeUrl]) {
  const url = new URL(address);
  if (url.protocol !== "http:" || url.hostname !== "127.0.0.1" || url.username || url.password) throw new Error("Use the scheduled private loopback app and bridge.");
}
if (!scenario.disposableProviderRepository || !scenario.expectedActor || !scenario.cases.length) throw new Error("The manifest must identify the disposable provider repository, acting account and real cases.");
const directory = await mkdtemp(join(tmpdir(), "noli-review-browser-"));
await chmod(directory, 0o700);
const records: unknown[] = [];
const errors: string[] = [];
function assert(value: unknown, message: string): asserts value { if (!value) throw new Error(message); }
async function command(request: ForgeApprovalsRequest): Promise<ForgeApprovalsResponse> {
  const response = await fetch(`${scenario.bridgeUrl}/invoke`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ command: "client_call", args: { machineId: scenario.machineId, call: { command: { command: "forge.approvals", subject: { kind: "thread", thread_id: scenario.threadId }, request }, expected: null } } }) });
  assert(response.ok, `Native bridge HTTP ${response.status}`);
  const value = await response.json();
  if (!value.ok) throw new Error(value.error?.message ?? "Native command failed.");
  assert(value.value.command === "forge.approvals", "Native result command mismatch");
  return value.value.result;
}
async function approval(operationId: string): Promise<ForgeApprovalView> {
  const result = await command({ op: "read", operation_id: operationId });
  assert(result.op === "approval", "Native read did not return approval state");
  return result.data;
}
async function clickAction(page: Page, action: ForgeReviewAction) {
  const review = page.getByRole("region", { name: scenario.provider === "github" ? "Pull request review" : "Merge request review", exact: true });
  switch (action.action) {
    case "update":
      await review.getByRole("button", { name: "Edit review", exact: true }).click();
      if (action.title !== null) await review.getByLabel("Title", { exact: true }).fill(action.title);
      if (action.body !== null) await review.getByLabel("Description", { exact: true }).fill(action.body);
      if (action.base_ref !== null) await review.getByLabel("Base branch", { exact: true }).fill(action.base_ref);
      assert(!(await review.getByRole("checkbox", { name: "Close an issue when merged" }).isChecked()), "Closing references were enabled without explicit choice");
      await review.getByRole("button", { name: "Review changes for approval", exact: true }).click();
      break;
    case "set_draft": await review.getByRole("button", { name: action.draft ? "Convert to draft" : "Mark ready", exact: true }).click(); break;
    case "set_reviewers":
      await review.getByLabel(scenario.provider === "github" ? "Reviewer logins" : "Reviewer user IDs", { exact: true }).fill(action.users.join(", "));
      await review.getByRole("button", { name: scenario.provider === "github" ? "Request reviewers" : "Set reviewers", exact: true }).click();
      break;
    case "reply": case "set_resolved": {
      await review.getByRole("button", { name: "Threads", exact: true }).click();
      const key = JSON.stringify(action.thread.resource);
      const thread = review.locator(`[data-review-thread=${JSON.stringify(key)}]`);
      await thread.waitFor({ state: "visible" });
      if (action.action === "reply") {
        await thread.getByLabel("Reply", { exact: true }).fill(action.body);
        await thread.getByRole("button", { name: "Reply", exact: true }).click();
      } else await thread.getByRole("button", { name: action.resolved ? "Resolve thread" : "Unresolve thread", exact: true }).click();
      break;
    }
    case "github_review":
      await review.getByLabel("Review feedback", { exact: true }).fill(action.body);
      await review.getByRole("button", { name: action.event === "approve" ? "Approve review" : action.event === "request_changes" ? "Request changes" : "Comment", exact: true }).click();
      break;
    case "gitlab_approval": await review.getByRole("button", { name: action.approve ? "Approve merge request" : "Remove my approval", exact: true }).click(); break;
  }
}
const browser = await chromium.launch({ headless: true });
try {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, reducedMotion: "reduce" });
  const page = await context.newPage();
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(scenario.appUrl);
  for (const [index, item] of scenario.cases.entries()) {
    await page.getByRole("button", { name: scenario.reviewButtonName, exact: true }).click();
    const review = page.getByRole("region", { name: scenario.provider === "github" ? "Pull request review" : "Merge request review", exact: true });
    await review.getByText(`Acting as ${scenario.expectedActor}.`, { exact: false }).waitFor();
    assert(await review.locator("script, img, iframe").count() === 0, "Provider text created active markup in the review renderer");
    const geometry = await review.evaluate(element => ({ width: element.clientWidth, scroll: element.scrollWidth }));
    assert(geometry.scroll <= geometry.width + 1, "Narrow review controls overflow their viewport");
    await review.getByRole("button", { name: "Diff", exact: true }).click();
    await review.locator(".file, p").first().waitFor();
    const response = page.waitForResponse(response => {
      if (!response.url().startsWith(scenario.bridgeUrl + "/invoke") || response.request().method() !== "POST") return false;
      const body = response.request().postDataJSON();
      return body?.args?.call?.command?.command === "forge.approvals" && body.args.call.command.request?.op === "prepare";
    });
    await clickAction(page, item.action);
    const prepared = await (await response).json();
    assert(prepared.ok && prepared.value?.result?.op === "approval", "UI did not create a real native pending approval");
    const view: ForgeApprovalView = prepared.value.result.data;
    assert(view.operation.identity.payload.kind === "review", "Wrong journal payload class");
    assert(JSON.stringify(view.operation.identity.payload.action) === JSON.stringify(item.action), "The UI prepared a different action");
    assert(view.operation.identity.actor.login === scenario.expectedActor, "The native operation changed acting accounts");
    const id = view.operation.identity.operation_id;
    const card = page.getByRole("region", { name: "Forge approval", exact: true }).locator(`[data-forge-operation="${id}"]`);
    await card.waitFor({ state: "visible" });
    assert(await card.getAttribute("data-forge-digest") === view.approval.binding.digest, "Dock digest does not match the exact journal intent");
    assert((await card.locator(".identity").innerText()).includes(scenario.expectedActor), "The approval omitted the acting account");
    assert(await card.locator(".payload script, .payload img, .payload iframe").count() === 0, "Approval interpreted provider text as active content");
    await page.screenshot({ path: join(directory, `${index}-approval.png`), fullPage: true });
    await card.getByRole("button", { name: item.decision === "approve" ? "Approve once" : "Deny", exact: true }).focus();
    await page.keyboard.press("Enter");
    await card.waitFor({ state: "detached", timeout: 30_000 });
    const deadline = Date.now() + 30_000;
    let after = await approval(id);
    while (after.operation.state !== item.expectedState && Date.now() < deadline) {
      if (after.operation.state === "unknown" || after.operation.state === "dispatched") await command({ op: "reconcile", operation_id: id });
      await Bun.sleep(250);
      after = await approval(id);
    }
    assert(after.operation.state === item.expectedState, `Expected ${item.expectedState}, observed ${after.operation.state}`);
    assert(after.approval.receipt?.answer.digest === view.approval.binding.digest, "The durable approval receipt lost its exact digest");
    records.push({ operationId: id, action: item.action.action, decision: item.decision, state: after.operation.state, evidence: after.operation.evidence, geometry });
  }
  assert(errors.length === 0, `Browser errors: ${errors.join("; ")}`);
  const output = join(directory, "review-browser.json");
  await Bun.write(output, JSON.stringify({ measuredAt: new Date().toISOString(), platform: process.platform, architecture: process.arch, chromium: browser.version(), provider: scenario.provider, repository: scenario.disposableProviderRepository, isolationRoot: root, nativeBridge: scenario.bridgeUrl, records, errors, exclusions: ["Provider permission and restart failure scenarios need the paired native qualification report", "Packaged desktop WebView", "Other operating systems"] }, null, 2));
  await chmod(output, 0o600);
  console.log(JSON.stringify({ evidence: output, result: "REVIEW_NATIVE_BROWSER_OK", cases: records.length }));
} finally { await browser.close(); }
