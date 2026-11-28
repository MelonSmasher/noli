import { expect, test } from "bun:test";
import { childTimeline, readChildHistory } from "./child-conversation";
import type { AgentOutput } from "@melonsmasher/noli-contracts";
import { conversationRows } from "@melonsmasher/noli-presentation/timeline";

test("child history automatically reads every page and joins split messages chronologically", async () => {
  const pages: AgentOutput[] = [
    { agent_id: "child", text: "last", next_offset: 2, spans: [{ id: "reply", role: "assistant", tool: null, created_ms: 2, start: 0, end: 4 }] },
    { agent_id: "child", text: "first", next_offset: 0, spans: [{ id: "reply", role: "assistant", tool: null, created_ms: 2, start: 0, end: 5 }] },
    { agent_id: "child", text: "Assignment", next_offset: null, spans: [{ id: "brief", role: "user", tool: null, created_ms: 1, start: 0, end: 10 }] },
  ];
  const offsets: (number | undefined)[] = [];
  const loaded = await readChildHistory("child", async offset => { offsets.push(offset); return pages[offsets.length - 1]!; }, () => true);
  expect(offsets).toEqual([undefined, 2, 0]);
  expect(childTimeline(loaded!, "child").map(item => item.body)).toEqual([
    { kind: "user_message", text: "Assignment" },
    { kind: "assistant", blocks: [{ type: "text", text: "first\nlast" }], model: null, error: null, aborted: false },
  ]);
});

test("child history cancels stale reads and rejects repeating cursors instead of partial success", async () => {
  let current = true;
  const page: AgentOutput = { agent_id: "child", text: "", spans: [], next_offset: 10 };
  expect(await readChildHistory("child", async () => { current = false; return page; }, () => current)).toBeNull();
  await expect(readChildHistory("child", async () => page, () => true)).rejects.toThrow("pagination did not advance");
});

type HistoryLine = { text: string; record: number };

function historyLines(count: number, start = 0, random = () => 0.5, blankLines = false): HistoryLine[] {
  return Array.from({ length: count }, (_, offset) => {
    const index = start + offset;
    return { text: blankLines && index % 37 === 0 ? "" : `${index}: ${"α😀".repeat(1 + Math.floor(random() * 8))}${index % 11 === 0 ? "\r" : ""}`, record: Math.floor(index / 317) };
  });
}

/** Independent fake of the bridge: exclusive line cursors and clipped UTF-16 spans. */
function childBridge(lines: readonly HistoryLine[]) {
  const parts: { id: string; role: string; tool?: string; text: string }[] = [];
  for (const line of lines) {
    const id = `record:${line.record}`;
    const last = parts.at(-1);
    if (last?.id === id) last.text += `\n${line.text}`;
    else parts.push({ id, role: ["user", "assistant", "toolCall", "toolResult", "thinking"][line.record % 5]!,
      ...(line.record % 5 === 2 || line.record % 5 === 3 ? { tool: "read" } : {}), text: line.text });
  }
  const whole = page(parts);
  const offsets: (number | undefined)[] = [];
  const starts = [0];
  for (const line of lines) starts.push(starts.at(-1)! + line.text.length + 1);
  const encoder = new TextEncoder();
  return { offsets, fetch: async (offset?: number): Promise<AgentOutput> => {
    offsets.push(offset);
    const end = Math.min(offset ?? lines.length, lines.length);
    let begin = Math.max(0, end - 200);
    let text = lines.slice(begin, end).map(line => line.text).join("\n");
    while (encoder.encode(text).length > 64 * 1024) {
      begin++;
      text = lines.slice(begin, end).map(line => line.text).join("\n");
    }
    const first = starts[begin]!;
    const last = first + text.length;
    return { agent_id: "child", text, next_offset: begin || null, spans: whole.spans
      .filter(span => span.end > first && span.start < last)
      .map(span => ({ ...span, start: Math.max(span.start, first) - first, end: Math.min(span.end, last) - first })) };
  } };
}

/** Join only record fragments at page boundaries, retaining the complete text and offsets. */
function flattenedHistory(pages: readonly AgentOutput[], canonicalizeBlankBoundaries = false) {
  const spans: AgentOutput["spans"] = [];
  let base = 0;
  let continues = false;
  let lines = 0;
  for (const [pageIndex, output] of pages.entries()) {
    expect(output.next_offset ?? 0).toBe(lines);
    expect(output.text.split("\n").length).toBeLessThanOrEqual(200);
    expect(new TextEncoder().encode(output.text).length).toBeLessThanOrEqual(64 * 1024);
    for (const [index, span] of output.spans.entries()) {
      expect(span.start).toBeGreaterThanOrEqual(0);
      expect(span.end).toBeLessThanOrEqual(output.text.length);
      expect(span.end).toBeGreaterThanOrEqual(span.start);
      const shifted = { ...span, start: base + span.start, end: base + span.end };
      const last = spans.at(-1);
      if (last && last.id === span.id && last.role === span.role && last.tool === span.tool && last.created_ms === span.created_ms
        && (last.end === shifted.start || (pageIndex > 0 && index === 0 && continues && span.start === 0))) last.end = shifted.end;
      else spans.push(shifted);
    }
    if (output.text.length) continues = spans.at(-1)?.end === base + output.text.length;
    base += output.text.length + 1;
    lines += output.text.split("\n").length;
  }
  const text = pages.map(output => output.text).join("\n");
  if (!canonicalizeBlankBoundaries) return { text, spans };
  // crates/noli-core/src/child_history.rs::paginate drops zero-width spans on
  // blank-only pages. A one-line append can move such a page boundary, changing
  // only which surrounding span covers its newline. Keep full text exact and
  // normalize just newline coverage, never nonempty content or role metadata.
  const logical: AgentOutput["spans"] = [];
  for (const span of spans) {
    let { start, end } = span;
    while (start < end && text[start] === "\n") start++;
    while (end > start && text[end - 1] === "\n") end--;
    if (start === end) continue;
    const last = logical.at(-1);
    if (last && last.id === span.id && last.role === span.role && last.tool === span.tool && last.created_ms === span.created_ms
      && start >= last.end && /^\n*$/.test(text.slice(last.end, start))) last.end = end;
    else logical.push({ ...span, start, end });
  }
  return { text, spans: logical };
}

test("incremental child history matches randomized full reads with bounded page fetches", async () => {
  let seed = 0x51c0ffee;
  const random = () => ((seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 0x100000000);
  for (let trial = 0; trial < 80; trial++) {
    const count = 401 + Math.floor(random() * 2000);
    const blankLines = trial % 3 === 0;
    const lines = historyLines(count, 0, random, blankLines);
    const original = childBridge(lines);
    const known = (await readChildHistory("child", original.fetch, () => true))!;
    const saved = structuredClone(known);
    const growth = trial % 2 ? 1 + Math.floor(random() * 199) : Math.floor(random() * 1000);
    lines.push(...historyLines(growth, count, random, blankLines));
    const incremental = childBridge(lines), full = childBridge(lines);
    const actual = (await readChildHistory("child", incremental.fetch, () => true, known))!;
    const expected = (await readChildHistory("child", full.fetch, () => true))!;
    expect(flattenedHistory(actual, blankLines)).toEqual(flattenedHistory(expected, blankLines));
    expect(known).toEqual(saved);
    expect(incremental.offsets[0]).toBeUndefined();
    if (growth < 200) {
      expect(incremental.offsets).toEqual([undefined]);
      expect(incremental.offsets.length).toBeLessThan(full.offsets.length);
    } else expect(incremental.offsets).toEqual(full.offsets);
    const unchanged = childBridge(lines);
    expect(flattenedHistory((await readChildHistory("child", unchanged.fetch, () => true, actual))!, blankLines)).toEqual(flattenedHistory(expected, blankLines));
    expect(unchanged.offsets).toEqual([undefined]);
  }
});

test("incremental child history covers no growth, page boundaries, and one-page known chains", async () => {
  for (const [count, growth] of [[500, 0], [599, 2], [600, 200], [600, 401], [100, 150], [100, 50], [0, 0], [0, 250]]) {
    const lines = historyLines(count!);
    const before = childBridge(lines);
    const known = (await readChildHistory("child", before.fetch, () => true))!;
    lines.push(...historyLines(growth!, count!));
    const incremental = childBridge(lines), full = childBridge(lines);
    const actual = (await readChildHistory("child", incremental.fetch, () => true, known))!;
    const expected = (await readChildHistory("child", full.fetch, () => true))!;
    expect(flattenedHistory(actual)).toEqual(flattenedHistory(expected));
    if (growth === 0 || count! + growth! <= 200) expect(incremental.offsets).toEqual([undefined]);
    const emptyKnown = childBridge(lines);
    expect(await readChildHistory("child", emptyKnown.fetch, () => true, [])).toEqual(expected);
    expect(emptyKnown.offsets).toEqual(full.offsets);
  }
});

test("incremental child history compacts repeated one-line appends without scanning old payloads", async () => {
  const lines = historyLines(820, 0, () => 0.5, true);
  let known = (await readChildHistory("child", childBridge(lines).fetch, () => true))!;
  const untouched = known[0]!;
  const text = untouched.text;
  let oldTextReads = 0;
  Object.defineProperty(untouched, "text", { get: () => { oldTextReads++; return text; } });
  for (let append = 0; append < 500; append++) {
    lines.push(...historyLines(1, lines.length, () => 0.5, true));
    const incremental = childBridge(lines);
    known = (await readChildHistory("child", incremental.fetch, () => true, known))!;
    expect(incremental.offsets).toEqual([undefined]);
    expect(known.length).toBeLessThanOrEqual(Math.ceil(lines.length / 200) + 1);
    expect(known[0]).toBe(untouched);
    expect(oldTextReads).toBe(0);
  }
  const full = (await readChildHistory("child", childBridge(lines).fetch, () => true))!;
  expect(flattenedHistory(known, true)).toEqual(flattenedHistory(full, true));
  expect(oldTextReads).toBeGreaterThan(0); // Positive control: full flattening reads the instrumented payload.
});

test("incremental child history keeps repacked Unicode pages within the byte bound", async () => {
  const lines = historyLines(800).map(line => ({ ...line, text: "😀".repeat(120) }));
  let known = (await readChildHistory("child", childBridge(lines).fetch, () => true))!;
  for (let append = 0; append < 12; append++) {
    lines.push({ text: "😀".repeat(120), record: Math.floor(lines.length / 317) });
    known = (await readChildHistory("child", childBridge(lines).fetch, () => true, known))!;
    expect(flattenedHistory(known)).toEqual(flattenedHistory((await readChildHistory("child", childBridge(lines).fetch, () => true))!));
  }
});

test("incremental child history repairs rewinds past the newest page", async () => {
  const lines = Array.from({ length: 400 }, (_, record) => ({ record, text: `old ${record}` }));
  const known = (await readChildHistory("child", childBridge(lines).fetch, () => true))!;
  for (let index = 150; index < lines.length; index++) lines[index] = { record: index, text: `new ${index}` };
  const bridge = childBridge(lines);
  const actual = (await readChildHistory("child", bridge.fetch, () => true, known))!;
  const full = (await readChildHistory("child", childBridge(lines).fetch, () => true))!;
  expect(flattenedHistory(actual)).toEqual(flattenedHistory(full));
  expect(actual.map(output => output.text).join("\n").split("\n").slice(150, 153)).toEqual(["new 150", "new 151", "new 152"]);
  expect(bridge.offsets).toEqual([undefined, 200]);
});

test("incremental child history matches randomized full reads after overlap rewrites and truncation", async () => {
  let seed = 0x7e71a5e;
  const random = () => ((seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 0x100000000);
  for (let trial = 0; trial < 36; trial++) {
    const count = 450 + Math.floor(random() * 350);
    const lines = historyLines(count, 0, random).map((line, index) => trial % 2 && index % 93 === 0
      ? { ...line, text: `${index}: ${"😀".repeat(16300)}` } : line);
    const known = (await readChildHistory("child", childBridge(lines).fetch, () => true))!;
    const saved = structuredClone(known);
    const overlap = known.at(-1)!.next_offset!;
    if (trial % 3 === 0) {
      const rewind = count - 201 - Math.floor(random() * 150);
      for (let index = rewind; index < lines.length; index++) lines[index] = { ...lines[index]!, text: `rewritten ${lines[index]!.text}` };
    } else if (trial % 3 === 1) {
      lines.length = 201 + Math.floor(random() * (count - 300));
    } else {
      // Replace middle content reaching the overlap, leaving the newest tail intact.
      const end = Math.min(count, overlap + 1 + Math.floor(random() * 10));
      for (let index = Math.max(0, overlap - 50); index < end; index++) lines[index] = { ...lines[index]!, text: `replacement ${lines[index]!.text}` };
    }
    const bridge = childBridge(lines), fullBridge = childBridge(lines);
    const actual = (await readChildHistory("child", bridge.fetch, () => true, known))!;
    const full = (await readChildHistory("child", fullBridge.fetch, () => true))!;
    expect(flattenedHistory(actual)).toEqual(flattenedHistory(full));
    expect(bridge.offsets).toEqual(fullBridge.offsets);
    expect(known).toEqual(saved);
  }
});

test("incremental child history validates typed span identities even when overlap text is unchanged", async () => {
  const lines = historyLines(600);
  const known = (await readChildHistory("child", childBridge(lines).fetch, () => true))!;
  for (const changed of [{ id: "replacement" }, { role: "thinking" }, { tool: "write" }, { created_ms: 123 }]) {
    const bridge = childBridge(lines);
    const fetch = async (offset?: number) => {
      const output = await bridge.fetch(offset);
      return { ...output, spans: output.spans.map(span => ({ ...span, ...changed })) };
    };
    const actual = (await readChildHistory("child", fetch, () => true, known))!;
    expect(bridge.offsets).toEqual([undefined, 400, 200]);
    const full = (await readChildHistory("child", fetch, () => true))!;
    expect(flattenedHistory(actual)).toEqual(flattenedHistory(full));
  }
});

test("incremental child history fully reads a byte-limited newest page with no known overlap", async () => {
  const lines = historyLines(400);
  const known = (await readChildHistory("child", childBridge(lines).fetch, () => true))!;
  lines.push({ record: 2, text: "x".repeat(65530) });
  const bridge = childBridge(lines), fullBridge = childBridge(lines);
  const actual = (await readChildHistory("child", bridge.fetch, () => true, known))!;
  const full = (await readChildHistory("child", fullBridge.fetch, () => true))!;
  expect(flattenedHistory(actual)).toEqual(flattenedHistory(full));
  expect(bridge.offsets).toEqual([undefined, 400, 200]);
  expect(bridge.offsets).toEqual(fullBridge.offsets);
});

test("verified unchanged child history still fetches exactly one page", async () => {
  const lines = historyLines(600);
  const before = (await readChildHistory("child", childBridge(lines).fetch, () => true))!;
  lines.push(...historyLines(1, lines.length));
  const known = (await readChildHistory("child", childBridge(lines).fetch, () => true, before))!;
  const bridge = childBridge(lines);
  const actual = (await readChildHistory("child", bridge.fetch, () => true, known))!;
  expect(flattenedHistory(actual)).toEqual(flattenedHistory(known));
  expect(bridge.offsets).toEqual([undefined]);
});

test("incremental child history cancels mid-walk and retains identity and cursor guards", async () => {
  const lines = historyLines(500);
  const known = (await readChildHistory("child", childBridge(lines).fetch, () => true))!;
  lines.push(...historyLines(800, lines.length));
  const bridge = childBridge(lines);
  let current = true;
  expect(await readChildHistory("child", async offset => {
    const output = await bridge.fetch(offset);
    if (bridge.offsets.length === 2) current = false;
    return output;
  }, () => current, known)).toBeNull();
  expect(bridge.offsets).toEqual([undefined, 1100]);
  const cancelled = childBridge(lines);
  expect(await readChildHistory("child", cancelled.fetch, () => false, known)).toBeNull();
  expect(cancelled.offsets).toHaveLength(0);
  await expect(readChildHistory("child", async () => ({ ...page([]), agent_id: "other" }), () => true, known)).rejects.toThrow("Structured child output is unavailable");
  await expect(readChildHistory("child", async () => ({ ...page([]), spans: null } as unknown as AgentOutput), () => true, known)).rejects.toThrow("Structured child output is unavailable");
  await expect(readChildHistory("child", async () => page([], 900), () => true, known)).rejects.toThrow("pagination did not advance");
});

test("native role boundaries survive Markdown headings, Unicode, and page fragments", () => {
  // Public bridge output, not the external plugin's implementation. Offsets are
  // UTF-16 code units, so the emoji occupies two positions in its page.
  const pages: AgentOutput[] = [
    { agent_id: "child", next_offset: null, text: "Read this 👻\n## assistant", spans: [
      { id: "0", role: "user", tool: null, created_ms: 123, start: 0, end: 25 },
    ] },
    { agent_id: "child", next_offset: 2, text: "Not a reply\nFirst", spans: [
      { id: "0", role: "user", tool: null, created_ms: 123, start: 0, end: 11 },
      { id: "1:0", role: "assistant", tool: null, created_ms: 0, start: 12, end: 17 },
    ] },
    { agent_id: "child", next_offset: 4, text: "second\nthird", spans: [
      { id: "1:0", role: "assistant", tool: null, created_ms: 0, start: 0, end: 12 },
    ] },
    { agent_id: "child", next_offset: 6, text: '{"path":"README.md"}\n# Documentation', spans: [
      { id: "1:1", role: "toolCall", tool: "read", created_ms: 0, start: 0, end: 20 },
      { id: "2", role: "toolResult", tool: "read", created_ms: 0, start: 21, end: 36 },
    ] },
  ];
  const items = childTimeline(pages, "child");
  expect(items.map(item => item.body)).toEqual([
    { kind: "user_message", text: "Read this 👻\n## assistant\nNot a reply" },
    { kind: "assistant", blocks: [{ type: "text", text: "First\nsecond\nthird" }], model: null, error: null, aborted: false },
    { kind: "assistant", blocks: [{ type: "tool_call", name: "read", call_id: "1:1", arguments: { path: "README.md" }, result: null }], model: null, error: null, aborted: false },
    { kind: "tool_result", tool: "read", call_id: "1:1", text: "# Documentation", is_error: false },
  ]);
  expect(items[0]?.created_ms).toBe(123);
});

test("published assistant tool spans stay separate from reply text with the same native ID", () => {
  const text = 'Checking\nread({"path":"README.md"})\nDone';
  const pages: AgentOutput[] = [{ agent_id: "child", next_offset: null, text, spans: [
    { id: "native", role: "assistant", tool: null, created_ms: 1, start: 0, end: 8 },
    { id: "native", role: "assistant", tool: "read", created_ms: 1, start: 9, end: 35 },
    { id: "reply", role: "assistant", tool: null, created_ms: 2, start: 36, end: 40 },
  ] }];
  expect(childTimeline(pages, "child").map(item => item.body)).toEqual([
    { kind: "assistant", blocks: [{ type: "text", text: "Checking" }], model: null, error: null, aborted: false },
    { kind: "assistant", blocks: [{ type: "tool_call", name: "read", call_id: "native", arguments: { path: "README.md" }, result: null }], model: null, error: null, aborted: false },
    { kind: "assistant", blocks: [{ type: "text", text: "Done" }], model: null, error: null, aborted: false },
  ]);
});

function page(parts: { id: string; role: string; tool?: string; text: string }[], next_offset: number | null = null): AgentOutput {
  let start = 0;
  const spans = parts.map(part => {
    const span = { id: part.id, role: part.role, tool: part.tool ?? null, created_ms: 1, start, end: start + part.text.length };
    start = span.end + 1;
    return span;
  });
  return { agent_id: "child", next_offset, text: parts.map(part => part.text).join("\n"), spans };
}

test("released bridge calls and result spans produce one delivered parent message", () => {
  const items = childTimeline([page([
    { id: "native", role: "assistant", tool: "write", text: 'write({"path":"agent://Main","content":"**Remaining native work**"})' },
    { id: "result", role: "toolResult", tool: "write", text: "Delivered to Main." },
  ])], "child", { agentId: "Child", parentId: "Main" });
  const rows = conversationRows(items);
  expect(rows).toHaveLength(1);
  expect(rows[0]).toMatchObject({ kind: "message", annotation: { label: "Message to parent · Main", receipt: "delivered" }, item: { body: { blocks: [{ type: "text", text: "**Remaining native work**" }] } } });
  expect(items[1]?.body).toMatchObject({ call_id: "native" });
});

test("native failed receipt is retained without duplicate call/result cards", () => {
  const rows = conversationRows(childTimeline([page([
    { id: "call", role: "assistant", tool: "write", text: 'write({"path":"agent://Main","content":"Report"})' },
    { id: "result", role: "toolResult", tool: "write", text: "Failed: Main is not running." },
  ])], "child"));
  expect(rows).toHaveLength(1);
  expect(rows[0]).toMatchObject({ annotation: { receipt: "failed", detail: "Failed: Main is not running." } });
});

test("clipped communication arguments stay tools, including native line clipping", () => {
  for (const text of ['write({"path":"agent://Main","content":"Partial', 'write({"path":"agent://Main","content":"Partial[… line truncated …]', '"content":"only the later page"})']) {
    const rows = conversationRows(childTimeline([page([{ id: "call", role: "assistant", tool: "write", text }])], "child"));
    expect(rows[0]?.kind).toBe("activity");
    expect(rows[0]?.kind === "activity" && rows[0].entries[0]).toMatchObject({ kind: "tool", block: { arguments: { "Partial arguments": text } } });
  }
});

test("page fragments reconstruct valid calls but shared native IDs have unique row and call keys", () => {
  const first = page([{ id: "shared", role: "assistant", tool: "write", text: 'write({"path":"agent://Main",' }], 10);
  const second = page([
    { id: "shared", role: "assistant", tool: "write", text: '"content":"First"})' },
    { id: "shared", role: "toolResult", tool: "write", text: "Delivered to Main." },
    { id: "shared", role: "assistant", tool: "write", text: 'write({"path":"agent://Reviewer","content":"Second"})' },
    { id: "shared", role: "toolResult", tool: "write", text: "Delivered to Reviewer." },
    { id: "shared", role: "assistant", text: "Done" },
  ]);
  const items = childTimeline([first, second], "child", { parentId: "Main" });
  expect(new Set(items.map(item => item.id)).size).toBe(items.length);
  const rows = conversationRows(items);
  expect(rows).toHaveLength(3);
  expect(new Set(rows.map(row => row.id)).size).toBe(rows.length);
  expect(rows[0]).toMatchObject({ annotation: { label: "Message to parent · Main", receipt: "delivered" } });
  expect(rows[1]).toMatchObject({ annotation: { label: "Message to Reviewer", receipt: "delivered" } });
  expect(rows[2]).toMatchObject({ item: { body: { blocks: [{ type: "text", text: "Done" }] } } });
});

test("ambiguous parallel same-name calls retain unmatched result instead of false delivery", () => {
  const rows = conversationRows(childTimeline([page([
    { id: "a", role: "assistant", tool: "write", text: 'write({"path":"agent://Main","content":"First"})' },
    { id: "b", role: "assistant", tool: "write", text: 'write({"path":"agent://Main","content":"Second"})' },
    { id: "unknown", role: "toolResult", tool: "write", text: "Delivered to Main." },
  ])], "child"));
  expect(rows.map(row => row.kind)).toEqual(["message", "message", "activity"]);
  expect(rows[0]).toMatchObject({ annotation: { receipt: "unknown" } });
  expect(rows[1]).toMatchObject({ annotation: { receipt: "unknown" } });
});

test("parent, peers and known human messages retain distinct origins while hidden roles stay absent", () => {
  const parent = '[Wait interrupted by message]\n<irc from="parent" agent="Main">\n**Please investigate**\n</irc>';
  const items = childTimeline([page([
    { id: "task", role: "user", text: "Start" },
    { id: "parent", role: "user", text: parent },
    { id: "hidden", role: "system", text: "Must stay hidden" },
    { id: "you", role: "user", text: "Start" },
  ])], "child", { agentId: "Child", parentId: "Main", userMessages: [{ text: "Start", afterCreatedMs: 0, existingUserIds: ["task", "parent"] }] });
  expect(items).toHaveLength(3);
  const rows = conversationRows(items);
  expect(rows[0]).toMatchObject({ annotation: { kind: "origin", label: "Task / user message · origin unavailable" } });
  expect(rows[1]).toMatchObject({ annotation: { kind: "communication", label: "Message from parent · Main" }, item: { body: { kind: "assistant", blocks: [{ type: "text", text: "**Please investigate**" }] } } });
  expect(rows[2]).toMatchObject({ annotation: { kind: "origin", label: "You → Child" } });
});

test("child thoughts remain distinct from replies and preserve paged fragments", () => {
  const pages = [page([{ id: "thought", role: "thinking", text: "Consider 👻" }]), page([{ id: "thought", role: "thinking", text: "the boundary" }, { id: "reply", role: "assistant", text: "Answer" }])];
  const rows = conversationRows(childTimeline(pages, "child", { agentId: "Child" }));
  expect(rows[0]).toMatchObject({ kind: "activity", entries: [{ label: "Thinking", text: "Consider 👻\nthe boundary" }] });
  expect(rows[1]).toMatchObject({ kind: "message", item: { body: { blocks: [{ type: "text", text: "Answer" }] } } });
});

test("queued human submissions cannot relabel existing identical native history", () => {
  const context = { agentId: "Child", userMessages: [{ text: "Repeat", afterCreatedMs: 10, existingUserIds: ["old"] }] };
  const historical = page([{ id: "old", role: "user", text: "Repeat" }]);
  historical.spans[0]!.created_ms = 10;
  expect(conversationRows(childTimeline([historical], "child", context))[0]).toMatchObject({ annotation: { label: "Task / user message · origin unavailable" } });
  for (const [id, created_ms] of [["old", 11], ["new", 10], ["new", 0]] as const) {
    const candidate = page([{ id, role: "user", text: "Repeat" }]);
    candidate.spans[0]!.created_ms = created_ms;
    expect(conversationRows(childTimeline([candidate], "child", context))[0]).toMatchObject({ annotation: { label: "Task / user message · origin unavailable" } });
  }
  const consumed = page([{ id: "new", role: "user", text: "Repeat" }]);
  consumed.spans[0]!.created_ms = 11;
  const rows = conversationRows(childTimeline([historical, consumed], "child", context));
  expect(rows[0]).toMatchObject({ annotation: { label: "Task / user message · origin unavailable" } });
  expect(rows[1]).toMatchObject({ annotation: { label: "You → Child" } });
});

test("each direct submission labels at most one eligible native message", () => {
  const messages = page([{ id: "first", role: "user", text: "Repeat" }, { id: "second", role: "user", text: "Repeat" }]);
  messages.spans[0]!.created_ms = 11;
  messages.spans[1]!.created_ms = 12;
  const rows = conversationRows(childTimeline([messages], "child", { agentId: "Child", userMessages: [{ text: "Repeat", afterCreatedMs: 10, existingUserIds: [] }] }));
  expect(rows[0]).toMatchObject({ annotation: { label: "Task / user message · origin unavailable" } });
  expect(rows[1]).toMatchObject({ annotation: { label: "You → Child" } });
});

test("prepending older native pages retains distinct visible row keys", () => {
  const old = page([{ id: "old", role: "assistant", text: "Older" }], 1);
  const recent = page([{ id: "new", role: "assistant", text: "Recent" }]);
  const before = conversationRows(childTimeline([recent], "child"));
  const after = conversationRows(childTimeline([old, recent], "child"));
  expect(after).toHaveLength(2);
  expect(after[1]?.id).toBe(before[0]?.id);
  expect(after[0]?.id).not.toBe(after[1]?.id);
});

test("child thinking rows use the child's own effort, never the parent's (#312)", () => {
  const thinking = page([{ id: "reason", role: "thinking", text: "Child reasoning" }]);
  const rows = conversationRows(childTimeline([thinking], "child", undefined, "low"));
  expect(rows[0]).toMatchObject({ kind: "activity", entries: [{ label: "Thinking", text: "Child reasoning", effort: "low" }] });
  const unknown = conversationRows(childTimeline([thinking], "child"));
  expect(unknown[0]).toMatchObject({ kind: "activity", entries: [{ label: "Thinking", effort: undefined }] });
});
