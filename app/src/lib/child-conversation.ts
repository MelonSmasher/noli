import type { AgentOutput, TimelineItem } from "@melonsmasher/noli-contracts";
import type { ConversationContext, ConversationItem } from "@melonsmasher/noli-presentation/timeline";

export interface ChildComposer {
  name: string;
  model: string | null;
  effort: string | null;
  text: string;
  running: boolean;
  parked: boolean;
  busy: boolean;
  blocked: string | null;
  sendReason: string | null;
  followUpReason: string | null;
  delivery: "steer" | "follow_up" | "turn";
  setText: (text: string) => void;
  setDelivery: (delivery: "steer" | "follow_up" | "turn") => void;
  send: () => void;
}

// Match agents.output's default line limit and the bridge's text-byte bound.
// Repacked pages contain at most 200 lines and 64 KiB, preventing tiny append pages.
const CHILD_PAGE_LINES = 200;
const CHILD_PAGE_BYTES = 64 * 1024;
const childPageEncoder = new TextEncoder();

function pageLines(page: AgentOutput): number {
  let lines = 1;
  for (let offset = page.text.indexOf("\n"); offset !== -1; offset = page.text.indexOf("\n", offset + 1)) lines++;
  return lines;
}

/** Retain the cached prefix before an absolute line cursor, touching only its boundary. */
function childHistoryPrefix(known: readonly AgentOutput[], end: number, knownEnd: number): AgentOutput[] {
  let index = known.length - 1;
  while (index >= 0 && (known[index]!.next_offset ?? 0) >= end) index--;
  if (index < 0) return [];
  const prefix = known.slice(0, index + 1);
  const boundary = known[index]!;
  if (end === (known[index + 1]?.next_offset ?? knownEnd)) return prefix;

  const lines = end - (boundary.next_offset ?? 0);
  let cut = -1;
  for (let line = 0; line < lines; line++) cut = boundary.text.indexOf("\n", cut + 1);
  const fragment: AgentOutput = { ...boundary, text: boundary.text.slice(0, cut), spans: boundary.spans
    .filter(span => span.end > 0 && span.start < cut)
    .map(span => span.end <= cut ? span : { ...span, end: cut }) };
  prefix[index] = fragment;

  const previous = prefix[index - 1];
  if (!previous || end - (previous.next_offset ?? 0) > CHILD_PAGE_LINES) return prefix;
  const text = `${previous.text}\n${fragment.text}`;
  // Three bytes per UTF-16 unit is an upper bound; encode only large candidates.
  if (text.length > CHILD_PAGE_BYTES || (text.length * 3 > CHILD_PAGE_BYTES && childPageEncoder.encode(text).length > CHILD_PAGE_BYTES)) return prefix;
  const spans = previous.spans.slice();
  // An empty retained line still carries the original record's continuation
  // across the joining newline, although clipping leaves no nonempty span.
  const last = spans.at(-1), first = boundary.spans[0];
  if (cut === 0 && last?.end === previous.text.length && first?.start === 0
    && last.id === first.id && last.role === first.role && last.tool === first.tool && last.created_ms === first.created_ms) {
    spans[spans.length - 1] = { ...last, end: text.length };
  }
  for (const [position, span] of fragment.spans.entries()) {
    const shifted = { ...span, start: previous.text.length + 1 + span.start, end: previous.text.length + 1 + span.end };
    const last = spans.at(-1);
    if (position === 0 && last?.end === previous.text.length && span.start === 0
      && last.id === span.id && last.role === span.role && last.tool === span.tool && last.created_ms === span.created_ms) {
      spans[spans.length - 1] = { ...last, end: shifted.end };
    } else spans.push(shifted);
  }
  prefix.splice(index - 1, 2, { ...previous, text, spans });
  return prefix;
}

/** Compare a bounded line range independently of the cached page boundaries. */
function* childHistoryLines(pages: readonly AgentOutput[], from: number, to: number) {
  let index = pages.length - 1;
  while (index > 0 && (pages[index]!.next_offset ?? 0) > from) index--;
  for (; index < pages.length; index++) {
    const page = pages[index]!;
    let line = page.next_offset ?? 0, start = 0, spanIndex = 0;
    while (line < to) {
      const newline = page.text.indexOf("\n", start);
      const end = newline === -1 ? page.text.length : newline;
      if (line >= from) {
        while (spanIndex < page.spans.length && page.spans[spanIndex]!.end <= start) spanIndex++;
        const spans: AgentOutput["spans"] = [];
        for (let position = spanIndex; position < page.spans.length; position++) {
          const span = page.spans[position]!;
          if (span.start >= end) break;
          if (start < end && span.start < span.end) spans.push({ ...span, start: Math.max(span.start, start) - start, end: Math.min(span.end, end) - start });
        }
        yield { text: page.text.slice(start, end), spans };
      }
      line++;
      if (newline === -1) break;
      start = newline + 1;
    }
    if (line >= to) return;
  }
}

function childOverlapMatches(page: AgentOutput, known: readonly AgentOutput[], knownEnd: number): boolean {
  const from = page.next_offset ?? 0;
  const cached = childHistoryLines(known, from, knownEnd);
  let compared = 0;
  for (const actual of childHistoryLines([page], from, knownEnd)) {
    const expected = cached.next().value;
    if (!expected || actual.text !== expected.text || actual.spans.length !== expected.spans.length) return false;
    for (let index = 0; index < actual.spans.length; index++) {
      const left = actual.spans[index]!, right = expected.spans[index]!;
      if (left.id !== right.id || left.role !== right.role || left.tool !== right.tool || left.created_ms !== right.created_ms
        || left.start !== right.start || left.end !== right.end) return false;
    }
    compared++;
  }
  return compared > 0 && compared === knownEnd - from && cached.next().done === true;
}

/** Read newest-first and reuse a known complete oldest-first chain only when
 * the newest page overlaps it and every overlapping line's text and typed span
 * identity matches. A shorter transcript, changed overlap, or empty/undecidable
 * overlap requires a full read. Tail rewinds/replacements reaching that overlap
 * are repaired; rewrites strictly before it cannot be detected by AgentOutput.
 * A server revision/prefix digest is needed to prove the untouched prefix; callers
 * must omit `known` at authoritative refresh boundaries such as opening a cache.
 * Retain older pages and trim/repack only the bounded join. Newest-anchored page
 * boundaries may differ from a full read, but text and typed record content do
 * not. The core paginator (crates/noli-core/src/child_history.rs) drops zero-width
 * spans on blank-only pages, so boundary-newline coverage can vary even across
 * full reads; overlap comparison uses nonempty span content within each line. */
export async function readChildHistory(id: string, fetchPage: (offset?: number) => Promise<AgentOutput>, current: () => boolean, known?: readonly AgentOutput[]): Promise<AgentOutput[] | null> {
  const pages: AgentOutput[] = [];
  const newestKnown = known?.at(-1);
  const knownEnd = newestKnown?.agent_id === id ? (newestKnown.next_offset ?? 0) + pageLines(newestKnown) : 0;
  let offset: number | undefined;
  const seen = new Set<number>();
  do {
    if (!current()) return null;
    const page = await fetchPage(offset);
    if (!current()) return null;
    if (page.agent_id !== id || !Array.isArray(page.spans)) throw new Error("Structured child output is unavailable. Update the machine's OMP bridge.");
    pages.push(page);
    if (page.next_offset == null) return pages.reverse();
    if (seen.has(page.next_offset)) throw new Error("Child history pagination did not advance.");
    seen.add(page.next_offset);
    if (pages.length === 1 && known?.length && page.next_offset < knownEnd
      && page.next_offset + pageLines(page) >= knownEnd && childOverlapMatches(page, known, knownEnd)) {
      return childHistoryPrefix(known, page.next_offset, knownEnd).concat(pages.reverse());
    }
    offset = page.next_offset;
  } while (true);
}

function toolArguments(text: string, tool: string | null): Record<string, unknown> {
  // Released bridge calls are name(JSON); clipped pages retain partial text.
  const prefix = `${tool}(`;
  const json = tool && text.startsWith(prefix) && text.endsWith(")") ? text.slice(prefix.length, -1) : text;
  try {
    const value: unknown = JSON.parse(json);
    if (value && typeof value === "object" && !Array.isArray(value)) return value as Record<string, unknown>;
  } catch { /* Bounded pages may contain only part of the arguments. */ }
  return { "Partial arguments": text };
}

/** Preserve typed role boundaries, including fragments straddling page edges.
 * `effort` is the child's own observed thinking level; its thinking rows use
 * it, never the parent's (#312). */
export function childTimeline(pages: AgentOutput[], bindingId: string, context?: ConversationContext, effort?: string | null): ConversationItem[] {
  const fragments: { id: string; role: string; tool: string | null; created_ms: number; text: string }[] = [];
  for (const page of pages) {
    for (const [index, span] of page.spans.entries()) {
      // System/developer records are not conversation output. Plain thinking
      // spans, when exposed by the bridge, belong to this selected child only.
      if (span.role === "system" || span.role === "developer") continue;
      const text = page.text.slice(span.start, span.end);
      const last = fragments.at(-1);
      if (index === 0 && last?.id === span.id && last.role === span.role && last.tool === (span.tool ?? null)) last.text += `\n${text}`;
      else fragments.push({ ...span, tool: span.tool ?? null, text });
    }
  }
  const occurrences = new Map<string, number>();
  const callOccurrences = new Map<string, number>();
  const humanFragments = new Map<(typeof fragments)[number], number>();
  const submissions = [...(context?.userMessages ?? [])];
  for (let index = fragments.length - 1; index >= 0 && submissions.length; index--) {
    const part = fragments[index]!;
    if (part.role !== "user" || part.created_ms <= 0) continue;
    let submission = -1;
    for (let candidate = submissions.length - 1; candidate >= 0; candidate--) {
      const sent = submissions[candidate]!;
      if (sent.text === part.text && part.created_ms > sent.afterCreatedMs && !sent.existingUserIds.includes(part.id)) {
        submission = candidate;
        break;
      }
    }
    if (submission !== -1) {
      humanFragments.set(part, context!.userMessages!.indexOf(submissions[submission]!));
      submissions.splice(submission, 1);
    }
  }
  const pending = new Map<string, { nativeId: string; tool: string; callId: string }>();
  return fragments.map((part): ConversationItem => {
    // A native message ID can cover text and several calls. Row identity must
    // distinguish those spans without pretending it is a native call ID.
    const identity = `${part.id}:${part.role}:${part.tool ?? "text"}`;
    const occurrence = occurrences.get(identity) ?? 0;
    occurrences.set(identity, occurrence + 1);
    const id = `${identity}:${occurrence}`;
    let body: TimelineItem["body"];
    if (part.role === "user") {
      pending.clear();
      body = { kind: "user_message", text: part.text };
    } else if (part.role === "toolCall" || (part.role === "assistant" && part.tool !== null)) {
      const tool = part.tool ?? "Tool";
      const callOccurrence = callOccurrences.get(part.id) ?? 0;
      callOccurrences.set(part.id, callOccurrence + 1);
      const callId = callOccurrence === 0 ? part.id : id;
      // The public bridge omits toolCallId on result spans. Preserve exact IDs
      // where present; otherwise pair only one outstanding same-name call.
      pending.set(callId, { nativeId: part.id, tool, callId });
      const args = toolArguments(part.text, part.tool);
      body = { kind: "assistant", blocks: [{ type: "tool_call", name: tool, call_id: callId, arguments: args, ...(typeof args.i === "string" ? { intent: args.i } : {}), result: null }], model: null, error: null, aborted: false };
    } else if (part.role === "assistant" || part.role === "thinking") {
      body = { kind: "assistant", blocks: [part.role === "thinking" ? { type: "thinking", text: part.text } : { type: "text", text: part.text }], model: null, error: null, aborted: false };
    } else if (part.role === "toolResult") {
      const tool = part.tool ?? "Tool";
      const candidates = [...pending.values()].filter(call => call.tool === tool);
      const exact = candidates.filter(call => call.nativeId === part.id);
      const match = exact.length === 1 ? exact[0] : candidates.length === 1 ? candidates[0] : undefined;
      if (match) pending.delete(match.callId);
      body = { kind: "tool_result", tool, call_id: match?.callId ?? id, text: part.text, is_error: false };
    } else body = { kind: "marker", text: part.text };
    return {
      id, created_ms: part.created_ms, binding_id: bindingId,
      entry_id: null, turn_id: null, on_path: true, body,
      ...(effort && part.role === "thinking" ? { effort } : {}),
      conversationContext: context,
      ...(body.kind === "user_message" ? { annotation: { kind: "origin" as const,
        ...(humanFragments.has(part) ? { userSubmission: humanFragments.get(part)! } : {}),
        label: humanFragments.has(part)
          ? `You → ${context?.agentId ?? "agent"}` : "Task / user message · origin unavailable",
      } } : {}),
    };
  });
}
