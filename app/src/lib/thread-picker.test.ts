import { expect, test } from "bun:test";
import type { HistoryPage, MachineView, ThreadSummary, TimelineBody, TimelineItem, UiCommand } from "@melonsmasher/noli-contracts";
import { parseContextReferences } from "@melonsmasher/noli-presentation/composer";
import { captureThreadReference, threadCandidates, threadSnapshot, THREAD_HISTORY_LIMIT, THREAD_SNAPSHOT_BYTES, type ThreadCandidate, type ThreadPickerServer } from "./thread-picker";

function thread(id: string, overrides: Partial<ThreadSummary> = {}): ThreadSummary {
  return { id, title: `Thread ${id}`, binding_id: `binding-${id}`, state: "active", settlement: { settled: false }, activity: "idle", last_activity_ms: 1, ...overrides } as ThreadSummary;
}
function machine(id: string, serverId = `server-${id}`): MachineView {
  return { machine: { id, label: `Device ${id}` }, state: { state: "connected", server: { server_id: serverId } } } as MachineView;
}
function server(threads: ThreadSummary[], id: string): ThreadPickerServer {
  return { threads: Object.fromEntries(threads.map(row => [row.id, row])), info: { server_id: id }, infoReady: true, synced: true, generation: 1, loadingError: null };
}
function candidate(row = thread("source")): ThreadCandidate {
  return { key: `remote/${row.id}`, machineId: "remote", serverId: "server-remote", generation: 1, device: "Laptop", thread: row, snoozed: false, status: "Idle" };
}
function item(id: string, body: TimelineBody, overrides: Partial<TimelineItem> = {}): TimelineItem {
  return { id, binding_id: "binding-source", on_path: true, created_ms: 1, body, ...overrides };
}

test("thread candidates include active and snoozed rows across connected devices only", () => {
  const machines: MachineView[] = [machine("local"), machine("remote"), { ...machine("offline"), state: { state: "failed", code: "offline", reason: "Disconnected" } }];
  const servers = {
    local: server([thread("current"), thread("settled", { settlement: { settled: true } } as Partial<ThreadSummary>), thread("archived", { state: "archived" }), thread("draft", { state: "draft", binding_id: null }), thread("other")], "server-local"),
    remote: server([thread("snoozed", { snoozed_until_ms: 1000, activity: "running" }), thread("current"), thread("settled-snoozed", { settlement: { settled: true }, snoozed_until_ms: 1000 } as Partial<ThreadSummary>)], "server-remote"),
    offline: server([thread("offline")], "server-offline"),
  };
  const result = threadCandidates(machines, servers, { machineId: "local", threadId: "current" }, "", 50);
  expect(result.map(row => row.key).sort()).toEqual(["local/other", "remote/current", "remote/snoozed"]);
  const snoozed = result.find(row => row.thread.id === "snoozed")!;
  expect(snoozed.snoozed).toBe(true);
  expect(snoozed.status).toBe("Running");
  expect(threadCandidates(machines, servers, null, "Device remote", 50).every(row => row.machineId === "remote")).toBe(true);
  expect(servers.remote.threads.snoozed!.snoozed_until_ms).toBe(1000);
});

test("bound empty drafts are excluded even when a native session created their binding", () => {
  const sources = server([thread("empty", { state: "draft" }), thread("recorded")], "server-remote");
  expect(threadCandidates([machine("remote")], { remote: sources }, null, "").map(row => row.thread.id)).toEqual(["recorded"]);
});
test("candidate identity requires synchronized server info matching authenticated connection", () => {
  const devices = [machine("remote")];
  const valid = server([thread("source")], "server-remote");
  expect(threadCandidates(devices, { remote: valid }, null, "")).toHaveLength(1);
  for (const change of [{ synced: false }, { infoReady: false }, { info: null }, { info: { server_id: "different-server" } }]) {
    expect(threadCandidates(devices, { remote: { ...valid, ...change } }, null, "")).toEqual([]);
  }
  const duplicate = [machine("local"), machine("alias", "server-local")];
  expect(threadCandidates(duplicate, { local: server([thread("current")], "server-local"), alias: server([thread("current")], "server-local") }, { machineId: "local", threadId: "current" }, "")).toEqual([]);
});

test("thread snapshot captures only readable on-path messages of the authenticated binding", () => {
  const selected = candidate(thread("source", { preview: "unverified preview" }));
  const history: HistoryPage = { before: "older", items: [
    item("user", { kind: "user_message", text: "Question" }),
    item("answer", { kind: "assistant", aborted: false, blocks: [{ type: "thinking", text: "private reasoning" }, { type: "text", text: "Answer" }] }),
    item("tool", { kind: "tool_result", call_id: "call", tool: "read", is_error: false, text: "tool bytes" }),
    item("other", { kind: "user_message", text: "other binding" }, { binding_id: "different" }),
    item("branch", { kind: "user_message", text: "off branch" }, { on_path: false }),
    item("pending", { kind: "prompt", delivery: "prompt", state: "pending", text: "not sent" }),
  ] };
  const snapshot = threadSnapshot(selected, history);
  expect(snapshot).toContain("User: Question\n\nAssistant: Answer");
  expect(snapshot).toContain("Binding: binding-source");
  for (const excluded of ["private reasoning", "tool bytes", "other binding", "off branch", "not sent", "unverified preview"]) expect(snapshot).not.toContain(excluded);
});

test("a watch wake exports as a system row, never as the user's message", () => {
  const status = "Forge watch: Pipeline 4672: queued";
  const origin = { kind: "forge_watch" as const, wake_id: "wake", events: [{ watch_id: "w", event_id: 10, class: "ci_state" as const, count: 1, summary: "Pipeline 4672: queued" }] };
  const history: HistoryPage = { items: [
    item("human", { kind: "prompt", delivery: "prompt", state: "sent", text: status }),
    item("wake", { kind: "prompt", delivery: "prompt", state: "sent", text: status, origin }),
    item("failed-wake", { kind: "prompt", delivery: "prompt", state: "failed", text: "Forge watch: retried", origin }),
  ] };
  const snapshot = threadSnapshot(candidate(), history);
  expect(snapshot).toContain(`User: ${status}\n\nSystem: ${status}`);
  expect(snapshot).not.toContain("retried");
});

test("captured snapshot bounds unicode bytes and token JSON escaping, retaining recent messages", () => {
  const selected = candidate();
  const history: HistoryPage = { items: [item("old", { kind: "user_message", text: "old omitted message" }), item("latest", { kind: "user_message", text: "最新".repeat(20_000) })] };
  const snapshot = threadSnapshot(selected, history);
  expect(new TextEncoder().encode(snapshot).length).toBeLessThanOrEqual(THREAD_SNAPSHOT_BYTES);
  expect(snapshot).not.toContain("�");
  expect(snapshot).not.toContain("old omitted message");
  expect(snapshot).toContain("最新");
});

test("explicit thread selection reads binding history only and inserts live provenance without a grant", async () => {
  const selected = candidate();
  const commands: UiCommand[] = [];
  const source = await captureThreadReference(selected, async (machineId, command) => {
    expect(machineId).toBe("remote"); commands.push(command);
    return { items: [item("answer", { kind: "assistant", aborted: false, blocks: [{ type: "text", text: "Authenticated retained answer" }] })] };
  }, () => true, 123);
  expect(commands).toEqual([{ command: "threads.binding_history", thread_id: "source", binding_id: "binding-source", before: null, limit: THREAD_HISTORY_LIMIT }]);
  const reference = parseContextReferences(source)[0]!.reference;
  expect(reference.kind).toBe("thread");
  expect(reference.mode).toBe("live");
  expect(reference.source).toEqual({ machineId: "remote", serverId: "server-remote", threadId: "source" });
  expect(reference.capturedAt).toBe(123);
  expect(reference.text).toContain("Authenticated retained answer");
  expect(reference.source.referenceId).toBeUndefined();
  const escaped = await captureThreadReference(selected, async () => ({ items: [item("control", { kind: "user_message", text: "\u0000".repeat(50_000) })] }), () => true);
  expect(parseContextReferences(escaped)).toHaveLength(1);
});

test("history errors and navigation races cannot insert stale or invented context", async () => {
  const selected = candidate();
  await expect(captureThreadReference(selected, async () => { throw new Error("Authenticated history unavailable"); }, () => true)).rejects.toThrow("Authenticated history unavailable");
  let current = true;
  let resolve!: (history: HistoryPage) => void;
  const pending = captureThreadReference(selected, () => new Promise<HistoryPage>(done => { resolve = done; }), () => current);
  current = false; resolve({ items: [] });
  await expect(pending).rejects.toThrow("changed");
  let reads = 0;
  await expect(captureThreadReference(selected, async () => { reads++; return { items: [] }; }, () => false)).rejects.toThrow("changed");
  expect(reads).toBe(0);
  await expect(captureThreadReference(candidate(thread("unbound", { binding_id: null })), async () => { reads++; return { items: [] }; }, () => true)).rejects.toThrow("no recorded conversation");
  expect(reads).toBe(0);
});
