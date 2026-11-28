import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import type { ForgeApprovalView, ForgeMutationIdentity, ForgeMutationRecord, ForgeResourceHandle, StableRepositoryId, TimelineItem } from "@melonsmasher/noli-contracts";
import { ICONS, svgMarkup, type IconName } from "@melonsmasher/noli-presentation/brand";
import { conversationRows, isForgeChangeEntry, type ForgeChangeEntry } from "@melonsmasher/noli-presentation/timeline";
import { FORGE_ICON_PATH } from "../forge-links";

const module = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const runtime = (path: string) => JSON.stringify(new URL(`../../../node_modules/svelte/src/${path}`, import.meta.url).href);
async function serverComponent(file: string, replacements: [RegExp, string][] = []) {
  let code = compile(await readFile(new URL(file, import.meta.url), "utf8"), { filename: file, generate: "server", dev: false }).js.code
    .replace(/['"]svelte\/internal\/server['"]/g, runtime("internal/server/index.js"))
    .replace(/['"]svelte['"]/g, runtime("index-server.js"));
  for (const [from, to] of replacements) code = code.replace(from, to);
  return module(code);
}

// data: modules are cached by URL, so every render shares this one disclosure set.
const open = new Set<string>();
(globalThis as Record<string, unknown>).__forgeChangesOpen = open;
const presentation = (path: string): [RegExp, string] => [new RegExp(`['"]@melonsmasher/noli-presentation/${path}['"]`, "g"), JSON.stringify(import.meta.resolve(`@melonsmasher/noli-presentation/${path}`))];
/** Server-renders the production rows with the real Icon and presentation, against stand-in app state. */
const ForgeChanges = await (async () => {
  const icon = await serverComponent("Icon.svelte", [presentation("brand")]);
  const glyph = await serverComponent("StatusGlyph.svelte", [[/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(icon)]]);
  const url = await serverComponent("ForgeChanges.svelte", [
    presentation("forge"), presentation("timeline"),
    [/['"]\$lib\/store\.svelte['"]/g, JSON.stringify(module("export const store = { openLink() {} };"))],
    [/['"]\$lib\/forge-resources['"]/g, JSON.stringify(new URL("../forge-resources.ts", import.meta.url).href)],
    [/['"]\$lib\/timeline-state['"]/g, JSON.stringify(module("export function timelineState() { return { open: globalThis.__forgeChangesOpen, held: new Set() }; }"))],
    [/['"]\$lib\/input-dock['"]/g, JSON.stringify(module("export async function revealInputDock() { return { ok: true }; }"))],
    [/['"]\$lib\/surface['"]/g, JSON.stringify(module("export function surfaceVisibility() { return () => true; }"))],
    [/['"]\$lib\/deadline-clock\.svelte['"]/g, JSON.stringify(module("export function deadlineClock() { return { now: Date.now() }; }"))],
    [/['"]\$lib\/toasts\.svelte['"]/g, JSON.stringify(module("export const toasts = { push() {} };"))],
    [/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(icon)],
    [/['"]\.\/StatusGlyph\.svelte['"]/g, JSON.stringify(glyph)],
  ]);
  // The compiled production component is a runtime data: URL; no static import can name it.
  return (await import(url)).default;
})();

type Provider = "gitlab" | "github";
const account = "019a12a0-0000-7000-8000-000000000001";
function forgeView(provider: Provider, id: string, payload: ForgeMutationIdentity["payload"], operation: Partial<ForgeMutationRecord>, approval: Partial<ForgeApprovalView["approval"]>): ForgeApprovalView {
  const origin = provider === "gitlab" ? "https://git.example.test" : "https://github.com";
  const repository: StableRepositoryId = provider === "gitlab" ? { provider, project_id: "1" } : { provider, repository_id: "1", node_id: "R_1" };
  const subject = { kind: "thread", thread_id: "thread" } as const;
  const principal = { kind: "native", binding_id: "binding", native_session_id: "native", process_generation: 1 } as const;
  const target: ForgeResourceHandle = { origin, account, repository, kind: "issue", resource: provider === "gitlab" ? { type: "gitlab", id: "9", number: "219" } : { type: "github", id: "9", number: "219", node_id: null }, web_url: `${origin}/group/repo/-/issues/219` };
  return {
    grant_class: null,
    operation: { identity: { operation_id: id, command_id: id, subject, owner: principal, actor: { origin, account, user_id: "19", login: "MelonSmasher", authorization_generation: 1, binding_generation: 1 }, context: { repository: { origin, id: repository }, account, authorization_generation: 1, binding_generation: 1, origin_revision: 1, ca_policy: null }, target, payload, payload_digest: "p", precondition: { kind: "create" } }, state: "prepared", revision: 1, created_ms: 1, updated_ms: 1, evidence: null, detail: null, ...operation },
    approval: { binding: { operation_id: id, digest: "d", owner: { server_id: "s", machine_id: "m", subject, controller: null, principal }, prepared_revision: 1, tier: "operation", created_ms: 1, expires_ms: 9e15 }, state: "pending", receipt: null, consumed_ms: null, authorization: null, ...approval },
  };
}
type Outcome = { operation?: Partial<ForgeMutationRecord>; approval?: Partial<ForgeApprovalView["approval"]> };
const CONFIRMED: Outcome = { operation: { state: "acknowledged", evidence: { kind: "labels", values: [] } }, approval: { state: "consumed" } };
function write(provider: Provider, id: string, outcome: Outcome = CONFIRMED, payload: ForgeMutationIdentity["payload"] = { kind: "comment", body: "Looks good" }): TimelineItem {
  const view = forgeView(provider, id, payload, outcome.operation ?? {}, outcome.approval ?? {});
  const live = view.approval.state === "pending";
  return { id, binding_id: "binding", entry_id: `entry-${id}`, turn_id: "turn", on_path: true, created_ms: 1, body: { kind: "input", request_id: `forge-approval:${id}`, title: "Approve forge change", prompt: { kind: "forge_approval", approval: view }, state: live ? "live" : "answered", answer: null } };
}
function entries(items: TimelineItem[]): ForgeChangeEntry[] {
  const row = conversationRows(items)[0];
  if (row?.kind !== "activity") throw new Error("Forge writes must be activity rows");
  return row.entries.filter(isForgeChangeEntry);
}
/** Each write is its own chronological row (#314). */
function html(items: TimelineItem[], opened: string[] = []): string {
  open.clear();
  for (const key of opened) open.add(key);
  // Hydration markers are not content.
  return entries(items).map(entry => render(ForgeChanges, { props: { entry } }).body.replace(/<!--[^]*?-->/g, "")).join("");
}
const drawn = (name: IconName) => ICONS[name].map(svgMarkup).join("");
/** The timeline is for reading: rows never carry decision controls or form fields. */
function readOnly(body: string) {
  expect(body).not.toMatch(/<(input|select|textarea|form)\b/);
  expect(body).not.toMatch(/>\s*(Approve|Deny|Approve once|Confirm and approve)\s*</);
  expect(body).not.toContain("Grants and revocation");
}

test("a single write names its change, links its resource and shows the forge's own logo", () => {
  for (const provider of ["gitlab", "github"] as const) {
    const body = html([write(provider, "one")]);
    expect(body).toContain(drawn(provider));
    expect(body).not.toContain(drawn(provider === "gitlab" ? "github" : "gitlab"));
    // The mark is identity only, with no badge (#315); a confirmed write needs no attention, so it shows no status mark (noli#338).
    expect(body).not.toContain('class="badge"');
    expect(body).not.toContain('class="status-glyph ');
    // The same chip as a Markdown link to the issue: its kind's colour class, icon and label.
    expect(body).toMatch(new RegExp(`Commented on\\s*<a class="forge-link forge-issue[^"]*" href="https://[^"]+/issues/219" aria-label="issue #219"[^>]*><svg[^>]*><path d="${FORGE_ICON_PATH.issue}"></path></svg><span class="forge-link-kind[^"]*">Issue</span>#219</a>`));
    expect(body).toContain(`aria-label="${provider === "gitlab" ? "GitLab" : "GitHub"}"`);
    expect(body).not.toContain('data-status="done"');
    expect(body).not.toContain(drawn("check"));
    expect(body).toContain('data-forge-outcome="confirmed"');
    expect(body).not.toContain("MelonSmasher");
    readOnly(body);
  }
});

test("outcomes have a shape and a name, not colour alone", () => {
  for (const [outcome, operation, approval, text, status] of [
    ["denied", {}, { state: "denied" }, "Didn't comment on issue #219. Denied", "stopped"],
    ["failed", { state: "failed", detail: "422 Unprocessable" }, { state: "consumed" }, "Couldn't comment on issue #219. 422 Unprocessable", "failed"],
    ["unknown", { state: "unknown" }, { state: "consumed" }, "May not have commented on issue #219. The forge didn't confirm the outcome", "unknown"],
    ["conflict", { state: "conflict" }, { state: "consumed" }, "Couldn't comment on issue #219. The target changed after approval", "failed"],
  ] as const) {
    const body = html([write("gitlab", outcome, { operation, approval })]);
    expect(body).toContain(`data-forge-outcome="${outcome}"`);
    expect(body).toContain(`data-status="${status}" aria-label="${text}"`);
    expect(body).toContain(drawn(({ stopped: "slash", failed: "x", unknown: "question" } as const)[status]));
    // Not done: never the past tense.
    expect(body).not.toContain("Commented on");
  }
});

test("ask mode: a pending write is a read-only row pointing at the dock", () => {
  const body = html([write("gitlab", "a"), write("gitlab", "b"), write("gitlab", "wait", {}, { kind: "issue", mutation: { action: "state", closed: true } })]);
  expect(body.match(/class="change /g)?.length).toBe(3);
  expect(body).toContain("Closing");
  expect(body).toContain('data-forge-outcome="awaiting"');
  expect(body).toMatch(/<button class="status-glyph waiting[^"]*" type="button" data-status="waiting" aria-label="Waiting for your approval to close issue #219. Review it in the message dock"/);
  readOnly(body);
});

test("Yolo and grant writes show only the action row, with no approval UI", () => {
  const receipt = { answer: { operation_id: "y", digest: "d", decision: { decision: "approve", destructive_confirmation: null } }, decided_ms: 1, policy: "yolo", user: forgeView("gitlab", "y", { kind: "comment", body: "" }, {}, {}).approval.binding.owner } as const;
  for (const approval of [{ state: "consumed", receipt, authorization: { kind: "approval" } }, { state: "consumed", authorization: { kind: "grant", grant_id: "g" } }] as const) {
    const body = html([write("gitlab", "y", { operation: CONFIRMED.operation, approval })], ["forge:y"]);
    expect(body).toContain("Commented on");
    expect(body).not.toContain('data-status="done"');
    expect(body).not.toMatch(/approv|yolo|grant/i);
    readOnly(body);
  }
});

test("row details are a read-only record of the change", () => {
  const body = html([write("gitlab", "one", { operation: { state: "failed", detail: "422 Unprocessable" }, approval: { state: "consumed" } })], ["forge:one"]);
  expect(body).toContain('aria-expanded="true"');
  expect(body).toMatch(/<dt[^>]*>Account<\/dt><dd[^>]*><bdi>MelonSmasher<\/bdi><\/dd>/);
  expect(body).toContain("Looks good");
  expect(body).toContain("422 Unprocessable");
  readOnly(body);
});
