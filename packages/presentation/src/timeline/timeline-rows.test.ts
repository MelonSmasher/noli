/// <reference types="bun" />
import { expect, test } from "bun:test";
import { conversationRows, deriveDurableConversation, type ActivityEntry, type ConversationItem } from "./activity";
import { groupCommunicationRows } from "./communication-groups";
import { liveActivity } from "./live-activity";
import { applyProjectedLive, deriveHistoricalProjection } from "./subagent-rows";
import { ACTIVITY_ROW_ENTRIES, boundActivityRows, estimateRowHeight, findMatches, mergeWorkLogs, rowGap, rowText, type TimelineRow } from "./timeline-rows";
import { summarizeWorkGroup, workLog } from "./work-log";
import type { GroupedConversationRow } from "./communication-groups";
import { RowLayout } from "./timeline-window";
import type { TimelineItem } from "@melonsmasher/noli-contracts";

const item = (id: string, body: TimelineItem["body"]): TimelineItem => ({ id, created_ms: 1, binding_id: "b", entry_id: null, turn_id: null, on_path: true, body });
const assistant = (id: string, blocks: Extract<TimelineItem["body"], { kind: "assistant" }>["blocks"]) =>
  item(id, { kind: "assistant", blocks, aborted: false, model: null, error: null });

const rows = groupCommunicationRows(conversationRows([
  item("p1", { kind: "prompt", text: "Why does **the cache** miss?", delivery: "prompt", state: "sent" }),
  assistant("a1", [
    { type: "thinking", text: `about the cache ${"and more ".repeat(20)}secret reasoning` },
    { type: "tool_call", call_id: "c1", name: "bash", arguments: { command: "rg cache" }, intent: "Searching cache users", result: { text: "hidden tool output cache", is_error: false } },
    { type: "text", text: "The [cache](https://example.com) key ignores `width`.\n\n```ts\nconst cache = new Map();\n```" },
  ]),
  item("f1", { kind: "attachment", attachment_id: "x", name: "cache-report.pdf", size: 10, caption: null }),
]));

test("find counts every visible occurrence across rows, mounted or not, in conversation order", () => {
  // The work log's hits are its entries' row labels: the thought's preview and the command.
  expect(findMatches(rows, "CACHE").map((match) => [rows.find((row) => row.id === match.id)!.kind, match.count, match.entry ?? null])).toEqual([
    ["message", 1, null],
    ["activity", 1, "a1:0"],
    ["activity", 1, "tool:c1"],
    ["message", 2, null],
    ["message", 1, null],
  ]);
});

test("a work group is searched as an open log reads: its summary and each entry's row label, not closed bodies", () => {
  const log = rows.find(row => row.kind === "activity")!;
  expect(findMatches(rows, "secret reasoning")).toEqual([]);
  expect(findMatches(rows, "hidden tool output")).toEqual([]);
  expect(findMatches(rows, "Searched cache users")).toEqual([]);
  expect(findMatches(rows, "Ran 1 command")).toEqual([{ id: log.id, count: 1 }]);
  // A command inside the group names its entry, so find can take the reader to it.
  expect(findMatches(rows, "rg cache")).toEqual([{ id: log.id, count: 1, entry: "tool:c1" }]);
  expect(findMatches(mergeWorkLogs(rows), "rg cache")).toEqual([{ id: log.id, count: 1, entry: "tool:c1" }]);
  // Copy of a closed log stays its summary.
  expect(rowText(log)).toBe("Ran 1 command");
});

test("copied text of an unmounted row is what the reader sees: link text, code without fences", () => {
  const answer = rows.find((row) => row.kind === "message" && row.item.body.kind === "assistant")!;
  expect(rowText(answer)).toBe("The cache key ignores width.\n\nconst cache = new Map();");
  expect(findMatches(rows, "   ")).toEqual([]);
});

test("sub-agent Find indexes identity, never changing progress", () => {
  const agent = { id: "worker-42", agent: "Cache reviewer", description: "Repair projection invalidation", task: "Inspect notification updates", kind: "sub" as const, created_at: 1, status: "running", state: "running" as const, last_intent: "Transient intent", current_tool: "Transient tool" };
  const work = deriveHistoricalProjection({ rows: [], tools: new Map(), results: new Map() }, [], {}, false, [agent], null, []);
  let step = work.next(); while (!step.done) step = work.next();
  const rows = applyProjectedLive(step.value, [], []);
  expect(findMatches(rows, "reviewer")).toEqual([{ id: "subagent:worker-42", count: 1 }]);
  expect(findMatches(rows, "worker-42")).toEqual([{ id: "subagent:worker-42", count: 1 }]);
  expect(findMatches(rows, "invalidation")).toEqual([{ id: "subagent:worker-42", count: 1 }]);
  expect(findMatches(rows, "notification")).toEqual([{ id: "subagent:worker-42", count: 1 }]);
  expect(findMatches(rows, "Transient")).toEqual([]);
  expect(rowText(rows[0]!)).toBe("Cache reviewer\nRepair projection invalidation\nInspect notification updates\nworker-42");
});

test("find reads an edit by its row's label, not its intent or patch", () => {
  const args = {input:'[src/cache.ts#AB12]\nPUT 1.=1:\n+const uniquePreviewValue = 3;'};
  const block = {type:'tool_call' as const,call_id:'edit',name:'edit',arguments:args,intent:'Updating cache',result:null};
  const live = groupCommunicationRows(conversationRows([assistant('edit-message',[block])],[{call_id:'edit',name:'edit',arguments:args,intent:null,output:''}]));
  expect(live.map(rowText)).toEqual(["Changed 1 file"]);
  expect(findMatches(live,'uniquePreviewValue')).toEqual([]);
  expect(findMatches(live,'Updating cache')).toEqual([]);
  const done = (calls: typeof block[]) => groupCommunicationRows(conversationRows([assistant('edits', calls.map(call => ({ ...call, result: { text: 'Applied', is_error: false } })))])).map(rowText);
  // A lone edit reads as T3's summary; several as one.
  expect(done([block])).toEqual(["Changed 1 file"]);
  expect(done([block, { ...block, call_id: 'edit-2', arguments: { input: '[src/other.ts#AB12]\nPUT 1.=1:\n+x' } }])).toEqual(["Changed 2 files"]);
});

test("a work log's entries read as one summary, in T3's priority, wherever an action repeats (#314)", () => {
  const edit = (id: string, intent: string) => ({ type: "tool_call" as const, call_id: id, name: "edit", arguments: { input: `[${id}.ts#AB12]\nPUT 1.=1:\n+x` }, intent, result: { text: "Applied", is_error: false } });
  const read = { type: "tool_call" as const, call_id: "read", name: "read", arguments: { path: "a.ts" }, intent: "Reading the parser", result: { text: "x", is_error: false } };
  const rows = groupCommunicationRows(conversationRows([assistant("work", [edit("first", "First edit"), read, { type: "thinking", text: "Middle thought" }, edit("second", "Second edit")])]));
  expect(rows).toHaveLength(1);
  expect(rowText(rows[0]!)).toBe("Changed 2 files and read 1 file");
  expect(findMatches(rows, "First edit")).toEqual([]);
});

test("find and copy omit attempt diagnostics but retain partial prose and final failure", () => {
  const history = { ...item("failure-history", { kind: "assistant", blocks: [{ type: "text", text: "Partial reply before disconnect" }], model: null, aborted: false, error: "Temporary overload" }), turn_id: "failure-turn" };
  const end = { ...item("failure-end", { kind: "turn_ended", end: "failed", error: "Provider connection lost", retryable: true }), turn_id: "failure-turn" };
  for (const records of [[history, end], [end, history], [history], [end]]) {
    const derived = groupCommunicationRows(conversationRows(records));
    expect(findMatches(derived, "Temporary overload")).toEqual([]);
    expect(derived.map(rowText).join("\n")).not.toContain("Temporary overload");
    expect(findMatches(derived, "Provider connection lost").reduce((sum, match) => sum + match.count, 0)).toBe(records.includes(end) ? 1 : 0);
    expect(findMatches(derived, "Partial reply before disconnect")).toHaveLength(records.includes(history) ? 1 : 0);
    expect(groupCommunicationRows(conversationRows(JSON.parse(JSON.stringify(records)) as TimelineItem[])).map(rowText)).toEqual(derived.map(rowText));
  }
});

test("find keeps terminal failures across distinct turns and bindings visible", () => {
  const end = { ...item("first-end", { kind: "turn_ended", end: "failed", error: "Provider connection lost", retryable: true }), turn_id: "first-turn" };
  const records = [end, { ...end, id: "second-end", turn_id: "second-turn" }, { ...end, id: "other-binding-end", binding_id: "other-binding" }];
  const derived = groupCommunicationRows(conversationRows(records));
  expect(findMatches(derived, "Provider connection lost").map(match => match.count)).toEqual([1, 1, 1]);
  expect(derived.map(rowText).join("\n").split("Provider connection lost")).toHaveLength(4);
});

test("unmeasured activity rows use compact headers and the same gaps as mounted content", () => {
  const activity = rows.find(row => row.kind === "activity")!;
  const prompt = rows[0]!;
  expect(estimateRowHeight(activity, 760)).toBe(28); // One closed group: a 24px row, 4px padding.
  expect(rowGap(activity)).toBe(8);
  expect(rowGap(prompt)).toBe(20);
  expect(rowGap({ kind: "subagents", id: "agents", agents: [], createdMs: 0 })).toBe(12);
  expect(rowGap({ kind: "exchange", id: "exchange", messages: [], participants: ["a", "b"] })).toBe(8);
  const layout = new RowLayout();
  const mixed = [activity, prompt];
  const estimate = (index: number) => estimateRowHeight(mixed[index]!, 760) + rowGap(mixed[index]!);
  layout.setRows(mixed.map(row => row.id), estimate);
  expect(layout.offset(1)).toBe(36);
  expect(layout.total - layout.offset(1)).toBe(estimate(1));
  layout.resetWidth(new Set(), estimate, undefined, 140);
  layout.estimateRanges([{ start: 0, end: 1 }], estimate);
  expect(layout.offset(1)).toBe(36);
});

test("a long work log becomes consecutive bounded rows that read as one log (#326)", () => {
  const log = (count: number) => conversationRows([
    item("p", { kind: "prompt", text: "Integrate", delivery: "prompt", state: "sent" }),
    ...Array.from({ length: count }, (_, index) => assistant(`a${index}`, [{ type: "tool_call", call_id: `c${index}`, name: "read", arguments: { path: `f${index}` }, result: { is_error: false, text: "ok" } }])),
  ]) as GroupedConversationRow[];
  const short = log(ACTIVITY_ROW_ENTRIES);
  expect(boundActivityRows(short)).toBe(short);
  const long = log(60);
  const [prompt, activity] = long as [GroupedConversationRow, Extract<GroupedConversationRow, { kind: "activity" }>];
  const bounded = boundActivityRows(long);
  expect(bounded[0]).toBe(prompt);
  const chunks = bounded.slice(1) as Extract<GroupedConversationRow, { kind: "activity" }>[];
  expect(chunks.map(row => [row.kind, row.entries.length])).toEqual([["activity", 24], ["activity", 24], ["activity", 12]]);
  // The first row keeps the log's id; the others are named by their first entry.
  expect(chunks.map(row => row.id)).toEqual([activity.id, `activity:${activity.entries[24]!.id}`, `activity:${activity.entries[48]!.id}`]);
  expect(chunks.flatMap(row => row.entries)).toEqual(activity.entries);
  // Each row knows its place in the one logical log, for the accessible list.
  expect(chunks.map(row => row.log)).toEqual([0, 24, 48].map(start => ({ id: activity.id, start, size: 60 })));
  // Each bounded row of a log reads as its own group; `mergeWorkLogs` reads the log as one.
  expect(chunks.map(row => rowText(row))).toEqual(["Read 24 files", "Read 24 files", "Read 12 files"]);
  // Continued rows sit together; the log's end keeps the activity gap.
  expect(chunks.map((row, index) => rowGap(row, bounded[index + 2]))).toEqual([0, 0, 8]);
  expect(rowGap(chunks[2]!, prompt)).toBe(8);
  // Two separate logs never close their gap.
  expect(rowGap(activity, activity)).toBe(8);
  // The same log bounded again keeps its rows.
  expect(boundActivityRows(log(60)).slice(1)).toEqual(chunks);
  expect(boundActivityRows([{ ...activity, entries: [...activity.entries] }])).toEqual(chunks);
  expect(boundActivityRows([{ ...activity, entries: [...activity.entries] }]).every((row, index) => row === chunks[index])).toBe(true);
});

test("a long log's bounded rows merge back into one row, so a collapsed group is one row whatever its size (spec 3.4)", () => {
  const log = (count: number) => groupCommunicationRows(conversationRows([
    item("p", { kind: "prompt", text: "Integrate", delivery: "prompt", state: "sent" }),
    ...Array.from({ length: count }, (_, index) => assistant(`a${index}`, [{ type: "tool_call", call_id: `c${index}`, name: index % 2 ? "bash" : "read", arguments: index % 2 ? { command: "ls" } : { path: `f${index}` }, result: { is_error: false, text: "ok" } }])),
    item("answer", { kind: "assistant", blocks: [{ type: "text", text: "Done." }], aborted: false, model: null, error: null }),
  ]));
  const logical = log(60);
  const activity = logical[1] as Extract<GroupedConversationRow, { kind: "activity" }>;
  const bounded = boundActivityRows(logical);
  expect(bounded).toHaveLength(5);
  const merged = mergeWorkLogs(bounded);
  expect(merged.map(row => row.id)).toEqual(["p", activity.id, "answer:0:0"]);
  // One row for the log, holding the bounded rows' entries as its parts: nothing is flattened.
  const boundedParts = bounded.slice(1, 4).flatMap(row => row.kind === "activity" ? [row.entries] : []);
  expect(merged[1]).toEqual({ id: activity.id, kind: "worklog", parts: boundedParts });
  expect(merged[1]!.kind === "worklog" && merged[1]!.parts.every((part, index) => part === boundedParts[index])).toBe(true);
  expect(merged[0] === bounded[0] && merged[2] === bounded[4]).toBe(true);
  // Unchanged parts give the same merged row; a short log is one part.
  expect(mergeWorkLogs(boundActivityRows(logical))[1]).toBe(merged[1]);
  const short = log(3);
  expect(mergeWorkLogs(short)[1]).toEqual({ id: short[1]!.id, kind: "worklog", parts: short[1]!.kind === "activity" ? [short[1]!.entries] : [] });
  expect(mergeWorkLogs(short)[1]).toBe(mergeWorkLogs(short)[1]);
  // Copy and estimates read the collapsed group: one summary line, one row high. Find also
  // reaches each entry's row label, naming the entry inside the merged row.
  expect(rowText(merged[1]!)).toBe("Read 30 files and ran 30 commands");
  expect(estimateRowHeight(merged[1]!, 760)).toBe(estimateRowHeight({ ...activity, entries: activity.entries.slice(0, 1) }, 760));
  expect(findMatches(merged, "ran 30 commands")).toEqual([{ id: activity.id, count: 1 }]);
  const hits = findMatches(merged, "f12");
  expect(hits.length).toBeGreaterThan(0);
  expect(hits.every(hit => hit.id === activity.id && !!hit.entry && activity.entries.some(entry => entry.id === hit.entry))).toBe(true);
  // The group keeps the parts for windowing its open list.
  expect(merged[1]!.kind === "worklog" && workLog(merged[1]!)[0]).toMatchObject({ kind: "group", parts: merged[1]!.kind === "worklog" ? merged[1]!.parts : [] });
});

test("live updates to a 10,000-entry log read only its changing part through merge, summary, find and the live row (#326)", () => {
  const visits: number[] = [];
  for (const length of [400, 10000]) {
    const make = (id: string, body: ConversationItem["body"], created_ms: number): ConversationItem => ({ id, body, created_ms, binding_id: "binding", entry_id: id, turn_id: "turn", on_path: true });
    const items = [make("prompt", { kind: "prompt", text: "Integrate", delivery: "prompt", images: [], state: "sent", error: null }, 1)];
    for (let index = 0; index < length; index++) {
      const last = index === length - 1;
      // The running last call is a command, so the live row reads "Running bun".
      const name = last || index % 6 === 0 ? "bash" : index % 3 ? "read" : "edit";
      items.push(make(`work:${index}`, { kind: "assistant", blocks: [{ type: "thinking", text: `Step ${index}.` }, { type: "tool_call", call_id: `call:${index}`, name, arguments: name === "bash" ? { command: "bun test" } : name === "read" ? { path: `f${index}` } : { path: `e${index % 50}` }, result: last ? null : { text: "ok", is_error: false } }], model: null, error: null, aborted: false }, index + 2));
    }
    const work = deriveDurableConversation(items);
    let durable = work.next(); while (!durable.done) durable = work.next();
    const projection = deriveHistoricalProjection(durable.value, items, {}, false, [], null, []);
    let plan = projection.next(); while (!plan.done) plan = projection.next();
    // Every entry read after the projection is counted, through one stable proxy per entries array.
    let count = 0;
    const proxies = new WeakMap<ActivityEntry[], ActivityEntry[]>();
    const counted = (entries: ActivityEntry[]) => {
      let proxy = proxies.get(entries);
      if (!proxy) proxies.set(entries, proxy = new Proxy(entries, { get(target, key, receiver) { if (typeof key === "string" && /^\d+$/.test(key)) count++; return Reflect.get(target, key, receiver); } }));
      return proxy;
    };
    let previous: TimelineRow[] = [];
    for (const output of ["a", "ab", "abc", "abcd"]) {
      const tools = [{ call_id: `call:${length - 1}`, name: "bash", arguments: { command: "bun test" }, output }];
      const drafts = [{ messageId: "draft", role: "assistant" as const, ended: false, blocks: [{ kind: "thinking" as const, text: `Reading ${output}` }] }];
      const raw = applyProjectedLive(plan.value, tools, drafts);
      // The same log read whole, as a reference for the merged summary.
      const expected = summarizeWorkGroup(raw.flatMap(row => row.kind === "activity" ? row.entries : [])).summary;
      const projected = raw.map(row => row.kind === "activity" ? { ...row, entries: counted(row.entries) } : row);
      count = 0;
      const rows = mergeWorkLogs(projected);
      for (const row of rows) { rowText(row); estimateRowHeight(row, 760); }
      const live = liveActivity(rows, { running: true, startedMs: null });
      expect(live).toMatchObject({ label: "Running bun", thought: "Reading " + output, fallback: null });
      const log = rows.find(row => row.kind === "worklog")!;
      expect(rowText(log)).toBe(expected);
      expect(expected).toMatch(/^Ran \d+ commands, changed \d+ files, and performed \d+ other actions$/);
      // Past the first update only the log's changing part is read, and its unchanged parts are kept, not copied.
      if (previous.length) {
        visits.push(count);
        const before = previous.find(row => row.kind === "worklog")!;
        if (log.kind === "worklog" && before.kind === "worklog") expect(log.parts.slice(0, -1).every((part, index) => part === before.parts[index])).toBe(true);
      }
      previous = rows;
    }
  }
  expect(Math.max(...visits)).toBeLessThanOrEqual(2 * ACTIVITY_ROW_ENTRIES);
  expect(visits.slice(3)).toEqual(visits.slice(0, 3));
});

test("find and copy read a work group as its summary and a single row as its label", () => {
  const rows = groupCommunicationRows(conversationRows([
    assistant("work", [
      { type: "tool_call", call_id: "r1", name: "read", arguments: { path: "a.ts" }, result: { text: "x", is_error: false } },
      { type: "thinking", text: "Middle thought" },
      { type: "tool_call", call_id: "b1", name: "bash", arguments: { command: "bun test" }, intent: "Running the tests", result: { text: "fail", is_error: true } },
    ]),
    item("t", { kind: "prompt", text: "Next", delivery: "prompt", state: "sent" }),
    assistant("one", [{ type: "tool_call", call_id: "b2", name: "bash", arguments: { command: "bun test" }, intent: "Reproducing the flake", result: { text: "ok", is_error: false } }]),
  ]));
  expect(rows.map(rowText)).toEqual(["Read 1 file and ran 1 command", "Next", "bun test"]);
});
