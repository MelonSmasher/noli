import { expect, test } from "bun:test";
import { beginSend, pendingItem, moveSends, reconcileSends, canRestoreDraft, projectSettings, reconcileSettings, revertOperation, reconcileAnswers, projectAnswers, projectMessageQueue, reconcileMessageQueue, projectThread, type MessageQueueOverride, type ThreadOverlay } from "./optimistic";
import { mapBounded } from "./bounded";
import type { MessageQueue, ThreadSettings, ThreadSummary, TimelineItem } from "@melonsmasher/noli-contracts";

const image = { data: "aGVsbG8=", mime_type: "image/png", name: "capture.png" };
function receipt(id: string, text: string, turnId?: string): TimelineItem {
  return { id, turn_id: turnId, binding_id: "binding", created_ms: 1, on_path: true, body: { kind: "user_message", text } };
}

test("admission immediately creates a pending row with text, references and images", () => {
  const send = beginSend("a", "draft", "Hello [[reference]]", [image], "prompt", 123);
  const row = pendingItem(send, "binding");
  expect(row.body).toEqual({ kind: "prompt", text: "Hello [[reference]]", images: [image], delivery: "prompt", state: "pending" });
  expect(row.created_ms).toBe(123);
  expect(send.images).not.toBe([image]);
});
test("turn IDs take precedence over identical text", () => {
  const send = beginSend("turn-a", "thread", "same", [], "prompt");
  expect(reconcileSends([send], [receipt("other", "same", "turn-b")])).toHaveLength(1);
  expect(reconcileSends([send], [receipt("own", "rewritten", "turn-a")])).toEqual([]);
});
test("duplicate text and uncorrelated native entries never acknowledge a send", () => {
  const a = beginSend("a", "thread", "same", [], "steer");
  const b = beginSend("b", "thread", "same", [], "steer");
  expect(reconcileSends([a, b], [receipt("native", "same")])).toEqual([a, b]);
  expect(reconcileSends([a, b], [receipt("turn:a", "same", "a")])).toEqual([b]);
  expect(reconcileSends([b], [receipt("turn:a", "same", "a")])).toEqual([b]);
  expect(reconcileSends([b], [receipt("turn:b", "same", "b")])).toEqual([]);
});
test("prepared context is reconciled by identity, not changed text", () => {
  const send = beginSend("a", "thread", "reference", [], "prompt");
  expect(reconcileSends([send], [receipt("own", "rewritten", "a")])).toEqual([]);
});
test("optimistic and accepted steer keep one stable row identity through delivery", () => {
  const send = beginSend("a", "thread", "change course", [image], "steer", 12);
  const optimistic = pendingItem(send, "binding");
  expect(optimistic.id).toBe("turn:a");
  const accepted = { ...optimistic, created_ms: 13 };
  expect(reconcileSends([send], [])).toEqual([send]);
  expect(reconcileSends([send], [accepted])).toEqual([]);
  for (const state of ["pending", "delivering", "sent"] as const) {
    const current = { ...accepted, body: { ...accepted.body, state } };
    expect(current.id).toBe(optimistic.id);
  }
  expect(pendingItem({ ...send, cancelled: true }, "binding").body).toMatchObject({ state: "cancelled" });
});
test("failure restores only an untouched cleared composer", () => {
  const cleared = { textVersion: 2, imagesVersion: 3 };
  expect(canRestoreDraft(cleared, cleared)).toBe(true);
  expect(canRestoreDraft({ ...cleared, textVersion: 4 }, cleared)).toBe(false);
  expect(canRestoreDraft({ ...cleared, imagesVersion: 4 }, cleared)).toBe(false);
  expect(revertOperation([{ id: "failed" }, { id: "later" }], "failed")).toEqual([{ id: "later" }]);
});
test("draft to thread migration preserves optimistic identity and attachments", () => {
  const send = beginSend("a", "draft", "hello", [image], "prompt");
  const moved = moveSends([send], "draft", "thread#binding");
  expect(moved[0]).toEqual({ ...send, key: "thread#binding" });
  expect(pendingItem(moved[0]!, "binding").id).toBe(pendingItem(send, "").id);
  expect(reconcileSends(moved, [receipt("own", "hello", "a")])).toEqual([]);
});
test("settings project immediately, agree with stream and revert without undoing later picks", () => {
  const settings: ThreadSettings = { approval: "agent_default", model: "old", thinking: "low", auto_compaction: true, extended_context: false };
  const overrides = [{ id: "model", patch: { model: "new", thinking: "high" } }, { id: "effort", patch: { thinking: "medium" } }, { id: "approval", patch: { approval: "always_ask" as const } }];
  expect(projectSettings(settings, overrides)).toEqual({ ...settings, model: "new", thinking: "medium", approval: "always_ask" });
  expect(projectSettings(settings, revertOperation(overrides, "model"))).toEqual({ ...settings, thinking: "medium", approval: "always_ask" });
  expect(reconcileSettings(overrides, { ...settings, model: "new", thinking: "high" }).map(value => value.id)).toEqual(["effort", "approval"]);
});
test("context controls and atomic prewalk project, reconcile and revert independently", () => {
  const settings: ThreadSettings = { approval: "always_ask", auto_compaction: true, extended_context: false, prewalk: { enabled: false, target: "@smol" } };
  const overrides = [{ id: "compact", patch: { auto_compaction: false } }, { id: "extended", patch: { extended_context: true } }, { id: "prewalk", patch: { prewalk: { enabled: true, target: "@slow" } } }];
  expect(projectSettings(settings, overrides)).toMatchObject({ auto_compaction: false, extended_context: true, prewalk: { enabled: true, target: "@slow" } });
  expect(projectSettings(settings, revertOperation(overrides, "compact"))).toMatchObject({ auto_compaction: true, extended_context: true });
  expect(projectSettings(settings, revertOperation(overrides, "extended"))).toMatchObject({ auto_compaction: false, extended_context: false });
  expect(reconcileSettings(overrides, projectSettings(settings, overrides))).toEqual([]);
});
test("approval hides while pending and reappears on rollback", () => {
  const input: TimelineItem = { id: "input", binding_id: "binding", created_ms: 1, on_path: true, body: { kind: "input", request_id: "request", state: "live", title: "Approve", prompt: { kind: "confirm", message: "Continue?" } } };
  expect(reconcileAnswers(["request"], [input])).toEqual(["request"]);
  expect(projectAnswers([input], ["request"])[0]?.body).toMatchObject({ state: "answered" });
  expect(projectAnswers([input], [])[0]?.body).toMatchObject({ state: "live" });
  expect(reconcileAnswers(["request"], [{ ...input, body: { ...input.body, state: "answered" } } as TimelineItem])).toEqual([]);
});

test("a final settings snapshot also retires older superseded field overrides", () => {
  const settings: ThreadSettings = { approval: "agent_default", model: "new", thinking: "medium", prewalk: { target: "@smol", enabled: true } };
  const overrides = [{ id: "model", patch: { model: "new", thinking: "high" } }, { id: "effort", patch: { thinking: "medium" } }, { id: "prewalk", patch: { prewalk: { enabled: true, target: "@smol" } } }];
  expect(reconcileSettings(overrides, settings)).toEqual([]);
  expect(projectSettings(settings, reconcileSettings(overrides, settings))).toEqual(settings);
});


test("queued sends retain their caller identity before server acceptance", () => {
  const send = beginSend("queued-a", "thread", "same", [image], "queue");
  expect(send).toMatchObject({ id: "queued-a", delivery: "queue" });
  expect(reconcileSends([send], [])).toEqual([send]);
  expect(reconcileSends([send], [receipt("turn:queued-a", "same", "queued-a")])).toEqual([]);
});

test("server queued actions project by ID and each revert without undoing later actions", () => {
  const a = { id: "a", text: "same", images: [], created_ms: 1, updated_ms: 1 };
  const b = { ...a, id: "b" };
  const queue: MessageQueue = { revision: 0, items: [a, b], held: "stopped" };
  const actions: MessageQueueOverride[] = [
    { id: "edit", action: "edit", message: { ...a, text: "edited", images: [image] } },
    { id: "move", action: "move", messageId: "b", before: "a" },
    { id: "resume", action: "resume" },
  ];
  expect(projectMessageQueue(queue, actions)).toMatchObject({ revision: 0, items: [b, { ...a, text: "edited", images: [image] }], held: null });
  expect(projectMessageQueue(queue, revertOperation(actions, "edit")).items[1]).toEqual(a);
  expect(projectMessageQueue(queue, revertOperation(actions, "move")).items.map(message => message.id)).toEqual(["a", "b"]);
  expect(projectMessageQueue(queue, revertOperation(actions, "resume")).held).toBe("stopped");
  expect(reconcileMessageQueue(actions, projectMessageQueue(queue, actions))).toEqual([]);
  for (const action of ["remove", "steer"] as const) {
    const operation: MessageQueueOverride = { id: action, action, messageId: "b", revision: 0 };
    expect(projectMessageQueue(queue, [operation]).items).toEqual([a]);
    expect(projectMessageQueue(queue, revertOperation([operation], action))).toEqual(queue);
    expect(reconcileMessageQueue([operation], { revision: 1, items: [a], held: "stopped" })).toEqual([]);
  }
  expect(queue).toEqual({ revision: 0, items: [a, b], held: "stopped" });
});

test("missing native queue state is not an acknowledgement of pending cancellation", () => {
  const operation: MessageQueueOverride = { id: "cancel", action: "remove", messageId: "provisional", revision: 3 };
  expect(reconcileMessageQueue([operation], { revision: 3, items: [], held: null })).toEqual([operation]);
  expect(reconcileMessageQueue([operation], { revision: 4, items: [], held: null })).toEqual([]);
});

test("later server queue edit and move receipts retire superseded projections", () => {
  const a = { id: "a", text: "original", images: [], created_ms: 1, updated_ms: 1 };
  const b = { ...a, id: "b" }, c = { ...a, id: "c" };
  const actions: MessageQueueOverride[] = [
    { id: "edit-one", action: "edit", message: { ...a, text: "first" } },
    { id: "edit-two", action: "edit", message: { ...a, text: "last" } },
    { id: "move-one", action: "move", messageId: "a", before: "c" },
    { id: "move-two", action: "move", messageId: "a", before: null },
  ];
  expect(reconcileMessageQueue(actions, { revision: 0, items: [b, c, { ...a, text: "last" }], held: null })).toEqual([]);
});

test("an accepted prompt hold remains resumable without additional queued messages", () => {
  const queue: MessageQueue = { revision: 0, items: [], held: "stopped" };
  const resume: MessageQueueOverride = { id: "resume", action: "resume" };
  expect(projectMessageQueue(queue, [])).toEqual(queue);
  expect(projectMessageQueue(queue, [resume])).toEqual({ revision: 0, items: [], held: null });
  expect(projectMessageQueue(queue, revertOperation([resume], resume.id))).toEqual(queue);
  expect(reconcileMessageQueue([resume], queue)).toEqual([resume]);
  expect(reconcileMessageQueue([resume], { revision: 0, items: [], held: null })).toEqual([]);
});

test("thread lifecycle overlays project in order, hide removed rows and leave the server row untouched", () => {
  const row = { id: "t", title: "Old", revision: 3, snoozed_until_ms: null, settlement: { settled: false, settled_ms: null, reason: null, kept_active: false, auto_settle_disabled: false } } as unknown as ThreadSummary;
  const overlays: ThreadOverlay[] = [
    { id: "rename", patch: { title: "New" } },
    { id: "settle", patch: { settlement: { settled: true, settled_ms: 5, reason: "manual" } } },
  ];
  const shown = projectThread(row, overlays)!;
  expect(shown).toMatchObject({ title: "New", revision: 3, settlement: { settled: true, settled_ms: 5, reason: "manual", auto_settle_disabled: false } });
  expect(row.title).toBe("Old");
  expect(row.settlement.settled).toBe(false);
  expect(projectThread(row, [])).toBe(row);
  expect(projectThread(row, [...overlays, { id: "archive", patch: { state: "archived" }, removed: true }])).toBeNull();
  // Reverting one operation leaves the others.
  expect(projectThread(row, revertOperation(overlays, "rename"))?.title).toBe("Old");
});

test("answer reconciliation keeps identity when nothing changed and reads approvals without copying history", () => {
  const live: TimelineItem = { id: "input", binding_id: "b", created_ms: 1, on_path: true, body: { kind: "input", request_id: "request", state: "live", title: "Approve", prompt: { kind: "confirm", message: "Continue?" } } };
  const answered = ["request", "approval"];
  const approval = { ...live, id: "approval-item", body: { ...live.body, request_id: "approval" } } as TimelineItem;
  expect(reconcileAnswers(answered, [live], [approval])).toBe(answered);
  expect(reconcileAnswers(answered, [live], [])).toEqual(["request"]);
  const none: string[] = [];
  expect(reconcileAnswers(none, [live])).toBe(none);
});

test("bounded fan-out keeps order, caps concurrency and stops starting work after a failure", async () => {
  let active = 0, peak = 0;
  const started: number[] = [];
  const results = await mapBounded([1, 2, 3, 4, 5, 6], 2, async value => {
    started.push(value); active++; peak = Math.max(peak, active);
    await new Promise(resolve => setTimeout(resolve, 6 - value));
    active--;
    return value * 10;
  });
  expect(results).toEqual([10, 20, 30, 40, 50, 60]);
  expect(peak).toBe(2);
  started.length = 0;
  await expect(mapBounded([1, 2, 3, 4], 1, async value => { started.push(value); if (value === 2) throw new Error("stop"); return value; })).rejects.toThrow("stop");
  expect(started).toEqual([1, 2]);
});
