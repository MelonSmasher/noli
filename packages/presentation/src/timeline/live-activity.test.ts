/// <reference types="bun" />
import { expect, test } from "bun:test";
import type { ActivityEntry } from "./activity";
import type { GroupedConversationRow } from "./communication-groups";
import { liveActivity } from "./live-activity";
import { bash, read, thought } from "./__fixtures__/work-log-entries";

// T3 Code at defb7e6e: MessagesTimeline.logic.ts:229-261 (`liveWorkEntryLabel`),
// 1499-1570 (the live row) and 1960-2000 (the Thinking row).

const prompt = (id: string, created_ms: number, delivery: "prompt" | "steer" | "follow_up" = "prompt"): GroupedConversationRow => ({
  id, kind: "message", item: { id, created_ms, binding_id: "b", entry_id: null, turn_id: null, on_path: true, body: { kind: "prompt", text: "Go", delivery, state: "sent" } } as never,
});
const message = (id: string): GroupedConversationRow => ({
  id, kind: "message", item: { id, created_ms: 50, binding_id: "b", entry_id: null, turn_id: null, on_path: true, body: { kind: "assistant", blocks: [{ type: "text", text: "Done." }], model: null, error: null, aborted: false } } as never,
});
const activity = (entries: ActivityEntry[]): GroupedConversationRow => ({ id: `activity:${entries[0]!.id}`, kind: "activity", entries });
const draft = (id: string): GroupedConversationRow => ({ id, kind: "draft", draft: { messageId: id, role: "assistant", ended: false, blocks: [{ kind: "text", text: "Rerunning" }] } } as never);
const running = { running: true, startedMs: null };

test("idle: no header, live row or fallback", () => {
  expect(liveActivity([prompt("p", 10), activity([bash("ls")])], { running: false, startedMs: null })).toEqual({ header: null, liveRowId: null, liveItemId: null, label: "", thought: null, fallback: null });
});

test("a running tool is the live row, named T3's way in the present tense, under the latest thought's heading", () => {
  const first = read("a.ts");
  const row = activity([first, thought("**Checking the reviewers' findings**\n\nThe docs reviewer failed; I should rerun it.", true), bash("bun test e2e/login.spec.ts", "running", "Running the login test")]);
  expect(liveActivity([prompt("p", 10), row], running)).toEqual({
    header: { startedMs: 10, afterRowId: "p" }, liveRowId: row.id, liveItemId: `group:${first.id}`,
    label: "Running bun", thought: "Checking the reviewers' findings", fallback: null,
  });
});

test("without an intent the live row names the program: Running bun, then Ran bun once it passed", () => {
  const live = bash("bun test", "running");
  const row = activity([live]);
  expect(liveActivity([prompt("p", 10), row], running)).toMatchObject({ liveRowId: row.id, liveItemId: live.id, label: "Running bun", thought: null, fallback: null });
  expect(liveActivity([prompt("p", 10), activity([bash("bun test")])], running)).toMatchObject({ label: "Ran bun", fallback: null });
});

test("the thought line is the latest thought's first sentence when it has no bold heading", () => {
  const row = activity([thought("Read first. Then edit."), thought("Rerun without e2e. It needs a browser."), bash("bun test", "running")]);
  expect(liveActivity([prompt("p", 10), row], running).thought).toBe("Rerun without e2e.");
});

test("the latest tool failed: a Thinking row that opens the failed group replaces the live row", () => {
  const row = activity([bash("bun test"), bash("./deploy.sh staging", "fail", "Deploying to staging")]);
  expect(liveActivity([prompt("p", 10), row], running)).toMatchObject({ liveRowId: row.id, label: "Thinking", fallback: "thinking" });
  // A later running tool takes over again.
  const recovered = activity([bash("./deploy.sh staging", "fail"), bash("./deploy.sh --retry", "running", "Retrying the deploy")]);
  expect(liveActivity([prompt("p", 10), recovered], running)).toMatchObject({ label: "Running deploy.sh", fallback: null });
});

test("nothing live after the prompt, or only an unfinished thought: Thinking", () => {
  expect(liveActivity([prompt("p", 10)], running)).toEqual({ header: { startedMs: 10, afterRowId: "p" }, liveRowId: null, liveItemId: null, label: "Thinking", thought: null, fallback: "thinking" });
  const row = activity([thought("**Planning**\n\nFirst read.", true)]);
  expect(liveActivity([prompt("p", 10), row], running)).toMatchObject({ liveRowId: null, label: "Thinking", thought: "Planning", fallback: "thinking" });
});

test("a steer ends the trailing group but not the turn; the header stays after the prompt that started it", () => {
  const rows = [prompt("p", 10), activity([bash("ls", "running")]), prompt("s", 20, "steer")];
  expect(liveActivity(rows, running)).toMatchObject({ header: { startedMs: 10, afterRowId: "p" }, liveRowId: null, fallback: "thinking" });
  expect(liveActivity(rows, { running: true, startedMs: 7 }).header).toEqual({ startedMs: 7, afterRowId: "p" });
});

test("a streaming reply carries its own cursor: no live row and no fallback", () => {
  expect(liveActivity([prompt("p", 10), activity([bash("ls")]), draft("d")], running)).toMatchObject({ liveRowId: null, fallback: null, label: "" });
});

test("work before the active prompt never becomes the live row", () => {
  expect(liveActivity([prompt("old", 1), activity([bash("ls", "running")]), message("answer"), prompt("p", 10)], running)).toMatchObject({ liveRowId: null, fallback: "thinking" });
});

test("compacting replaces the live row with Compacting…", () => {
  expect(liveActivity([prompt("p", 10), activity([bash("ls")])], { running: true, startedMs: null, compacting: true })).toMatchObject({ liveRowId: null, label: "Compacting…", fallback: "compacting" });
});
