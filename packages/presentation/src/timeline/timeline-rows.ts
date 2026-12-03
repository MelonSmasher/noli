// Text and size of conversation rows without mounting them: offscreen rows
// are sized from estimates until measured, and conversation find and copy
// read every loaded row, mounted or not.
import { workEntryLabel, workLog, type WorkLogRow } from "./work-log";
import type { GroupedConversationRow } from "./communication-groups";
import type { ActivityEntry } from "./activity";
import { estimateTextHeight } from "./timeline-window";
import { snapshotChangeLabel } from "./task-snapshots";
import { longPrompt } from "./turn-presentation";
import { compactionLabel, markerLabel } from "./message-meta";

/** A row as the timeline shows it: work logs merged by `mergeWorkLogs`, everything else as derived. */
export type TimelineRow = Exclude<GroupedConversationRow, { kind: "activity" }> | WorkLogRow;

/** Markdown source reduced to the prose a reader sees, for matching and plain-text copy. */
function plain(text: string): string {
  return text
    .replace(/^\s{0,3}(?:```|~~~)[^\n]*$/gm, "")
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/\*\*|__|`/g, "")
    .replace(/^\s{0,3}(?:#{1,6}|>)\s?/gm, "")
    .trim();
}

/**
 * The text a reader sees in a row shown with its disclosures closed: message
 * prose, prompts, attachment names, input questions and answers, errors, and
 * the summary lines of activity and agent exchanges. Collapsed bodies
 * (thinking, tool output, raw details) are not included.
 */
export function rowText(row: GroupedConversationRow | TimelineRow): string {
  if (row.kind === "subagents") return row.agents.map(agent => [agent.agent, agent.description, agent.task, agent.id].filter(Boolean).join("\n")).join("\n");
  if (row.kind === "draft") return row.draft.blocks.map((block) => block?.kind === "text" ? plain(block.text) : "").join("\n");
  // A work log reads as its rows with their disclosures closed: a group as
  // its summary, a single row as its label (spec 3.4).
  if (row.kind === "activity" || row.kind === "worklog") return workLog(row.kind === "worklog" ? row : row.entries).map(item => item.kind === "single" ? item.label : item.summary).join("\n");
  if (row.kind === "exchange") {
    const body = row.messages.at(-1)?.item.body;
    const preview = body?.kind === "assistant" ? body.blocks.map((block) => block.type === "text" ? block.text : "").join(" ") : "";
    return `${row.participants.join(" ↔ ")}\n${preview.replace(/\s+/g, " ").trim()}`;
  }
  const body = row.item.body;
  const label = row.annotation?.label ?? "";
  const lines = (...parts: (string | null | undefined)[]) => parts.filter(Boolean).join("\n");
  switch (body.kind) {
    case "prompt": return lines(plain(body.text), body.error);
    case "user_message": return lines(plain(body.text), label);
    case "assistant": return lines(label, ...body.blocks.map((block) => block.type === "text" ? plain(block.text) : ""), body.error);
    case "attachment": return lines(body.name, body.caption);
    case "input": return lines(body.title, body.answer);
    case "marker": return markerLabel(body.text);
    case "task_snapshot": return snapshotChangeLabel(body.change);
    case "bash": return body.command;
    case "tool_result": return body.tool;
    case "compaction": return compactionLabel(body.tokens_before);
    case "turn_ended": return body.error ?? "";
    case "unrecognized": return body.native_kind;
  }
}

/** A find hit: its row, how often the query occurs, and, inside a work log, the entry holding it. */
export type FindMatch = { id: string; count: number; entry?: string };
function occurrences(text: string, needle: string): number {
  let count = 0;
  for (let at = text.indexOf(needle); at !== -1; at = text.indexOf(needle, at + needle.length)) count++;
  return count;
}
// An entry's row label as an open group shows it, lowercased once per entry object.
const findLabels = new WeakMap<ActivityEntry, string>();
function findLabel(entry: ActivityEntry): string {
  let label = findLabels.get(entry);
  if (label === undefined) findLabels.set(entry, label = workEntryLabel(entry).toLowerCase());
  return label;
}

/**
 * Rows containing `query` (case-insensitive) with their match counts, in conversation order.
 * A work log is searched as an open log reads (noli#338): a group's summary, then each
 * entry's row label (its command, path or search), one hit per entry with the entry's
 * id, so a reader can be taken to it. Closed bodies (output, intents, raw details) are not.
 */
export function findMatches(rows: readonly (GroupedConversationRow | TimelineRow)[], query: string): FindMatch[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return [];
  const matches: FindMatch[] = [];
  for (const row of rows) {
    if (row.kind === "activity" || row.kind === "worklog") {
      for (const item of workLog(row.kind === "worklog" ? row : row.entries)) {
        if (item.kind === "single") {
          const count = occurrences(item.label.toLowerCase(), needle);
          if (count) matches.push({ id: row.id, count, entry: item.entry.id });
          continue;
        }
        const count = occurrences(item.summary.toLowerCase(), needle);
        if (count) matches.push({ id: row.id, count });
        for (const part of item.parts) for (const entry of part) {
          const hits = occurrences(findLabel(entry), needle);
          if (hits) matches.push({ id: row.id, count: hits, entry: entry.id });
        }
      }
      continue;
    }
    const count = occurrences(rowText(row).toLowerCase(), needle);
    if (count) matches.push({ id: row.id, count });
  }
  return matches;
}

/**
 * Shared by mounted row padding and virtual estimates; message prose stays
 * roomy. A work log continued in the `next` row keeps its entries together.
 */
export function rowGap(row: GroupedConversationRow | TimelineRow, next?: GroupedConversationRow | TimelineRow): number {
  if (row.kind === "activity" && row.log && next?.kind === "activity" && next.log?.id === row.log.id) return 0;
  return row.kind === "activity" || row.kind === "worklog" || row.kind === "exchange" ? 8 : row.kind === "subagents" ? 12 : 20;
}

/** Most activity entries one conversation row holds. */
export const ACTIVITY_ROW_ENTRIES = 24;
type ActivityRow = Extract<GroupedConversationRow, { kind: "activity" }>;
const chunkCache = new WeakMap<ActivityEntry, ActivityRow>();

/**
 * Appends to `out` the rows holding `entries`, the part of logical work log
 * `row` that starts at entry `offset` (a multiple of `ACTIVITY_ROW_ENTRIES`)
 * of a log `size` entries long. The log's first row keeps its id, later rows
 * are named after their first entry, and each carries its place in the log.
 * A row whose entries and place are unchanged is the same object as before,
 * so its rendered entries are kept as they are.
 */
export function pushActivityChunks(row: ActivityRow, entries: readonly ActivityEntry[], offset: number, size: number, out: GroupedConversationRow[]): void {
  for (let at = 0; at < entries.length; at += ACTIVITY_ROW_ENTRIES) {
    const start = offset + at;
    const slice = entries.slice(at, at + ACTIVITY_ROW_ENTRIES);
    const id = start ? `activity:${slice[0]!.id}` : row.id;
    const previous = chunkCache.get(slice[0]!);
    if (previous?.id === id && previous.foldedTurn === row.foldedTurn && previous.log?.id === row.id && previous.log.start === start && previous.log.size === size
      && previous.entries.length === slice.length && previous.entries.every((entry, index) => entry === slice[index])) {
      out.push(previous);
      continue;
    }
    const chunk: ActivityRow = { ...row, id, entries: slice, log: { id: row.id, start, size } };
    chunkCache.set(slice[0]!, chunk);
    out.push(chunk);
  }
}

/**
 * Splits work logs longer than `ACTIVITY_ROW_ENTRIES` into consecutive rows
 * of that many entries, counted from the log's first entry. A long turn can
 * log thousands of entries in one run of activity; as one row, windowing
 * mounted every entry, and each live update re-rendered all of them (#326).
 * The live projection keeps a long log's completed rows apart from its
 * changing end (see `applyProjectedLive`); this splits whole logs once.
 */
export function boundActivityRows(rows: GroupedConversationRow[]): GroupedConversationRow[] {
  if (!rows.some(row => row.kind === "activity" && row.entries.length > ACTIVITY_ROW_ENTRIES)) return rows;
  const bounded: GroupedConversationRow[] = [];
  for (const row of rows) {
    if (row.kind !== "activity" || row.entries.length <= ACTIVITY_ROW_ENTRIES) bounded.push(row);
    else pushActivityChunks(row, row.entries, 0, row.entries.length, bounded);
  }
  return bounded;
}

const mergedLogs = new WeakMap<readonly ActivityEntry[], WorkLogRow>();
/**
 * One row per work log (spec 3.4): every activity row becomes a `WorkLogRow`,
 * and the bounded rows `applyProjectedLive` splits a long log into (#326)
 * become one, holding their entries as its parts, so a collapsed group is one
 * row whatever its size. Nothing is flattened: a live update that changes a
 * log's last part reads and copies only that part. Call it after folding, on
 * the rows find, windowing, rendering and `liveActivity` read. A log whose
 * parts are unchanged gives the same row object as before.
 */
export function mergeWorkLogs(rows: readonly GroupedConversationRow[]): TimelineRow[] {
  const out: TimelineRow[] = [];
  for (let index = 0; index < rows.length; index++) {
    const row = rows[index]!;
    if (row.kind !== "activity") { out.push(row); continue; }
    const parts = [row.entries];
    let foldedTurn = !!row.foldedTurn;
    if (row.log) for (let next = rows[index + 1]; next?.kind === "activity" && next.log?.id === row.log.id; next = rows[++index + 1]) {
      parts.push(next.entries);
      foldedTurn ||= !!next.foldedTurn;
    }
    const id = row.log?.id ?? row.id;
    const cached = mergedLogs.get(row.entries);
    if (cached?.id === id && !!cached.foldedTurn === foldedTurn && cached.parts.length === parts.length && cached.parts.every((part, at) => part === parts[at])) { out.push(cached); continue; }
    const merged: WorkLogRow = { id, kind: "worklog", parts, ...(foldedTurn ? { foldedTurn } : {}) };
    mergedLogs.set(row.entries, merged);
    out.push(merged);
  }
  return out;
}

/** Content height (without the row gap) of a row never measured at `width`. */
export function estimateRowHeight(row: GroupedConversationRow | TimelineRow, width: number): number {
  if (row.foldedTurn) return 36;
  if (row.kind === "subagents") return 96;
  // A work log is as tall as its rows closed: usually one (spec 3.4).
  if (row.kind === "activity" || row.kind === "worklog") return workLog(row.kind === "worklog" ? row : row.entries).length * 26 + 2;
  if (row.kind === "exchange") return 42;
  if (row.kind === "draft") return row.draft.blocks.reduce((sum, block) => sum + (block?.kind === "text" ? estimateTextHeight(block.text, width) : 0), 24);
  const body = row.item.body;
  const bubble = Math.min(680, width * 0.85) - 32;
  switch (body.kind) {
    case "prompt": return body.origin ? 32 : Math.min(estimateTextHeight(body.text, bubble), longPrompt(body.text) ? 202 : Infinity) + 52 + (body.images?.length ? 188 : 0);
    case "user_message": return Math.min(estimateTextHeight(body.text, bubble), longPrompt(body.text) ? 202 : Infinity) + 52;
    case "assistant": return body.blocks.reduce((sum, block) => sum + (block.type === "text" ? estimateTextHeight(block.text, width) : block.type === "image" ? 196 : 0), body.error || body.aborted ? 48 : 0);
    case "attachment": return body.caption ? 96 : 70;
    case "compaction": return body.summary ? 84 : 20;
    case "turn_ended": return 44;
    default: return 32;
  }
}
