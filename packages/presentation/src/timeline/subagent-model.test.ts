import { describe, expect, test } from "bun:test";
import {
  agentActivity, agentDetail, agentName, agentStartMs, agentStatus, agentTitle, agentTotals, agentTree, applySubagentsChanged, breadcrumbPath, groupTiming, isActive,
  reportPreview, siblingId, statusLabel, statusSummary, structuredReport,
} from "./subagent-model";
import type { SubagentInfo } from "@melonsmasher/noli-contracts";

function agent(id: string, overrides: Partial<SubagentInfo> = {}): SubagentInfo {
  return {
    id, agent: "task", description: null, status: "running", task: null, current_tool: null, last_intent: null,
    tool_count: 0, tokens: 0, cost: 0, duration_ms: 0, kind: "sub", state: "running", live: true, streaming: false,
    parent_id: null, created_at: 0, last_activity: 0, ...overrides,
  } as SubagentInfo;
}
const ids = (rows: { agent: SubagentInfo; depth: number }[]) => rows.map(row => `${row.agent.id}@${row.depth}`);

describe("agentStatus", () => {
  test("terminal lifecycle beats live-looking fields", () => {
    const busy = { state: "running", streaming: true, current_tool: "ask" } as const;
    expect(agentStatus(agent("a", { ...busy, status: "completed" }))).toBe("done");
    expect(agentStatus(agent("a", { ...busy, status: "failed" }))).toBe("failed");
    expect(agentStatus(agent("a", { ...busy, status: "aborted" }))).toBe("stopped");
    expect(agentStatus(agent("a", { status: "running", state: "terminated", streaming: true }))).toBe("stopped");
    expect(agentStatus(agent("a", { status: "terminated", state: "unknown" }))).toBe("stopped");
  });

  test("a stopped root turns stale activity into Stopped, never a moving indicator", () => {
    const stale = agent("a", { status: "running", state: "running", streaming: true, current_tool: "wait", last_activity: 5 });
    expect(agentStatus(stale, false)).toBe("stopped");
    expect(isActive(agentStatus(stale, false))).toBe(false);
    expect(agentStatus(agent("q", { status: "pending", state: "unknown" }), false)).toBe("stopped");
    expect(agentStatus(agent("d", { status: "completed" }), false)).toBe("done");
    expect(agentStatus(agent("i", { status: "idle", state: "idle" }), false)).toBe("done");
    expect(agentStatus(agent("u", { status: "", state: "unknown" }), false)).toBe("unknown");
  });

  test("bridge lifecycle and progress status combine honestly", () => {
    expect(agentStatus(agent("a", { status: "running", state: "idle" }))).toBe("done");
    expect(agentStatus(agent("a", { status: "parked", state: "parked" }))).toBe("done");
    expect(agentStatus(agent("a", { status: "running", state: "unknown" }))).toBe("working");
    expect(agentStatus(agent("a", { status: "pending", state: "unknown" }))).toBe("queued");
    expect(agentStatus(agent("a", { status: "", state: "unknown" }))).toBe("unknown");
    expect(agentStatus(agent("a", { status: "mystery", state: "unknown" }))).toBe("unknown");
    expect(agentStatus(agent("a", { status: "Completed " }))).toBe("done");
  });

  test("queued stays queued even with waiting-looking evidence", () => {
    expect(agentStatus(agent("a", { status: "pending", state: "unknown", current_tool: "ask" }))).toBe("queued");
  });

  test("exact question tools mean waiting_user", () => {
    expect(agentStatus(agent("a", { current_tool: "ask" }))).toBe("waiting_user");
    expect(agentStatus(agent("a", { current_tool: "functions.ask" }))).toBe("waiting_user");
    expect(agentStatus(agent("a", { current_tool: " ask_user_question " }))).toBe("waiting_user");
  });

  test("exact wait tools mean waiting_work", () => {
    expect(agentStatus(agent("a", { current_tool: "wait" }))).toBe("waiting_work");
    expect(agentStatus(agent("a", { current_tool: "functions.wait_for_completion" }))).toBe("waiting_work");
  });

  test("intent prose and near-miss tool names never imply waiting", () => {
    for (const last_intent of [
      "Waiting for user approval",
      "Waiting for CI",
      "Asking the user which branch to use",
      "Implementing approval flow for user settings",
      "Adding wait timeout to the worker",
    ]) expect(agentStatus(agent("a", { last_intent }))).toBe("working");
    // Without arguments a shell CI watch is indistinguishable from any command.
    expect(agentStatus(agent("a", { current_tool: "bash", last_intent: "Waiting for CI" }))).toBe("working");
    for (const current_tool of ["read_ask_notes", "awaiter", "await", "constructor", "toString", "wait_until_ready", "asking"]) {
      expect(agentStatus(agent("a", { current_tool }))).toBe("working");
    }
    expect(agentStatus(agent("a", { task: "Wait for CI then ask the user", description: "Waiting for approval" }))).toBe("working");
  });

  test("labels and activity", () => {
    expect(statusLabel("waiting_user")).toBe("Waiting on you");
    expect(statusLabel("unknown")).toBe("Unknown");
    expect(["working", "waiting_user", "waiting_work", "queued"].every(s => isActive(s as never))).toBe(true);
    expect(["done", "failed", "stopped", "unknown"].some(s => isActive(s as never))).toBe(false);
  });
});

describe("text", () => {
  test("title prefers description, then task first line, then agent, then id", () => {
    expect(agentTitle(agent("a", { description: "Scan repo", task: "Other" }))).toBe("Scan repo");
    expect(agentTitle(agent("a", { description: "  ", task: "\n  Fix bug\nDetails" }))).toBe("Fix bug");
    expect(agentTitle(agent("a", { agent: "explore" }))).toBe("explore");
    expect(agentTitle(agent("a", { agent: " " }))).toBe("a");
    expect(agentTitle(agent("a", { description: "x".repeat(200) })).length).toBe(120);
  });

  test("detail shows live activity while active and the report once finished", () => {
    const live = agent("a", { description: "Scan", current_tool: "read", last_intent: "Reading config" });
    expect(agentDetail(live)).toBe("Reading config");
    expect(agentDetail(agent("a", { description: "Scan", current_tool: "grep" }))).toBe("Running grep");
    expect(agentDetail(agent("a", { status: "completed", description: "Scan", last_intent: "Reading" }), "Found 3 issues\nmore")).toBe("Found 3 issues");
    expect(agentDetail(agent("a", { status: "completed", description: "Scan", last_intent: "Reading" }))).toBe("Reading");
    expect(agentDetail(agent("a", { task: "Same" }))).toBe("");
    expect(agentDetail(live, "Report", false)).toBe("Report");
  });

  test("roster name and activity never repeat each other", () => {
    // OMP children: the name is `agent`, or the id when `agent` only repeats the definition.
    const lane = agent("QueueBulk", { agent: "QueueBulk", description: "Complete assignment thoroughly:\n# Gap", definition: "task" });
    expect(agentName(lane)).toBe("QueueBulk");
    expect(agentName(agent("QueueBulkC", { agent: "track-ui-ux", definition: "track-ui-ux" }))).toBe("QueueBulkC");
    expect(agentName(agent("a", { agent: " " }))).toBe("a");
    expect(agentActivity(lane)).toBe("Complete assignment thoroughly:");
    expect(agentActivity({ ...lane, last_intent: "Reading the queue model" })).toBe("Reading the queue model");
    expect(agentActivity({ ...lane, status: "completed", state: "terminated" }, "Queue groups shipped")).toBe("Queue groups shipped");
    // Nothing beyond the name is known: show nothing rather than the name twice.
    expect(agentActivity(agent("explore", { agent: "explore" }))).toBe("");
  });

  test("roster deltas replace rows in place, append new ones, apply removals first and keep unchanged identities", () => {
    const [a, b, c] = ["a", "b", "c"].map(id => agent(id));
    const roster = [a!, b!, c!];
    const changedB = agent("b", { tokens: 9 }), d = agent("d"), readded = agent("a", { tokens: 2 });
    const next = applySubagentsChanged(roster, [changedB, d, readded], ["a"]);
    expect(next.map(row => row.id)).toEqual(["b", "c", "d", "a"]);
    expect(next[0]).toBe(changedB);
    expect(next[1]).toBe(c);
    expect(roster.map(row => row.id)).toEqual(["a", "b", "c"]);
    // The indexed path (more than 16 rows) reaches the same roster.
    const many = Array.from({ length: 20 }, (_, i) => agent(`n${i}`, { tokens: i }));
    const large = applySubagentsChanged([...roster, ...many.slice(0, 10)], [changedB, ...many], ["a"]);
    expect(large.map(row => row.id)).toEqual(["b", "c", ...many.map(row => row.id)]);
    expect(large[0]).toBe(changedB);
  });

  test("structured reports preview summary or the first string without leaking serialized fields", () => {
    const report = JSON.stringify({ files: ["a.ts"], note: "First string", summary: "Release boundary mapped", safeReads: true });
    expect(reportPreview(report)).toBe("Release boundary mapped");
    expect(agentDetail(agent("a", { status: "completed" }), report)).toBe("Release boundary mapped");
    expect(structuredReport(report)).toEqual({ files: ["a.ts"], note: "First string", summary: "Release boundary mapped", safeReads: true });
    expect(reportPreview('{"files":["a.ts"],"note":"First string","summary":"  "}')).toBe("First string");
    expect(reportPreview('{"summary":42,"note":"Readable result"}')).toBe("Readable result");
    expect(reportPreview('{"files":["a.ts"],"ok":true}')).toBe("Structured report");
    expect(reportPreview('{}')).toBe("Structured report");
    expect(reportPreview('## Markdown report\nDetails')).toBe("## Markdown report");
  });

  test("summary orders attention first and counts per status", () => {
    const agents = [
      agent("a"), agent("b"), agent("c", { current_tool: "ask" }), agent("d", { status: "completed" }), agent("e", { status: "failed" }),
    ];
    expect(statusSummary(agents)).toBe("1 waiting on you · 1 failed · 2 working · 1 done");
    expect(statusSummary(agents, false)).toBe("1 failed · 1 done · 3 stopped");
    expect(statusSummary([])).toBe("No agents");
  });
});

describe("totals and timing", () => {
  test("totals sum activity counters without native cost or token accounting", () => {
    const totals = agentTotals([
      agent("a", { tokens: 100, cost: 0.5, tool_count: 3, duration_ms: 1500 }),
      agent("b", { tokens: 0, input_tokens: 40, output_tokens: 2, cost: 0, session_cost: 0.25, tool_count: 1, duration_ms: 500 }),
      agent("c", { tokens: 7, input_tokens: 999, cost: 0.1, session_cost: 9 }),
    ]);
    expect(totals).toEqual({ tools: 4, duration: 2000 });
    expect(agentTotals([])).toEqual({ tools: 0, duration: 0 });
  });

  test("start time treats the protocol default 0 as unknown", () => {
    expect(agentStartMs(agent("a"))).toBeNull();
    expect(agentStartMs(agent("a", { created_at: 1_700_000_000_000 }))).toBe(1_700_000_000_000);
  });

  test("active group spans from earliest start to now", () => {
    const timing = groupTiming([agent("a", { created_at: 1000 }), agent("b", { created_at: 400, status: "completed", duration_ms: 100 })], true, 5000);
    expect(timing).toEqual({ start: 400, duration: 4600, active: true });
  });

  test("finished group ends at latest activity or start plus duration", () => {
    expect(groupTiming([
      agent("a", { status: "completed", created_at: 1000, duration_ms: 3000 }),
      agent("b", { status: "failed", created_at: 2000, last_activity: 6500 }),
    ], true, 99_999)).toEqual({ start: 1000, duration: 5500, active: false });
  });

  test("stopped root freezes the clock", () => {
    const rows = [agent("a", { created_at: 1000, last_activity: 1800, duration_ms: 500 })];
    expect(groupTiming(rows, false, 10_000)).toEqual({ start: 1000, duration: 800, active: false });
  });

  test("without spawn times the longest duration is the lower bound", () => {
    expect(groupTiming([agent("a", { duration_ms: 300 }), agent("b", { duration_ms: 900, status: "completed" })], true, 5000))
      .toEqual({ start: null, duration: 900, active: true });
    expect(groupTiming([])).toEqual({ start: null, duration: 0, active: false });
  });
});

describe("tree navigation", () => {
  const main = agent("main", { kind: "main" });
  const nested = [
    main,
    agent("a", { parent_id: "main" }),
    agent("a1", { parent_id: "a" }),
    agent("a1x", { parent_id: "a1" }),
    agent("a2", { parent_id: "a" }),
    agent("b", { parent_id: "main" }),
    agent("orphan", { parent_id: "gone" }),
  ];

  test("whole forest preorder with depth, each agent once", () => {
    expect(ids(agentTree(nested))).toEqual(["main@0", "a@1", "a1@2", "a1x@3", "a2@2", "b@1", "orphan@0"]);
  });

  test("rootIds include descendants with depth relative to the selection", () => {
    expect(ids(agentTree(nested, ["a", "b"]))).toEqual(["a@0", "a1@1", "a1x@2", "a2@1", "b@0"]);
    expect(ids(agentTree(nested, ["a", "a1"]))).toEqual(["a@0", "a1@1", "a1x@2", "a2@1"]);
    expect(ids(agentTree(nested, ["missing"]))).toEqual([]);
    expect(ids(agentTree(nested, []))).toEqual([]);
  });

  test("cycles and self parents terminate and still appear exactly once", () => {
    const rows = [
      agent("x", { parent_id: "y" }), agent("y", { parent_id: "x" }), agent("z", { parent_id: "y" }),
      agent("self", { parent_id: "self" }), agent("x", { description: "duplicate id" }),
    ];
    expect(ids(agentTree(rows))).toEqual(["self@0", "x@0", "y@1", "z@2"]);
    expect(ids(agentTree(rows, ["y"]))).toEqual(["y@0", "x@1", "z@1"]);
  });

  test("breadcrumb runs outermost first, excludes main, includes selection", () => {
    expect(breadcrumbPath(nested, "a1x").map(a => a.id)).toEqual(["a", "a1", "a1x"]);
    expect(breadcrumbPath(nested, "orphan").map(a => a.id)).toEqual(["orphan"]);
    expect(breadcrumbPath(nested, "main")).toEqual([]);
    expect(breadcrumbPath(nested, "missing")).toEqual([]);
    const cycle = [agent("x", { parent_id: "y" }), agent("y", { parent_id: "x" })];
    expect(breadcrumbPath(cycle, "x").map(a => a.id)).toEqual(["y", "x"]);
  });

  test("siblings wrap within the same parent and skip main", () => {
    expect(siblingId(nested, "a1", 1)).toBe("a2");
    expect(siblingId(nested, "a2", 1)).toBe("a1");
    expect(siblingId(nested, "a1", -1)).toBe("a2");
    expect(siblingId(nested, "a", -1)).toBe("b");
    expect(siblingId(nested, "a1x", 1)).toBeNull();
    expect(siblingId(nested, "main", 1)).toBeNull();
    expect(siblingId(nested, "missing", 1)).toBeNull();
    // Orphans share the root level with other parentless non-main agents.
    expect(siblingId([main, agent("o1", { parent_id: "gone" }), agent("o2")], "o1", 1)).toBe("o2");
  });
});
