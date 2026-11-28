// Frozen semantic oracle from aa5b94d, before cached/cooperative derivation.
// Keep independent of activity.ts so overlay regressions cannot agree with themselves.
// Lifecycle presentation exception: paired failures prefer the turn-end event.
import type { AssistantBlock, RunningTool, TimelineItem } from "@melonsmasher/noli-contracts";
import type { StreamDraft } from "../stream-draft";
import { draftBlockKey, type LiveOrder } from "../live-order";
import { incomingMessage, toolMessage, type ConversationItem, type MessageAnnotation } from "../communication";
export type { ConversationContext, ConversationItem, DirectUserSubmission, MessageAnnotation } from "../communication";

type ToolBlock = Extract<AssistantBlock, { type: "tool_call" }>;
export type ActivityEntry =
  | { id: string; kind: "tool"; block: ToolBlock; running: RunningTool | null }
  | { id: string; kind: "detail"; label: string; text: string; effort?: string; guidance?: string; severity?: string; error?: boolean; active?: boolean }
  | { id: string; kind: "item"; label: string; item: TimelineItem };
export type ConversationRow =
  | { id: string; kind: "message"; item: ConversationItem; annotation?: MessageAnnotation }
  | { id: string; kind: "draft"; draft: StreamDraft }
  | { id: string; kind: "activity"; entries: ActivityEntry[]; log?: { id: string; start: number; size: number } };

type TextPart = { kind: "text"; text: string } | { kind: "advisory"; text: string; severity?: string; guidance?: string };

// Parse only the known envelope; arbitrary HTML remains sanitized by Markdown.
// An unfinished streaming envelope stays auxiliary until its closing tag arrives.
export function splitAdvisories(text: string): TextPart[] {
  const parts: TextPart[] = [];
  const pattern = /<advisory\b([^>]*)>([\s\S]*?)(?:<\/advisory\s*>|$)/gi;
  let start = 0;
  for (const match of text.matchAll(pattern)) {
    if (match.index! > start) parts.push({ kind: "text", text: text.slice(start, match.index) });
    const attr = (name: string) => new RegExp(`\\b${name}\\s*=\\s*["']([^"']*)["']`, "i").exec(match[1]!)?.[1];
    parts.push({ kind: "advisory", text: match[2]!, severity: attr("severity"), guidance: attr("guidance") });
    start = match.index! + match[0].length;
  }
  if (start < text.length) parts.push({ kind: "text", text: text.slice(start) });
  return parts;
}

export function preCutoverConversationRows(items: ConversationItem[], runningTools: RunningTool[] = [], drafts: StreamDraft[] = [], order?: LiveOrder): ConversationRow[] {
  const rows: ConversationRow[] = [];
  const running = new Map(runningTools.map(tool => [tool.call_id, tool]));
  const calls = new Map<string, ToolBlock>();
  const results = new Map<string, Extract<TimelineItem["body"], { kind: "tool_result" }>>();
  const spanTurns = new Map<string, Set<string>>();
  let identitySegment = 0;
  for (const item of items) {
    if (item.body.kind === "assistant") for (const block of item.body.blocks) {
      if (block.type === "tool_call") calls.set(block.call_id, block);
    }
    else if (item.body.kind === "tool_result") results.set(item.body.call_id, item.body);
    if (item.body.kind === "prompt" || item.body.kind === "user_message") identitySegment++;
    if (item.turn_id != null) {
      const span = JSON.stringify([item.binding_id, identitySegment]);
      const turns = spanTurns.get(span) ?? new Set<string>();
      turns.add(item.turn_id);
      spanTurns.set(span, turns);
    }
  }
  for (const tool of runningTools) if (!calls.has(tool.call_id)) calls.set(tool.call_id, { type: "tool_call", ...tool, arguments: tool.arguments as ToolBlock["arguments"], result: null });
  const emitTool = (block: ToolBlock, source: ConversationItem, active: boolean) => {
    const liveTool = running.get(block.call_id);
    if (liveTool && !block.result) block = { ...block, arguments: liveTool.arguments as ToolBlock["arguments"], intent: liveTool.intent ?? block.intent };
    const separate = results.get(block.call_id);
    const paired = separate && separate.tool === block.name ? { ...block, result: {
      text: block.result?.is_error ? block.result.text : separate.text,
      is_error: Boolean(block.result?.is_error || separate.is_error),
    } } : block;
    const message = toolMessage(paired, source.conversationContext, active && !paired.result);
    if (message) rows.push({
      id: `tool:${block.call_id}`, kind: "message", annotation: message.annotation,
      item: { ...source, body: { kind: "assistant", blocks: [{ type: "text", text: message.text }], model: null, error: null, aborted: false } },
    });
    else activity({ id: `tool:${block.call_id}`, kind: "tool", block: paired, running: paired.result ? null : running.get(block.call_id) ?? null });
  };
  // Native history may append the aborted response after the turn-end event.
  // Match within a user-message boundary when imported entries have no turn id.
  const interruptionScopes = new Map<string, string>();
  const interrupted = new Set<string>();
  const failures = new Map<string, { assistants: string[]; ends: number }>();
  let segment = 0;
  for (const item of items) {
    if (item.body.kind === "prompt" || item.body.kind === "user_message") segment++;
    const scope = `${item.binding_id}:${item.turn_id ?? `segment:${segment}`}`;
    interruptionScopes.set(item.id, scope);
    if (item.body.kind === "turn_ended" && item.body.end === "interrupted") {
      interrupted.add(scope);
      interrupted.add(`${item.binding_id}:segment:${segment}`);
    }
    const body = item.body;
    const turns = spanTurns.get(JSON.stringify([item.binding_id, segment]));
    const identity = item.turn_id !== null ? ["turn", item.turn_id]
      : turns?.size === 1 ? ["turn", [...turns][0]] : turns?.size ? ["unmatched", item.id] : ["segment", segment];
    if (body.kind === "assistant" && body.error && !(body.aborted && body.error === "Interrupted by user")) {
      const key = JSON.stringify([item.binding_id, identity, body.error]);
      const pair = failures.get(key) ?? { assistants: [], ends: 0 };
      pair.assistants.push(item.id);
      failures.set(key, pair);
    } else if (body.kind === "turn_ended" && body.error && (body.end === "failed" || (body.end === "interrupted" && body.error !== "Interrupted by user"))) {
      const key = JSON.stringify([item.binding_id, identity, body.error]);
      const pair = failures.get(key) ?? { assistants: [], ends: 0 };
      pair.ends++;
      failures.set(key, pair);
    }
  }
  const pairedFailures = new Set([...failures.values()].flatMap(pair => pair.assistants.slice(0, pair.ends)));
  const known = new Set<string>();
  const activity = (entry: ActivityEntry) => {
    const last = rows.at(-1);
    if (last?.kind === "activity") last.entries.push(entry);
    else rows.push({ id: `activity:${entry.id}`, kind: "activity", entries: [entry] });
  };
  const detail = (id: string, label: string, text: string, extra: Partial<Extract<ActivityEntry, { kind: "detail" }>> = {}) =>
    activity({ id, kind: "detail", label, text, ...extra });

  let effort: string | null | undefined;
  let recorded: string | null | undefined;
  for (const item of items) {
    const body = item.body;
    if (body.kind === "user_message" || body.kind === "marker") {
      const incoming = incomingMessage(body.text, item.conversationContext);
      if (incoming) {
        rows.push({ id: item.id, kind: "message", annotation: incoming.annotation, item: { ...item, body: { kind: "assistant", blocks: [{ type: "text", text: incoming.text }], model: null, error: null, aborted: false } } });
        continue;
      }
    }
    if (body.kind === "assistant") {
      recorded = item.effort ?? null;
      const messageRows: Extract<ConversationRow, { kind: "message" }>[] = [];
      body.blocks.forEach((block, index) => {
        const id = `${item.id}:${index}`;
        if (block.type === "text") {
          splitAdvisories(block.text).forEach((part, partIndex) => {
            if (part.kind === "advisory") detail(`${id}:${partIndex}`, "Advisory", part.text, { severity: part.severity, guidance: part.guidance });
            else if (part.text.trim()) {
              const row: Extract<ConversationRow, { kind: "message" }> = {
                id: `${id}:${partIndex}`, kind: "message",
                item: { ...item, body: { ...body, blocks: [{ type: "text", text: part.text }], model: null, response_id: null, error: null, aborted: false } },
              };
              rows.push(row);
              messageRows.push(row);
            }
          });
        } else if (block.type === "image") {
          const row: Extract<ConversationRow, { kind: "message" }> = {
            id, kind: "message",
            item: { ...item, body: { ...body, blocks: [block], model: null, response_id: null, error: null, aborted: false } },
          };
          rows.push(row);
          messageRows.push(row);
        } else if (block.type === "tool_call") {
          known.add(block.call_id);
          emitTool(block, item, running.has(block.call_id));
        } else if (block.type === "thinking") detail(id, "Thinking", block.text, { effort: (effort === undefined ? item.effort : effort) ?? undefined });
        else detail(id, "Unsupported output", block.native_kind);
      });
      // Model and ledger identity belong to the final message fragment, never a tool-only card.
      const lastMessage = messageRows.at(-1);
      if (lastMessage?.item.body.kind === "assistant") {
        lastMessage.item.body.model = body.model;
        lastMessage.item.body.response_id = body.response_id ?? null;
      }
      const error = pairedFailures.has(item.id) || (body.aborted && body.error === "Interrupted by user") ? null : body.error;
      const aborted = body.aborted && !interrupted.has(interruptionScopes.get(item.id)!);
      if (error || aborted) rows.push({ id: `${item.id}:status`, kind: "message", item: { ...item, body: { ...body, blocks: [], model: null, response_id: null, error, aborted } } });
    } else if (body.kind === "marker") {
      const level = /^Thinking\s*:\s*(off|minimal|low|medium|high|xhigh|extra(?:[- ]high)?|max|ultra|auto|inherit|default)\s*$/i.exec(body.text.trim())?.[1]?.toLowerCase();
      if (level) {
        effort = level === "default" ? null : level;
        recorded = undefined;
        continue;
      }
      if (/^Model:\s*\S/i.test(body.text.trim())) { rows.push({ id: item.id, kind: "message", item }); continue; }
      const parts = splitAdvisories(body.text);
      parts.forEach((part, index) => detail(`${item.id}:${index}`, part.kind === "advisory" ? "Advisory" : "Note", part.text, part.kind === "advisory" ? { severity: part.severity, guidance: part.guidance } : {}));
    } else if (body.kind === "bash" || body.kind === "tool_result" || body.kind === "unrecognized") {
      if (body.kind === "tool_result" && calls.get(body.call_id)?.name === body.tool) continue;
      activity({ id: item.id, kind: "item", label: body.kind === "bash" ? `Shell · ${body.command}` : body.kind === "tool_result" ? `${body.tool} result` : `Unsupported · ${body.native_kind}`, item });
    } else if (body.kind !== "turn_ended" || body.end !== "completed") {
      rows.push({ id: item.id, kind: "message", item, ...(item.annotation ? { annotation: item.annotation } : {}) });
    }
  }
  const pending: { position: number; emit: () => void }[] = [];
  for (const tool of runningTools) {
    if (!known.has(tool.call_id)) pending.push({
      position: order?.tools[tool.call_id] ?? -1,
      emit: () => emitTool({ type: "tool_call", ...tool, arguments: tool.arguments as ToolBlock["arguments"], result: null }, {
        id: `tool:${tool.call_id}`, created_ms: 0, binding_id: items.at(-1)?.binding_id ?? "", entry_id: null, turn_id: null, on_path: true,
        conversationContext: items.at(-1)?.conversationContext,
        body: { kind: "assistant", blocks: [], model: null, error: null, aborted: false },
      }, true),
    });
  }
  for (const draft of drafts) {
    draft.blocks.forEach((block, index) => {
      if (!block) return;
      pending.push({ position: order?.blocks[draftBlockKey(draft.messageId, index)] ?? Infinity, emit: () => {
        const id = `draft:${draft.messageId}:${index}`;
        if (block.kind === "thinking") detail(id, "Thinking", block.text, { effort: (effort === undefined ? recorded : effort) ?? undefined, active: !draft.ended && index === draft.blocks.length - 1 });
        else if (block.kind === "text") splitAdvisories(block.text).forEach((part, partIndex) => {
          if (part.kind === "advisory") detail(`${id}:${partIndex}`, "Advisory", part.text, { severity: part.severity, guidance: part.guidance, active: !draft.ended && index === draft.blocks.length - 1 });
          else if (part.text.trim()) rows.push({ id: `${id}:${partIndex}`, kind: "draft", draft: { ...draft, blocks: [{ kind: "text", text: part.text }] } });
        });
      } });
    });
  }
  pending.sort((a, b) => a.position - b.position);
  for (const entry of pending) entry.emit();
  return rows;
}

// Canonical b4d0509 grouping and card insertion, frozen before cooperation.
import type { ConversationContext } from "../communication";
import type { SubagentInfo } from "@melonsmasher/noli-contracts";
export type MessageRow = Extract<ConversationRow, { kind: "message" }>;
export type AgentExchangeRow = {
  id: string;
  kind: "exchange";
  participants: [string, string];
  messages: MessageRow[];
};
export type SubagentRow = { id: string; kind: "subagents"; agents: SubagentInfo[]; createdMs: number; notification?: { status: "done" | "failed" | "stopped"; createdMs: number; report?: string } };
export type GroupedConversationRow = ConversationRow | AgentExchangeRow | SubagentRow;

/** Keep an exchange together within a user turn, without swallowing other activity. */
export function stagingGroupCommunicationRows(rows: ConversationRow[], context: ConversationContext = {}, childView = false): GroupedConversationRow[] {
  const result: GroupedConversationRow[] = [];
  const groups = new Map<string, AgentExchangeRow>();
  const agents = [...(context.agents ?? [])];
  if (context.agentId && !agents.some(agent => agent.id === context.agentId)) agents.push({ id: context.agentId, name: context.agentName ?? context.agentId });
  if (context.parentId && !agents.some(agent => agent.id === context.parentId)) agents.push({ id: context.parentId, name: context.parentName ?? context.parentId });
  const endpoint = (value: string) => {
    if (value === "@current") return context.agentId ?? "@current";
    const byId = agents.find(agent => agent.id === value);
    if (byId) return byId.id;
    const matches = agents.filter(agent => agent.name === value);
    return matches.length === 1 ? matches[0]!.id : value;
  };
  const labels = new Map(agents.map(agent => [agent.id, agent.name]));
  labels.set("all", "All agents");
  labels.set("@current", context.agentName ?? "This agent");
  for (const row of rows) {
    if (row.kind !== "message" || row.annotation?.kind !== "communication" || !row.annotation.exchange) {
      if (childView || (row.kind === "message" && (row.item.body.kind === "prompt" || row.item.body.kind === "user_message"))) groups.clear();
      result.push(row);
      continue;
    }
    const from = endpoint(row.annotation.exchange.from);
    const to = endpoint(row.annotation.exchange.to);
    const pair = [from, to].sort();
    const key = JSON.stringify(pair);
    if (childView && !groups.has(key)) groups.clear();
    const fromLabel = labels.get(from) ?? from;
    const toLabel = labels.get(to) ?? to;
    const message: MessageRow = { ...row, annotation: { ...row.annotation, label: `${fromLabel} → ${toLabel}` } };
    const group = groups.get(key);
    if (group) group.messages.push(message);
    else {
      const created: AgentExchangeRow = { id: `exchange:${row.id}`, kind: "exchange", participants: [fromLabel, toLabel], messages: [message] };
      groups.set(key, created);
      result.push(created);
    }
  }
  return childView ? result.flatMap<GroupedConversationRow>(row => row.kind === "exchange" && row.messages.length <= 3 ? row.messages : [row]) : result;
}

/** Insert observed launches chronologically; only consecutive launches fold.
 * Descendants belong to their parent's card, never a duplicate root roster.
 */
export function stagingInlineSubagentRows(rows: GroupedConversationRow[], items: ConversationItem[], agents: SubagentInfo[], parentId: string | null, notifications: { agent: SubagentInfo; createdMs: number; status: "done" | "failed" | "stopped"; sourceId?: string; report?: string }[] = []): GroupedConversationRow[] {
  const byId = new Map(agents.map(agent => [agent.id, agent]));
  const direct = agents.filter(agent => agent.kind !== "main" && (parentId ? agent.parent_id === parentId : !agent.parent_id || byId.get(agent.parent_id)?.kind === "main" || !byId.has(agent.parent_id)));
  if (!direct.length) return rows;
  const directIds = new Set(direct.map(agent => agent.id));
  const launches = direct.map(agent => ({ id: `subagent:${agent.id}`, kind: "subagents" as const, agents: [agent], createdMs: (agent.created_at && agent.created_at > 0 ? agent.created_at : Infinity) }));
  const events: SubagentRow[] = [...launches, ...notifications.filter(event => directIds.has(event.agent.id)).map(event => ({ id: `subagent-event:${event.agent.id}:${event.createdMs}`, kind: "subagents" as const, agents: [event.agent], createdMs: event.createdMs, notification: { status: event.status, createdMs: event.createdMs, report: event.report } }))].sort((a, b) => a.createdMs - b.createdMs);
  const replaced = new Set(notifications.filter(event => directIds.has(event.agent.id) && event.sourceId).map(event => event.sourceId!));
  const completedCalls = new Set(items.flatMap(item => replaced.has(item.id) && item.body.kind === "tool_result" ? [item.body.call_id] : []));
  const timestamps = new Map<string, number>();
  for (const item of items) {
    timestamps.set(item.id, item.created_ms);
    if (item.body.kind === "assistant") item.body.blocks.forEach((block, index) => {
      timestamps.set(`${item.id}:${index}`, item.created_ms);
      if (block.type === "tool_call") timestamps.set(`tool:${block.call_id}`, item.created_ms);
    });
  }
  // A detail (`item:block`, an advisory's `item:block:part`, a marker's `item:part`) has its item's time.
  const detailTime = (id: string): number => timestamps.get(id) ?? (id.includes(":") ? detailTime(id.slice(0, id.lastIndexOf(":"))) : Infinity);
  const result: GroupedConversationRow[] = [];
  const emit = (event: SubagentRow) => {
    const previous = result.at(-1);
    if (previous?.kind === "subagents" && !previous.notification && !event.notification) previous.agents.push(...event.agents);
    else result.push({ ...event, agents: [...event.agents] });
  };
  let index = 0;
  for (const row of rows) {
    const timestamp = row.kind === "message" ? row.item.created_ms
      : row.kind === "exchange" ? row.messages[0]?.item.created_ms ?? 0
      : row.kind === "activity" ? Math.min(...row.entries.map(entry => entry.kind === "item" ? entry.item.created_ms : detailTime(entry.id))) : Infinity;
    while (index < events.length && events[index]!.createdMs <= timestamp) emit(events[index++]!);
    if (row.kind === "message" && replaced.has(row.item.id)) continue;
    if (row.kind === "activity") {
      const entries = row.entries.filter(entry => entry.kind === "tool" ? !completedCalls.has(entry.block.call_id) : entry.kind !== "item" || !replaced.has(entry.item.id));
      if (entries.length) result.push(entries.length === row.entries.length ? row : { ...row, entries });
    } else result.push(row);
  }
  while (index < events.length) emit(events[index++]!);
  return result;
}

/** Work logs longer than `size` as rows of at most `size` entries (#326): the first keeps the log's id, each carries its place in the log. */
export function oracleBoundedActivityRows(rows: GroupedConversationRow[], size: number): GroupedConversationRow[] {
  return rows.flatMap(row => {
    if (row.kind !== "activity" || row.entries.length <= size) return [row];
    const pieces: GroupedConversationRow[] = [];
    for (let start = 0; start < row.entries.length; start += size) {
      const entries = row.entries.slice(start, start + size);
      pieces.push({ ...row, id: start === 0 ? row.id : `activity:${entries[0]!.id}`, entries, log: { id: row.id, start, size: row.entries.length } });
    }
    return pieces;
  });
}
