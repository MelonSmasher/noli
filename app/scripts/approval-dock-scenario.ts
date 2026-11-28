#!/usr/bin/env bun
// Drives an already-mounted private app through its real Pool /invoke bridge.
// The backend qualifier must create the operations via its actual native producer.
// This script never manufactures inputs, stream events, approvals or provider responses.
import { chromium, type Page, type Route } from "playwright";
import { mkdtemp, chmod, realpath } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, sep } from "node:path";
import type { ForgeApprovalSubject, ForgeApprovalView, ForgeApprovalsRequest, ForgeApprovalsResponse, InputAnswer } from "@melonsmasher/noli-contracts";

interface Scenario {
  appUrl: string;
  bridgeUrl: string;
  isolationRoot: string;
  machineId: string;
  subject: ForgeApprovalSubject;
  cases: { operationId: string; decision: "approve" | "deny"; injectionText?: string; exerciseGrant?: boolean }[];
  queuePair?: { firstOperationId: string; secondOperationId: string };
}
const args = process.argv.slice(2);
const manifestPath = args[args.indexOf("--manifest") + 1];
if (!args.includes("--manifest") || !manifestPath) throw new Error("Pass --manifest from the scheduled isolated native approval qualifier.");
const scenario: Scenario = await Bun.file(manifestPath).json();
const root = await realpath(scenario.isolationRoot);
const temporary = await realpath(tmpdir());
if (!root.startsWith(temporary + sep) && !root.startsWith((await realpath("/tmp")) + sep)) throw new Error("The native qualifier must own an isolated temporary data directory.");
if (!(await realpath(manifestPath)).startsWith(root + sep)) throw new Error("The native manifest must be inside its isolated data directory.");
for (const address of [scenario.appUrl, scenario.bridgeUrl]) {
  const url = new URL(address);
  if (url.protocol !== "http:" || url.hostname !== "127.0.0.1" || url.username || url.password) throw new Error("Qualification accepts only a private IPv4 loopback app and bridge.");
}
if (!scenario.cases.length) throw new Error("The native qualifier supplied no approval operations.");
const directory = await mkdtemp(join(tmpdir(), "noli-approval-browser-"));
await chmod(directory, 0o700);
const errors: string[] = [];
const records: unknown[] = [];
function assert(value: unknown, message: string): asserts value { if (!value) throw new Error(message); }
async function command(request: ForgeApprovalsRequest): Promise<ForgeApprovalsResponse> {
  const response = await fetch(`${scenario.bridgeUrl}/invoke`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ command: "client_call", args: { machineId: scenario.machineId, call: { command: { command: "forge.approvals", subject: scenario.subject, request }, expected: null } } }) });
  assert(response.ok, `Native bridge HTTP ${response.status}`);
  const result = await response.json();
  if (!result.ok) throw new Error(result.error?.message ?? "The native bridge rejected the command.");
  assert(result.value.command === "forge.approvals", "Native command result mismatch");
  return result.value.result;
}
async function readApproval(operationId: string): Promise<ForgeApprovalView> {
  const result = await command({ op: "read", operation_id: operationId });
  assert(result.op === "approval", "Native approval read returned the wrong variant");
  return result.data;
}
function decisionRequest(route: Route): InputAnswer | null {
  const request = route.request();
  if (request.method() !== "POST" || !request.url().startsWith(scenario.bridgeUrl + "/invoke")) return null;
  const body = request.postDataJSON();
  const command = body.args?.call?.command;
  if (body.command !== "client_call") return null;
  if (command?.command === "inputs.answer") return command.answer;
  if (command?.command === "forge.approvals" && command.request?.op === "decide") return { kind: "forge_approval", answer: command.request.answer };
  return null;
}
async function settleFrame(page: Page) { await page.evaluate(() => new Promise<void>(done => requestAnimationFrame(() => requestAnimationFrame(() => done())))); }

const browser = await chromium.launch({ headless: true });
try {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, reducedMotion: "reduce" });
  const page = await context.newPage();
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(scenario.appUrl);
  for (const item of scenario.cases) {
    const before = await readApproval(item.operationId);
    assert(before.approval.state === "pending", "The scenario operation must come from a real pending native request");
    const dock = page.getByRole("region", { name: "Forge approval", exact: true });
    const card = dock.locator(`[data-forge-operation="${item.operationId}"]`);
    await card.waitFor({ state: "visible", timeout: 60_000 });
    assert(await card.getAttribute("data-forge-digest") === before.approval.binding.digest, "Displayed digest differs from native approval");
    const identity = await card.locator(".identity").innerText();
    assert(identity.includes(before.operation.identity.actor.login) && identity.includes(before.operation.identity.actor.account) && identity.includes(before.operation.identity.actor.origin), "Approval omitted native acting identity");
    assert(await card.locator(".payload script, .payload img, .payload button, .payload a, .payload iframe").count() === 0, "Provider payload created active markup");
    if (item.injectionText) assert((await card.locator(".payload").innerText()).includes(item.injectionText), "Injection fixture was not displayed as plain text");
    const geometry = await dock.evaluate(element => ({ client: element.clientWidth, scroll: element.scrollWidth, animation: getComputedStyle(element).animationName, pulse: getComputedStyle(element.querySelector(".pulse")!).animationName }));
    assert(geometry.scroll <= geometry.client + 1, "Narrow approval dock scrolls horizontally");
    assert(geometry.animation === "none" && geometry.pulse === "none", "Reduced motion did not stop dock animation");

    // A forged digest must fail at the actual server, not only in a UI fixture.
    let changedRejected = false;
    try { await command({ op: "decide", answer: { operation_id: item.operationId, digest: "0".repeat(64), decision: { decision: "approve", destructive_confirmation: null } } }); }
    catch { changedRejected = true; }
    assert(changedRejected && (await readApproval(item.operationId)).approval.state === "pending", "Changed digest was not rejected without altering the pending operation");

    if (item.exerciseGrant) {
      await dock.getByText("Grants and revocation", { exact: true }).click();
      await dock.getByLabel("Operations", { exact: true }).fill("3");
      await dock.getByLabel("Expires in minutes", { exact: true }).fill("15");
      const issued = page.waitForResponse(response => {
        if (!response.url().startsWith(scenario.bridgeUrl + "/invoke") || response.request().method() !== "POST") return false;
        return response.request().postDataJSON()?.args?.call?.command?.request?.op === "issue_grant";
      });
      await dock.getByRole("button", { name: "Create bounded grant", exact: true }).click();
      const result = await (await issued).json();
      assert(result.ok && result.value.result.op === "grant", "The native bridge did not confirm grant creation");
      const grantId: string = result.value.result.data.grant.grant_id;
      const row = dock.locator(`[data-grant-id="${grantId}"]`);
      await row.waitFor({ state: "visible" });
      await row.getByRole("button", { name: `Revoke grant ${grantId}`, exact: true }).click();
      await row.getByText("Revoked", { exact: true }).waitFor();
      const grants = await command({ op: "list_grants", after: null });
      assert(grants.op === "grants", "Native grant list variant mismatch");
      const grant = grants.data.grants.find(record => record.grant.grant_id === grantId);
      assert(grant?.revoked && grant.grant.source_operation_id === item.operationId && grant.grant.source_digest === before.approval.binding.digest && grant.grant.max_operations === 3, "Native journal did not retain the exact revoked grant");
      records.push({ operationId: item.operationId, grantId, revoked: true });
    }

    const destructive = before.approval.binding.tier === "destructive";
    const approve = card.getByRole("button", { name: destructive ? "Confirm and approve" : "Approve once", exact: true });
    if (destructive) {
      assert(await approve.isDisabled(), "Destructive operation lacks explicit confirmation");
      await card.getByRole("checkbox").check();
      assert(await approve.isEnabled(), "Explicit destructive confirmation did not enable approval");
    }
    await card.getByRole("button", { name: "Deny", exact: true }).focus();
    await page.keyboard.press("1");
    await settleFrame(page);
    assert((await readApproval(item.operationId)).approval.state === "pending", "Number shortcut approved a forge operation");

    let release!: () => void;
    const gate = new Promise<void>(resolve => { release = resolve; });
    let arrived!: () => void;
    const arrival = new Promise<void>(resolve => { arrived = resolve; });
    let sent: InputAnswer | null = null;
    const hold = async (route: Route) => {
      const answer = decisionRequest(route);
      if (answer?.kind === "forge_approval" && answer.answer.operation_id === item.operationId) { sent = answer; arrived(); await gate; }
      await route.continue();
    };
    await page.route("**/invoke", hold);
    try {
      const button = item.decision === "approve" ? approve : card.getByRole("button", { name: "Deny", exact: true });
      await button.focus();
      await page.keyboard.press("Enter");
      await Promise.race([arrival, Bun.sleep(10_000).then(() => { throw new Error("Focused button did not send a native decision"); })]);
      assert(await dock.getAttribute("aria-busy") === "true", "Pending decision did not mark the dock busy");
      assert(await approve.isDisabled() && await card.getByRole("button", { name: "Deny", exact: true }).isDisabled(), "Pending decision permitted a duplicate answer");
      const answer = sent as InputAnswer | null;
      assert(answer?.kind === "forge_approval" && answer.answer.operation_id === item.operationId && answer.answer.digest === before.approval.binding.digest && answer.answer.decision.decision === item.decision, "Browser sent a decision for the wrong queue item or digest");
      await page.screenshot({ path: join(directory, `${records.length}-pending.png`), fullPage: true });
    } finally { release(); await page.unroute("**/invoke", hold); }
    await card.waitFor({ state: "detached", timeout: 30_000 });
    const after = await readApproval(item.operationId);
    assert(after.approval.receipt?.answer.digest === before.approval.binding.digest && after.approval.receipt.answer.decision.decision === item.decision, "Native durable receipt does not match the UI decision");
    if (item.decision === "deny") assert(after.approval.state === "denied" && after.operation.state === "prepared", "Denied operation was dispatched");
    records.push({ operationId: item.operationId, decision: item.decision, tier: before.approval.binding.tier, state: after.approval.state, operationState: after.operation.state, narrow: geometry, digestRejected: changedRejected });
  }
  if (scenario.queuePair) {
    const { firstOperationId, secondOperationId } = scenario.queuePair;
    const before = [await readApproval(firstOperationId), await readApproval(secondOperationId)];
    assert(before.every(view => view.approval.state === "pending"), "Queue replacement requires two real pending native operations");
    const dock = page.getByRole("region", { name: "Forge approval", exact: true });
    const first = dock.locator(`[data-forge-operation="${firstOperationId}"]`);
    const second = dock.locator(`[data-forge-operation="${secondOperationId}"]`);
    let releaseFirst!: () => void, releaseSecond!: () => void, firstDelivered!: () => void, secondArrived!: () => void;
    const firstGate = new Promise<void>(resolve => { releaseFirst = resolve; });
    const secondGate = new Promise<void>(resolve => { releaseSecond = resolve; });
    const delivered = new Promise<void>(resolve => { firstDelivered = resolve; });
    const arrived = new Promise<void>(resolve => { secondArrived = resolve; });
    const hold = async (route: Route) => {
      const answer = decisionRequest(route);
      if (answer?.kind === "forge_approval" && answer.answer.operation_id === firstOperationId) {
        const response = await route.fetch();
        await firstGate;
        await route.fulfill({ response });
        firstDelivered();
        return;
      }
      if (answer?.kind === "forge_approval" && answer.answer.operation_id === secondOperationId) { secondArrived(); await secondGate; }
      await route.continue();
    };
    await page.route("**/invoke", hold);
    try {
      await first.getByRole("button", { name: "Deny", exact: true }).click();
      await second.waitFor({ state: "visible", timeout: 30_000 });
      assert(await second.getByRole("button", { name: "Deny", exact: true }).isEnabled(), "Old request pending state leaked into the next queue item");
      await second.getByRole("button", { name: "Deny", exact: true }).click();
      await Promise.race([arrived, Bun.sleep(10_000).then(() => { throw new Error("Next queue item did not send its own decision"); })]);
      releaseFirst();
      await delivered;
      await settleFrame(page);
      assert(await dock.getAttribute("aria-busy") === "true" && await second.getByRole("button", { name: "Deny", exact: true }).isDisabled(), "Old response cleared the next request's pending state");
    } finally { releaseFirst(); releaseSecond(); await page.unroute("**/invoke", hold); }
    await second.waitFor({ state: "detached", timeout: 30_000 });
    for (const prior of before) {
      const after = await readApproval(prior.operation.identity.operation_id);
      assert(after.approval.state === "denied" && after.operation.state === "prepared" && after.approval.receipt?.answer.digest === prior.approval.binding.digest, "Queue replacement lost an exact native denial receipt");
    }
    records.push({ queueReplacement: { firstOperationId, secondOperationId }, lateResponseIsolated: true });
  }
  assert(errors.length === 0, `Browser errors: ${errors.join("; ")}`);
  const report = { measuredAt: new Date().toISOString(), platform: process.platform, architecture: process.arch, chromium: browser.version(), nativeBridge: scenario.bridgeUrl, isolationRoot: root, records, errors, exclusions: ["Packaged desktop WebView", "Linux qualification when running on macOS", "Provider effects and final-send owner liveness require the paired native backend report"] };
  const output = join(directory, "approval-browser.json");
  await Bun.write(output, JSON.stringify(report, null, 2));
  await chmod(output, 0o600);
  console.log(JSON.stringify({ evidence: output, cases: scenario.cases.length, result: "APPROVAL_DOCK_NATIVE_BROWSER_OK" }));
} finally { await browser.close(); }
