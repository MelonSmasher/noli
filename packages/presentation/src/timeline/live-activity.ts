import type { TimelineItem } from "@melonsmasher/noli-contracts";
import { activityLine } from "./activity-category";
import type { GroupedConversationRow } from "./communication-groups";
import { thoughtLine, workEntryLabel, workLog, workLogLatest, type WorkLogRow } from "./work-log";

/**
 * The active turn's live summary (T3 `MessagesTimeline.logic.ts:1499-1570`,
 * `1960-2000`): the **Working for** header after the active prompt, the one
 * live row the trailing work group collapses into, and the Thinking or
 * Compacting fallback when nothing is running or the latest tool failed.
 */
export type LiveActivity = {
  /** Where the Working-for header goes and when the turn started; null when idle. */
  header: { startedMs: number | null; afterRowId: string | null } | null;
  /** The activity row shown as the live row (or, with a fallback, the failed group the Thinking row opens). */
  liveRowId: string | null;
  /** The `WorkLogItem` id within `liveRowId` that the live row replaces. */
  liveItemId: string | null;
  /** The live row's present-tense label, or the fallback's. */
  label: string;
  /** The latest thought's heading or first sentence, shown above the live row. */
  thought: string | null;
  fallback: "thinking" | "compacting" | null;
};

/** Live state the rows can't tell: whether the agent runs, since when (if the store knows), and whether it's compacting. */
export type LiveActivityState = { running: boolean; startedMs: number | null; compacting?: boolean };

const IDLE: LiveActivity = { header: null, liveRowId: null, liveItemId: null, label: "", thought: null, fallback: null };

/**
 * The position of the message that started the active turn. With turn ids,
 * the first prompt or native message of the latest turn; without, the latest
 * prompt sent as a prompt (steers and follow-ups never start a turn), else
 * the latest native message. -1 when none is loaded.
 */
function activeStart<T>(entries: readonly T[], message: (entry: T) => TimelineItem | null): number {
  let turn: string | null = null, found = -1, native = -1;
  for (let index = entries.length - 1; index >= 0; index--) {
    const item = message(entries[index]!);
    if (!item) continue;
    const { body, turn_id } = item;
    turn ??= turn_id ?? null;
    const starts = body.kind === "prompt" ? body.delivery === "prompt" : body.kind === "user_message";
    if (!starts) continue;
    if (turn !== null) {
      if (turn_id === turn) { found = index; continue; }
      if (found >= 0) return found;
    }
    if (body.kind === "prompt") return index;
    if (native < 0) native = index;
  }
  return found >= 0 ? found : native;
}

/**
 * When the active turn started: the recorded time of the message that opened
 * it, the same start the **Working for** header shows. It belongs to the turn,
 * not to whoever is watching, so it survives thread switches, reloads and
 * same-turn compaction, retries and waits. Null when that message isn't loaded.
 */
export function activeTurnStartMs(items: readonly TimelineItem[]): number | null {
  return items[activeStart(items, item => item)]?.created_ms ?? null;
}

/**
 * The active turn's live activity from rows merged by `mergeWorkLogs`. The
 * trailing work group, when it ends the rows after the active prompt, becomes
 * one live row labelled by its latest running entry in the present tense,
 * T3's way ("Running bun"), or its latest tool once that passed ("Ran bun").
 * When nothing ran, or the latest tool failed, a Thinking row stands in; a
 * failed group stays reachable through it. A streaming reply carries its own
 * cursor, so it gets neither. A long live log is read from its tallies, so an
 * update reads only the part that changed.
 */
export function liveActivity(rows: readonly (GroupedConversationRow | WorkLogRow)[], live: LiveActivityState): LiveActivity {
  if (!live.running) return IDLE;
  const start = activeStart(rows, row => row.kind === "message" ? row.item : null);
  const prompt = rows[start];
  const header = { startedMs: live.startedMs ?? (prompt?.kind === "message" ? prompt.item.created_ms : null), afterRowId: prompt?.id ?? null };
  if (live.compacting) return { header, liveRowId: null, liveItemId: null, label: "Compacting…", thought: null, fallback: "compacting" };
  const last = rows.at(-1);
  if (last?.kind === "draft") return { ...IDLE, header };
  const thinking: LiveActivity = { header, liveRowId: null, liveItemId: null, label: "Thinking", thought: null, fallback: "thinking" };
  if ((last?.kind !== "activity" && last?.kind !== "worklog") || rows.length - 1 <= start) return thinking;
  const source = last.kind === "worklog" ? last : last.entries;
  const latest = workLogLatest(source);
  const thought = latest.thought?.kind === "detail" ? thoughtLine(latest.thought.text) : null;
  const item = workLog(source).at(-1);
  if (!item || !latest.tool) return { ...thinking, thought };
  if (!latest.running && activityLine(latest.tool).status === "failed") return { ...thinking, liveRowId: last.id, liveItemId: item.id, thought };
  return { header, liveRowId: last.id, liveItemId: item.id, label: workEntryLabel(latest.running ?? latest.tool, { live: true }), thought, fallback: null };
}
