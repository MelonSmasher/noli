import type { AssistantBlock, RunningTool, TimelineItem } from "@melonsmasher/noli-contracts";
import type { StreamDraft } from "./stream-draft";
import { draftBlockKey, type LiveOrder } from "./live-order";
import { incomingMessage, toolMessage, type ConversationItem, type MessageAnnotation } from "./communication";
import { mergeToolResults } from "./tool-presentation";
import { forgeChange, type ForgeChange } from "../forge/forge-change";
export type { ConversationContext, ConversationItem, DirectUserSubmission, MessageAnnotation } from "./communication";

type ToolBlock = Extract<AssistantBlock, { type: "tool_call" }>;
export type ActivityEntry =
  | { id: string; kind: "tool"; block: ToolBlock; running: RunningTool | null }
  | { id: string; kind: "detail"; label: string; text: string; effort?: string; guidance?: string; severity?: string; error?: boolean; active?: boolean }
  | { id: string; kind: "item"; label: string; item: TimelineItem; change?: ForgeChange };
/** A bounded activity row's place in its logical work log (#326): the log's id, this row's first entry index and the log's entry count. */
export type ActivityLog = { id: string; start: number; size: number };
export type ConversationRow =
  | { id: string; kind: "message"; item: ConversationItem; annotation?: MessageAnnotation }
  | { id: string; kind: "draft"; draft: StreamDraft }
  | { id: string; kind: "activity"; entries: ActivityEntry[]; log?: ActivityLog };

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

/** The model a `Model: {model}` marker switched to, or null for any other marker. */
export function modelMarker(text: string): string | null {
  return /^Model:\s*(\S.*)$/i.exec(text.trim())?.[1] ?? null;
}

/** `effort`: the window's last "Thinking:" level; `null` after "default", `undefined` before any. */
type ItemRows = { effort?: string | null; interrupted: boolean; pairs: object[]; rows: ConversationRow[]; nextEffort?: string | null };
/** Weak identity cache: durable records are replaced, never edited in place. */
export class RowDerivationCache {
  readonly items = new WeakMap<ConversationItem, ItemRows>();
  derived = 0;
  reused = 0;
}
const durableRows = new RowDerivationCache();
export interface DurableConversation {
  rows: ConversationRow[];
  tools: Map<string, { block: ToolBlock; source: ConversationItem }>;
  results: Map<string, Extract<TimelineItem["body"], { kind: "tool_result" }>>;
  effort?: string;
  lastItem?: ConversationItem;
}

export function conversationRows(items: ConversationItem[], runningTools: RunningTool[] = [], drafts: StreamDraft[] = [], order?: LiveOrder, cache = durableRows): ConversationRow[] {
  const work = deriveConversationRows(items, runningTools, drafts, order, cache);
  let step = work.next();
  while (!step.done) step = work.next();
  return step.value;
}

/** Full-history passes yield independently of mutable live data. */
export function* deriveConversationRows(items: ConversationItem[], runningTools: RunningTool[] = [], drafts: StreamDraft[] = [], order?: LiveOrder, cache = durableRows): Generator<void, ConversationRow[]> {
  const durable = yield* deriveDurableConversation(items, cache);
  return applyLiveConversation(durable, runningTools, drafts, order);
}

export function* deriveDurableConversation(items: ConversationItem[], cache = durableRows): Generator<void, DurableConversation> {
  let rows: ConversationRow[] = [];
  const tools = new Map<string, { block: ToolBlock; source: ConversationItem }>();
  const calls = new Map<string, ToolBlock>();
  const results = new Map<string, Extract<TimelineItem["body"], { kind: "tool_result" }>>();
  let processed = 0;
  for (const item of items) {
    if (++processed % 128 === 0) yield;
    if (item.body.kind === "assistant") for (const block of item.body.blocks) {
      if (block.type === "tool_call") calls.set(block.call_id, block);
    }
    else if (item.body.kind === "tool_result") results.set(item.body.call_id, item.body);
  }
  const emitTool = (block: ToolBlock, source: ConversationItem) => {
    tools.set(block.call_id, { block, source });
    const separate = results.get(block.call_id);
    const paired = separate && separate.tool === block.name ? { ...block, result: mergeToolResults(block.result, separate) } : block;
    const message = toolMessage(paired, source.conversationContext, false);
    if (message) rows.push({
      id: `tool:${block.call_id}`, kind: "message", annotation: message.annotation,
      item: { ...source, body: { kind: "assistant", blocks: [{ type: "text", text: message.text }], model: null, error: null, aborted: false } },
    });
    else activity({ id: `tool:${block.call_id}`, kind: "tool", block: paired, running: null });
  };
  // Native history may append the aborted response after the turn-end event.
  // Match within a user-message boundary when imported entries have no turn id.
  const interruptionScopes = new Map<string, string>();
  const interrupted = new Set<string>();
  let segment = 0;
  for (const item of items) {
    if (++processed % 128 === 0) yield;
    if (item.body.kind === "prompt" || item.body.kind === "user_message") segment++;
    const scope = `${item.binding_id}:${item.turn_id ?? `segment:${segment}`}`;
    interruptionScopes.set(item.id, scope);
    if (item.body.kind === "turn_ended" && item.body.end === "interrupted") {
      interrupted.add(scope);
      interrupted.add(`${item.binding_id}:segment:${segment}`);
    }
  }
  const activity = (entry: ActivityEntry) => {
    const last = rows.at(-1);
    if (last?.kind === "activity") last.entries.push(entry);
    else rows.push({ id: `activity:${entry.id}`, kind: "activity", entries: [entry] });
  };
  const detail = (id: string, label: string, text: string, extra: Partial<Extract<ActivityEntry, { kind: "detail" }>> = {}) =>
    activity({ id, kind: "detail", label, text, ...extra });

  // An in-window thinking change wins; before one, each assistant item
  // carries the level the server recorded on its path (#312).
  let effort: string | null | undefined;
  const allRows = rows;
  for (const item of items) {
    if (++processed % 128 === 0) yield;
    const body = item.body;
    const wasInterrupted = body.kind === "assistant" && body.aborted && interrupted.has(interruptionScopes.get(item.id)!);
    const pairs: object[] = [];
    if (body.kind === "assistant") for (const block of body.blocks) {
      if (block.type !== "tool_call") continue;
      const result = results.get(block.call_id);
      if (result) pairs.push(result);
    }
    if (body.kind === "tool_result") {
      const call = calls.get(body.call_id);
      if (call) pairs.push(call);
    }
    const cached = cache.items.get(item);
    let fragments: ConversationRow[];
    if (cached && cached.effort === effort && cached.interrupted === wasInterrupted && pairs.length === cached.pairs.length && pairs.every((pair, index) => pair === cached.pairs[index])) {
      fragments = cached.rows;
      effort = cached.nextEffort;
      if (body.kind === "assistant") for (const block of body.blocks) {
        if (block.type === "tool_call") {
          tools.set(block.call_id, { block, source: item });
        }
      }
      cache.reused++;
    } else {
      rows = [];
      const previousEffort = effort;
      const derive = () => {
        if (body.kind === "user_message" || body.kind === "marker") {
          const incoming = incomingMessage(body.text, item.conversationContext);
          if (incoming) {
            rows.push({ id: item.id, kind: "message", annotation: incoming.annotation, item: { ...item, body: { kind: "assistant", blocks: [{ type: "text", text: incoming.text }], model: null, error: null, aborted: false } } });
            return;
          }
        }
        if (body.kind === "assistant") {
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
              emitTool(block, item);
            } else if (block.type === "thinking") detail(id, "Thinking", block.text, { effort: (effort === undefined ? item.effort : effort) ?? undefined });
            else detail(id, "Unsupported output", block.native_kind);
          });
          // Model and ledger identity belong to the final message fragment, never a tool-only card.
          const lastMessage = messageRows.at(-1);
          if (lastMessage?.item.body.kind === "assistant") {
            lastMessage.item.body.model = body.model;
            lastMessage.item.body.response_id = body.response_id ?? null;
          }
          // A failed model attempt may recover. Only turn_ended owns a terminal
          // error card; retain the native attempt diagnostic in history, not chat.
          const aborted = body.aborted && !interrupted.has(interruptionScopes.get(item.id)!);
          if (aborted) rows.push({ id: `${item.id}:status`, kind: "message", item: { ...item, body: { ...body, blocks: [], model: null, response_id: null, error: null, aborted } } });
        } else if (body.kind === "marker") {
          const level = /^Thinking\s*:\s*(off|minimal|low|medium|high|xhigh|extra(?:[- ]high)?|max|ultra|auto|inherit|default)\s*$/i.exec(body.text.trim())?.[1]?.toLowerCase();
          if (level) {
            effort = level === "default" ? null : level;
            return;
          }
          // A model change is a divider in the conversation, not a note in the work log (noli#338).
          if (modelMarker(body.text)) { rows.push({ id: item.id, kind: "message", item }); return; }
          const parts = splitAdvisories(body.text);
          parts.forEach((part, index) => detail(`${item.id}:${index}`, part.kind === "advisory" ? "Advisory" : "Note", part.text, part.kind === "advisory" ? { severity: part.severity, guidance: part.guidance } : {}));
        } else if (body.kind === "bash" || body.kind === "tool_result" || body.kind === "unrecognized") {
          if (body.kind === "tool_result" && calls.get(body.call_id)?.name === body.tool) return;
          activity({ id: item.id, kind: "item", label: body.kind === "bash" ? `Shell · ${body.command}` : body.kind === "tool_result" ? `${body.tool} result` : `Unsupported · ${body.native_kind}`, item });
        } else if (body.kind === "input" && body.prompt.kind === "forge_approval") {
          // A forge write is a read-only action row grouped with its turn's activity;
          // its decision, if any, is prompted in the message dock.
          const change = forgeChange(body)!;
          activity({ id: item.id, kind: "item", label: change.text, item, change });
        } else if (body.kind !== "turn_ended" || body.end !== "completed") {
          rows.push({ id: item.id, kind: "message", item, ...(item.annotation ? { annotation: item.annotation } : {}) });
        }
      };
      derive();
      fragments = rows;
      cache.derived++;
      cache.items.set(item, { effort: previousEffort, interrupted: wasInterrupted, pairs, rows: fragments, nextEffort: effort });
    }
    // Never mutate a cached activity array when groups cross item boundaries.
    for (const fragment of fragments) {
      const last = allRows.at(-1);
      if (fragment.kind === "activity" && last?.kind === "activity") {
        last.entries.push(...fragment.entries);
      } else allRows.push(fragment.kind === "activity" ? { ...fragment, entries: [...fragment.entries] } : fragment);
    }
  }
  // The effort for live drafts: the window's last thinking change, else the
  // level the server recorded on the newest assistant item.
  let live = effort;
  for (let index = items.length - 1; live === undefined && index >= 0; index--) {
    const item = items[index]!;
    if (item.body.kind === "assistant") live = item.effort ?? null;
  }
  return { rows: allRows, tools, results, effort: live ?? undefined, lastItem: items.at(-1) };
}

/** Project current live state without rescanning durable records or restarting work. */
export function applyLiveConversation(durable: DurableConversation, runningTools: RunningTool[] = [], drafts: StreamDraft[] = [], order?: LiveOrder): ConversationRow[] {
  if (runningTools.length === 0 && drafts.length === 0) return durable.rows;
  const running = new Map(runningTools.map(tool => [tool.call_id, tool]));
  const rows: ConversationRow[] = [];
  const activity = (entry: ActivityEntry) => {
    const last = rows.at(-1);
    if (last?.kind === "activity") last.entries.push(entry);
    else rows.push({ id: `activity:${entry.id}`, kind: "activity", entries: [entry] });
  };
  const detail = (id: string, label: string, text: string, extra: Partial<Extract<ActivityEntry, { kind: "detail" }>> = {}) => activity({ id, kind: "detail", label, text, ...extra });
  const emitTool = (block: ToolBlock, source: ConversationItem, live?: RunningTool) => {
    if (live && !block.result) block = { ...block, arguments: live.arguments as ToolBlock["arguments"], intent: live.intent ?? block.intent };
    const separate = durable.results.get(block.call_id);
    if (separate && separate.tool === block.name) block = { ...block, result: mergeToolResults(block.result, separate) };
    const message = toolMessage(block, source.conversationContext, !!live && !block.result);
    if (message) rows.push({ id: `tool:${block.call_id}`, kind: "message", annotation: message.annotation, item: { ...source, body: { kind: "assistant", blocks: [{ type: "text", text: message.text }], model: null, error: null, aborted: false } } });
    else activity({ id: `tool:${block.call_id}`, kind: "tool", block, running: block.result ? null : live ?? null });
  };
  const emitRow = (row: ConversationRow) => {
    if (row.kind === "activity") for (const entry of row.entries) {
      if (entry.kind === "item" && entry.item.body.kind === "tool_result") {
        const call = durable.tools.get(entry.item.body.call_id)?.block ?? running.get(entry.item.body.call_id);
        if (call?.name === entry.item.body.tool) continue;
      }
      const original = entry.kind === "tool" ? durable.tools.get(entry.block.call_id) : undefined;
      if (original && running.has(original.block.call_id)) emitTool(original.block, original.source, running.get(original.block.call_id));
      else activity(entry);
    } else {
      const original = row.kind === "message" ? durable.tools.get(row.id.slice(5)) : undefined;
      if (row.id.startsWith("tool:") && original && running.has(original.block.call_id)) emitTool(original.block, original.source, running.get(original.block.call_id));
      else rows.push(row);
    }
  };
  const effort = durable.effort;
  const pending: { position: number; emit: () => void }[] = [];
  for (const tool of runningTools) if (!durable.tools.has(tool.call_id)) pending.push({
    position: order?.tools[tool.call_id] ?? -1,
    emit: () => emitTool({ type: "tool_call", ...tool, arguments: tool.arguments as ToolBlock["arguments"], result: null }, {
      id: `tool:${tool.call_id}`, created_ms: 0, binding_id: durable.lastItem?.binding_id ?? "", entry_id: null, turn_id: null, on_path: true,
      conversationContext: durable.lastItem?.conversationContext,
      body: { kind: "assistant", blocks: [], model: null, error: null, aborted: false },
    }, tool),
  });
  for (const draft of drafts) {
    draft.blocks.forEach((block, index) => {
      if (!block) return;
      pending.push({ position: order?.blocks[draftBlockKey(draft.messageId, index)] ?? Infinity, emit: () => {
        const id = `draft:${draft.messageId}:${index}`;
        if (block.kind === "thinking") detail(id, "Thinking", block.text, { effort, active: !draft.ended && index === draft.blocks.length - 1 });
        else if (block.kind === "text") splitAdvisories(block.text).forEach((part, partIndex) => {
          if (part.kind === "advisory") detail(`${id}:${partIndex}`, "Advisory", part.text, { severity: part.severity, guidance: part.guidance, active: !draft.ended && index === draft.blocks.length - 1 });
          else if (part.text.trim()) rows.push({ id: `${id}:${partIndex}`, kind: "draft", draft: { ...draft, blocks: [{ kind: "text", text: part.text }] } });
        });
      } });
    });
  }
  pending.sort((a, b) => a.position - b.position);
  let next = 0;
  for (const row of durable.rows) {
    const boundary = row.kind === "message" && row.annotation?.kind !== "communication" ? order?.items[row.item.id] : undefined;
    if (boundary !== undefined) while (next < pending.length && pending[next]!.position < boundary) pending[next++]!.emit();
    emitRow(row);
  }
  while (next < pending.length) pending[next++]!.emit();
  return rows;
}
