import { incomingMessage, type ConversationItem } from "./communication";
import type { GroupedConversationRow, SubagentRow } from "./communication-groups";
import type { ActivityEntry } from "./activity";
import { formatDuration } from "./duration";
import { subagentIsLive, type SubagentCard } from "./subagent-rows";

export type TurnFile = { path: string; additions: number; removals: number; diff: string };
export type TurnFiles = { files: TurnFile[]; limited: boolean };
/**
 * A fold's label, T3's (`apps/web/src/components/chat/MessagesTimeline.logic.ts` at `defb7e6e`): a turn's
 * work ("Worked for…"), the work after a steer ("Continued for…"), a turn the user stopped once its answer
 * was complete ("You stopped after…"), or an attempt abandoned mid-stream ("Superseded attempt").
 */
export type TurnFoldKind = "worked" | "continued" | "stopped" | "superseded";
/** What abandoned a superseded attempt: a steer that cut it off, or an error that ended its run. */
export type TurnFoldCause = "steer" | "error";
/** `startedMs` is the time of the user's message that opened the turn. */
export type TurnFold = { id: string; kind: TurnFoldKind; cause?: TurnFoldCause; startedMs: number; elapsedMs: number; rows: Set<string>; anchor: string };
/**
 * Folds by `TurnFold.id`, changed files by the answer row's id, and `terminal`: each finished turn's
 * final answer row, folded or not (T3's terminal assistant message; the row `files` is keyed on, the
 * answer's last fragment). Order carries no meaning.
 */
export type TurnPresentation = { folds: ReadonlyMap<string, TurnFold>; files: ReadonlyMap<string, TurnFiles>; terminal: ReadonlySet<string> };
export const TURN_DIFF_LIMITS = { files: 100, edits: 1000, entries: 10000, bytes: 1024 * 1024 };
export function longPrompt(text: string): boolean {
  const visible = text.replace(/!?\[([^\]\n]*)\]\((?:<[^>\n]*>|[^\s)]*)\)/g, "$1");
  return visible.trim().length > 0 && (visible.length > 600 || visible.split("\n", 9).length > 8);
}

/**
 * Every message from the user starts a turn: a prompt, and a steer or
 * follow-up the agent took in mid-run (noli#337). Only a steer or follow-up
 * still waiting to be taken (no native entry yet, recorded where it was
 * queued) belongs to the running turn.
 */
function startsTurn(item: ConversationItem, running: boolean): boolean {
  const body = item.body;
  if (item.annotation?.kind === "communication" || (body.kind === "user_message" && incomingMessage(body.text, item.conversationContext))) return false;
  return body.kind === "user_message" || (body.kind === "prompt" && (body.delivery === "prompt" || !running || item.entry_id != null));
}

type Patch = { before: string; after: string; location: string; text: string };
function patches(diff: string): Patch[] {
  const result: Patch[] = [];
  let location = "", before: string[] = [], after: string[] = [], lines: string[] = [];
  const emit = () => { if (before.length || after.length) result.push({ before: before.join("\n"), after: after.join("\n"), location, text: lines.join("\n") }); before = []; after = []; lines = []; };
  for (const line of diff.split("\n")) {
    if (line.startsWith("@@")) { emit(); location = /^@@ -(\d+)/.exec(line)?.[1] ?? line; lines.push(line); }
    else if (/^(?:--- a\/|\+\+\+ b\/|(?:---|\+\+\+) \/dev\/null)/.test(line)) continue;
    else if (/^[-+ ]\d+:/.test(line)) {
      const numbered = /^([-+ ])(\d+): ?(.*)$/.exec(line)!;
      if (!location) location = numbered[2]!;
      if (numbered[1] !== "+") before.push(numbered[3]!);
      if (numbered[1] !== "-") after.push(numbered[3]!);
      lines.push(`${numbered[1]}${numbered[3]}`);
    }
    else if (line.startsWith("-")) { before.push(line.slice(1)); lines.push(line); }
    else if (line.startsWith("+")) { after.push(line.slice(1)); lines.push(line); }
    else if (line.startsWith(" ")) { before.push(line.slice(1)); after.push(line.slice(1)); lines.push(line); }
  }
  emit();
  return result;
}

/** Only successful recorded edits, never the current workspace or proposed writes. */
export function turnFiles(entries: readonly ActivityEntry[]): TurnFiles {
  const files = new Map<string, Patch[]>();
  let bytes = 0, edits = 0, scanned = 0, limited = false;
  outer: for (const entry of entries) {
    if (++scanned > TURN_DIFF_LIMITS.entries) { limited = true; break; }
    if (entry.kind !== "tool" || !entry.block.result || entry.block.result.is_error) continue;
    const name = entry.block.name.split(/[.:/]/).at(-1);
    if (name !== "edit" && name !== "apply_patch" && name !== "write") continue;
    if (++edits > TURN_DIFF_LIMITS.edits) { limited = true; break; }
    const args = entry.block.arguments as Record<string, unknown> | null;
    if (!args || typeof args !== "object") continue;
    const path = typeof args.path === "string" ? args.path : typeof args.file_path === "string" ? args.file_path : "";
    const sections: { path: string; diff: string }[] = [];
    if (Array.isArray(args.perFileDiffPreview)) {
      if (args.perFileDiffPreview.length > TURN_DIFF_LIMITS.files) limited = true;
      for (const file of args.perFileDiffPreview.slice(0, TURN_DIFF_LIMITS.files)) {
        if (!file || typeof file.path !== "string" || typeof file.diff !== "string") continue;
        if (sections.length >= TURN_DIFF_LIMITS.files || bytes + file.diff.length * 2 > TURN_DIFF_LIMITS.bytes) { limited = true; break; }
        sections.push({ path: file.path, diff: file.diff });
        bytes += file.diff.length * 2;
      }
    } else if (path) {
      const preview = typeof args.previewDiff === "string" ? args.previewDiff : typeof args.diff === "string" ? args.diff : "";
      const before = typeof args.old_string === "string" ? args.old_string : "";
      const after = typeof args.new_string === "string" ? args.new_string : "";
      const size = (preview.length || before.length + after.length) * 4;
      if (bytes + size > TURN_DIFF_LIMITS.bytes) { limited = true; break; }
      bytes += size;
      if (preview) sections.push({ path, diff: preview });
      else if (before || after) sections.push({ path, diff: (before ? before.split("\n").map(line => `-${line}`) : []).concat(after ? after.split("\n").map(line => `+${line}`) : []).join("\n") });
    }
    for (const section of sections) {
      if (!files.has(section.path) && files.size >= TURN_DIFF_LIMITS.files) { limited = true; break outer; }
      const history = files.get(section.path) ?? [];
      for (const patch of patches(section.diff)) {
        const previous = history.findLast(p => p.location === patch.location && p.after === patch.before);
        if (previous) {
          previous.after = patch.after;
          previous.text = (previous.before ? previous.before.split("\n").map(line => `-${line}`) : []).concat(patch.after ? patch.after.split("\n").map(line => `+${line}`) : []).join("\n");
        }
        else history.push(patch);
      }
      files.set(section.path, history);
    }
  }
  return { limited, files: [...files].flatMap(([path, history]) => {
    const diff = history.filter(p => p.before !== p.after).map(p => p.text).join("\n");
    if (!diff) return [];
    const lines = diff.split("\n");
    return [{ path, diff, additions: lines.filter(l => l.startsWith("+")).length, removals: lines.filter(l => l.startsWith("-")).length }];
  }) };
}

/** Work after the final answer folds only once it settled without failing, as T3's trailing activity does. */
function unsettledOrFailed(entry: ActivityEntry): boolean {
  if (entry.kind === "tool") return !entry.block.result || !!entry.running || !!entry.block.result.is_error;
  if (entry.kind === "detail") return !!entry.error || !!entry.active;
  const body = entry.item.body;
  return entry.change?.outcome === "failed" || (body.kind === "bash" && body.exit_code !== 0) || (body.kind === "tool_result" && body.is_error);
}

/** Stays out of the fold: an approval still waiting for the user's decision, or unsettled or failed work after the final answer. */
function keeps(entry: ActivityEntry, trailing: boolean): boolean {
  return (entry.kind === "item" && entry.change?.outcome === "awaiting") || (trailing && unsettledOrFailed(entry));
}

function unsettledReceipt(row: GroupedConversationRow): boolean {
  const receipt = row.kind === "message" ? row.annotation?.receipt : undefined;
  return receipt === "sending" || receipt === "partial" || receipt === "failed";
}

/** A child that is still working outlives its launching turn; its card stays out of the fold until it ends (T3). */
function liveCard(row: SubagentRow): boolean {
  return row.agents.some(subagentIsLive);
}

/** An assistant text row, unless its item's stream was cut off (`cut`): its fragments no longer say so themselves. */
const answerText = (row: GroupedConversationRow, cut: ReadonlySet<string>) => row.kind === "message" && row.item.body.kind === "assistant" && !row.annotation && !row.item.body.aborted && !cut.has(row.item.id);

/**
 * The final answer: every text fragment of the last assistant item after its
 * last tool call, wherever cards were inserted between them. Fragment ids are
 * `item:block:part` (`item:block` for an image), so the block comes from the
 * id, never from adjacency. The item's thinking and advisories fold. A reply
 * cut off mid-stream is no answer, as T3 hides an attempt's unfinished reply.
 */
function answerRows(rows: GroupedConversationRow[], lastTool: ReadonlyMap<string, number>, cut: ReadonlySet<string>): Set<string> {
  const answer = new Set<string>();
  const final = rows.findLast(row => answerText(row, cut));
  if (final?.kind !== "message") return answer;
  const owner = `${final.item.id}:`, after = lastTool.get(final.item.id) ?? -1;
  for (const row of rows) {
    if (row.kind === "message" && row.item.id === final.item.id && answerText(row, cut) && Number(row.id.slice(owner.length).split(":")[0]) > after) answer.add(row.id);
  }
  return answer;
}

/**
 * The agent's reply to a steer (#191): its response's text before the first tool call, whose
 * block index `direct` holds per assistant item. Mid-turn guidance answers a steer and then works on,
 * so the reply is never the final answer; it stays out of the fold.
 */
function directReply(row: GroupedConversationRow, direct: ReadonlyMap<string, number>, cut: ReadonlySet<string>): boolean {
  if (row.kind !== "message" || !answerText(row, cut)) return false;
  const limit = direct.get(row.item.id);
  return limit !== undefined && Number(row.id.slice(row.item.id.length + 1).split(":")[0]) < limit;
}

/**
 * Whether a finished turn's row goes into its Worked for… history (noli#330,
 * T3 `deriveTurnFolds`). Only the final answer and the reply to a steer are
 * outside it, with these exceptions: the user's own messages, questions and
 * approvals still waiting for an answer or answered (T3 keeps an answered
 * question, MessagesTimeline.logic.ts:1152), delivered files and observed task
 * changes (T3 likewise never folds rendered output or notifications), live
 * sub-agent cards, and work after the final answer that is still running or failed.
 */
function folds(row: GroupedConversationRow, trailing: boolean, keptLogs: ReadonlySet<string>): boolean {
  switch (row.kind) {
    case "activity": return row.log ? !keptLogs.has(row.log.id) : !row.entries.some(entry => keeps(entry, trailing));
    case "exchange": return !(trailing && row.messages.some(unsettledReceipt));
    case "subagents": return !liveCard(row);
    case "draft": return false;
    case "message": {
      const body = row.item.body;
      if (row.annotation?.kind === "origin" || body.kind === "prompt" || body.kind === "user_message") return false;
      if (body.kind === "input") return body.state !== "live" && body.state !== "answered";
      // A failed or stopped turn never folds, so its end card is never in one.
      if (body.kind === "attachment" || body.kind === "task_snapshot" || body.kind === "turn_ended") return false;
      return !(trailing && unsettledReceipt(row));
    }
  }
}

/**
 * The rows from one prompt to the next and everything derived from them. A
 * segment is derived again on its own when one of its sub-agent cards
 * changes. `item` and `row` index its prompt (0 for the first segment, whose
 * records may precede any prompt), `ms` is the prompt's time (where a new
 * card is looked for), `index` its place among the segments, `cards` the
 * ids of the cards it holds (`subagentCards` ids), `running` whether a run
 * was going when its prompt arrived (where deriving it alone starts), and
 * `terminal` its finished turns' answer rows.
 */
type Segment = { index: number; item: number; row: number; ms: number; prompt: string | null; running: boolean; folds: TurnFold[]; files: Map<string, TurnFiles>; cards: Set<string>; terminal: Set<string> };

/** Durable-only cooperative pass. Live deltas never rescan historical turns. */
export function* deriveTurnPresentation(rows: GroupedConversationRow[], items: ConversationItem[]): Generator<void, TurnPresentation> {
  return present(yield* derive(rows, items));
}

function present(segments: readonly Segment[]): TurnPresentation {
  return {
    folds: new Map(segments.flatMap(segment => segment.folds.map(fold => [fold.id, fold] as const))),
    files: new Map(segments.flatMap(segment => [...segment.files])),
    terminal: new Set(segments.flatMap(segment => [...segment.terminal])),
  };
}

function* derive(rows: GroupedConversationRow[], items: ConversationItem[], runningBefore = false): Generator<void, Segment[]> {
  // `stays`: stopped mid-stream or failed, so it never folds. `erred`: its latest assistant message failed; `cutOff`: it was cut off mid-stream; `stopped`: the user stopped it.
  type Turn = { id: string; root: string; segment: Segment; kind: TurnFoldKind; cause?: TurnFoldCause; start: number; end: number; ended: boolean; stays: boolean; erred: boolean; cutOff: boolean; stopped: boolean; entries: ActivityEntry[]; rows: GroupedConversationRow[] };
  const turns = new Map<string, Turn>(), ids = new Map<string, Turn>();
  const segments: Segment[] = [{ index: 0, item: 0, row: 0, ms: -Infinity, prompt: null, running: runningBefore, folds: [], files: new Map(), cards: new Set(), terminal: new Set() }];
  const prompts = new Map<string, Segment>();
  // The block index of each assistant item's last tool call: its answer text comes after it.
  const lastTool = new Map<string, number>();
  // Assistant items whose stream was cut off: their text is no answer.
  const cut = new Set<string>();
  // The block index of the first tool call in each assistant item of a steer's reply: its text before it stays unfolded.
  const direct = new Map<string, number>();
  // Whether the running response is a steer's, before its first tool call.
  let replying = false;
  let scope = "imported", activeTurnId = "imported", attempt = 0, processed = 0, running = runningBefore;
  let previous: Turn | undefined;
  // The current segment's turns; the next message from the user ends those still running.
  let open: Turn[] = [];
  // The latest message from the user, until its response ends: a turn starts at its message (T3's start
  // boundary). Every turn created for the response takes its time and kind, whatever turn id or binding its
  // records carry: Noli tags a steer with its own turn, a task snapshot with none and the agent's output with
  // its consumed prompt's turn, so the first record need not be the response's.
  let opening: ConversationItem | undefined, openingKind: TurnFoldKind = "worked", seated = false;
  const take = (item: ConversationItem, root: string, opens: boolean) => {
    const key = `${root}:${attempt}`;
    let turn = turns.get(key);
    if (!turn) {
      turn = { id: key, root, segment: segments.at(-1)!, kind: "worked", start: item.created_ms, end: item.created_ms, ended: false, stays: false, erred: false, cutOff: false, stopped: false, rows: [], entries: [] };
      turns.set(key, turn); open.push(turn);
      if (opening && opens) { turn.start = Math.min(turn.start, opening.created_ms); turn.kind = openingKind; }
    }
    if (opens && opening && !seated) { ids.set(opening.id, turn); seated = true; }
    return turn;
  };
  // A message no record followed is a turn of its own.
  const alone = () => { if (opening && !seated) take(opening, `${opening.binding_id}:${opening.turn_id ?? activeTurnId}:${scope}`, true); };
  for (let position = 0; position < items.length; position++) {
    if (++processed % 128 === 0) yield;
    const item = items[position]!;
    if (startsTurn(item, running)) {
      // A steer splits its run: T3 folds the work after it as "Continued for…" (apps/web/src/components/chat/
      // MessagesTimeline.logic.ts:1064-1075, :1206-1222). A prompt or follow-up starts a response (:917-922).
      // A message the agent took mid-run without a delivery (native history) can only have been a steer.
      const steer = running && (item.body.kind !== "prompt" || item.body.delivery === "steer");
      alone();
      // The running turn ends here, its last reply its answer, as if it had ended
      // (noli#337). An error the agent never recovered from leaves it failed. An
      // attempt cut off mid-stream with no answer after it was abandoned: a
      // superseded attempt, "Cut off by a steer" when a steer did it
      // (T3 MessagesTimeline.logic.ts:753-833, :1638-1643; MessagesTimeline.tsx:1360-1380).
      for (const turn of open) if (!turn.ended) {
        turn.ended = true; turn.stays = turn.erred;
        if (turn.cutOff) { turn.kind = "superseded"; if (steer) turn.cause = "steer"; }
      }
      if (position) segments.push({ index: segments.length, item: position, row: -1, ms: item.created_ms, prompt: item.id, running, folds: [], files: new Map(), cards: new Set(), terminal: new Set() });
      else segments[0]!.prompt = item.id;
      open = []; opening = item; openingKind = steer ? "continued" : "worked"; seated = false; previous = undefined; running = true; replying = steer;
      scope = item.id; activeTurnId = item.turn_id ?? "imported"; attempt = 0;
      prompts.set(item.id, segments.at(-1)!);
      continue;
    }
    const root = `${item.binding_id}:${item.turn_id ?? activeTurnId}:${scope}`;
    // OMP records a stopped stream's aborted message right after the turn's end: it belongs to the turn it ended.
    const late = lateAbort(items, position) && !!previous?.stopped;
    // A steer or follow-up still waiting to be taken belongs to the running turn.
    const waiting = item.body.kind === "prompt";
    const turn = late ? previous! : take(item, waiting && previous ? previous.root : root, !waiting);
    turn.end = Math.max(turn.end, item.created_ms);
    ids.set(item.id, turn);
    if (item.body.kind === "assistant") {
      // A retry after an error stays in its turn, as T3 keeps a run's attempts in one fold.
      turn.erred = !!item.body.error && !item.body.aborted;
      turn.cutOff = item.body.aborted;
      if (item.body.aborted) cut.add(item.id);
      // A failed attempt's partial text is no reply, as a cut-off one is not: its retry's text is.
      if (replying && !item.body.error) {
        const tool = item.body.blocks.findIndex(block => block.type === "tool_call");
        direct.set(item.id, tool < 0 ? Infinity : tool);
        if (tool >= 0) replying = false;
      }
      item.body.blocks.forEach((block, index) => {
        ids.set(`${item.id}:${index}`, turn); ids.set(`${item.id}:${index}:0`, turn);
        if (block.type === "tool_call") { ids.set(`tool:${block.call_id}`, turn); lastTool.set(item.id, index); }
      });
    }
    if (item.body.kind === "turn_ended") {
      turn.ended = true; attempt++; replying = false;
      // T3 never folds a failed run (MessagesTimeline.logic.ts:988-999). A stop folds as "You stopped after…"
      // (:1170-1190) only if it cut nothing off (:1012-1023); a stopped stream's aborted message may still follow,
      // so that is decided over the whole turn, below.
      if (item.body.end === "failed") turn.stays = true;
      else if (item.body.end === "interrupted") { turn.stopped = true; turn.kind = "stopped"; }
      // A run that ended by itself after its stream broke off was abandoned to an error.
      else if (turn.cutOff) { turn.kind = "superseded"; turn.cause = "error"; }
      // The response ended: what follows before the next message is another attempt, timed by itself.
      opening = undefined;
    }
    if (item.body.kind === "assistant" && !late) running = true;
    else if (item.body.kind === "turn_ended") running = false;
    previous = turn;
  }
  alone();
  let preceding: Turn | undefined, current = segments[0]!;
  const logTurns = new Map<string, Turn | undefined>();
  // A detail's id extends its item's with block and part indexes (an advisory's `item:1:2`, a marker's `item:0`).
  const entryTurn = (id: string) => {
    let key = id, turn = ids.get(key);
    while (!turn && key.includes(":")) { key = key.slice(0, key.lastIndexOf(":")); turn = ids.get(key); }
    return turn;
  };
  for (let index = 0; index < rows.length; index++) {
    if (++processed % 128 === 0) yield;
    const row = rows[index]!;
    const prompt = row.kind === "message" ? prompts.get(row.item.id) : undefined;
    if (prompt && prompt.row < 0) { prompt.row = index; current = prompt; }
    // A card belongs to the segment it sits in, which a change to it derives again. Merged launches hold several.
    if (row.kind === "subagents") for (const id of row.notification ? [row.id] : row.agents.map(agent => `subagent:${agent.id}`)) current.cards.add(id);
    // A continued log row belongs to the turn of its log's first entry, like the whole log did.
    const turn = row.kind === "message" ? ids.get(row.id) ?? ids.get(row.item.id)
      : row.kind === "activity" ? (row.log && row.log.start > 0 ? logTurns.get(row.log.id) : entryTurn(row.entries[0]?.id ?? ""))
      : row.kind === "exchange" ? ids.get(row.messages[0]?.item.id ?? "") : preceding;
    if (row.kind === "activity" && row.log?.start === 0) logTurns.set(row.log.id, turn);
    if (!turn) continue;
    preceding = turn;
    turn.rows.push(row);
    if (row.kind === "activity") for (const entry of row.entries) {
      if (++processed % 128 === 0) yield;
      if (turn.entries.length <= TURN_DIFF_LIMITS.entries) turn.entries.push(entry);
    }
  }
  // A prompt without its own row starts no segment: its turns join the segment before it.
  const owners = new Map<Segment, Segment>();
  let kept = segments[0]!;
  for (const segment of segments) { if (segment.row >= 0) kept = segment; owners.set(segment, kept); }
  const fileTurns = new Map<string, { entries: ActivityEntry[]; final?: string; segment: Segment }>();
  for (const turn of turns.values()) {
    if (++processed % 128 === 0) yield;
    if (!turn.ended) continue;
    const segment = owners.get(turn.segment)!;
    const answer = turn.kind === "superseded" ? new Set<string>() : answerRows(turn.rows, lastTool, cut);
    const final = turn.rows.findLast(row => answer.has(row.id));
    if (final) segment.terminal.add(final.id);
    const fileTurn = fileTurns.get(turn.root) ?? { entries: [], segment };
    for (const entry of turn.entries) if (fileTurn.entries.length <= TURN_DIFF_LIMITS.entries) fileTurn.entries.push(entry);
    if (final) fileTurn.final = final.id;
    fileTurns.set(turn.root, fileTurn);
    // A stopped turn folds only with a complete answer and nothing cut off, whether the aborted message came before its end or after.
    if (turn.stays || (turn.stopped && (turn.cutOff || !final))) continue;
    // Without a final answer nothing trails it: everything folds, as in T3.
    const last = final ? turn.rows.lastIndexOf(final) : turn.rows.length;
    // A bounded log folds as one log: one entry that stays out keeps all of it visible (#326).
    const keptLogs = new Set<string>();
    turn.rows.forEach((row, index) => { if (row.kind === "activity" && row.log && row.entries.some(entry => keeps(entry, index > last))) keptLogs.add(row.log.id); });
    // A steer's reply reads right under the steer: the disclosure opens after its last row, whatever folds before it.
    const hidden: GroupedConversationRow[] = [];
    let anchor: GroupedConversationRow | undefined;
    turn.rows.forEach((row, index) => {
      if (directReply(row, direct, cut)) anchor = undefined;
      else if (!answer.has(row.id) && folds(row, index > last, keptLogs)) { hidden.push(row); anchor ??= row; }
    });
    // Dividers alone (a compaction, a model change) are not work worth a disclosure.
    if (!hidden.some(row => !(row.kind === "message" && (row.item.body.kind === "compaction" || row.item.body.kind === "marker")))) continue;
    segment.folds.push({ id: turn.id, kind: turn.kind, ...(turn.cause ? { cause: turn.cause } : {}), startedMs: turn.start, elapsedMs: Math.max(0, turn.end - turn.start), anchor: (anchor ?? hidden[0]!).id, rows: new Set(hidden.map(row => row.id)) });
  }
  for (const turn of fileTurns.values()) {
    yield;
    if (!turn.final) continue;
    const files = turnFiles(turn.entries);
    if (files.files.length || files.limited) turn.segment.files.set(turn.final, files);
  }
  const placed = segments.filter(segment => segment.row >= 0);
  placed.forEach((segment, index) => { segment.index = index; });
  return placed;
}

/** Whether the row at `at` opens `segment`: its prompt's row, or row 0 for the first segment. */
function opens(rows: GroupedConversationRow[], at: number, segment: Segment): boolean {
  if (segment.index === 0) return at === 0;
  const row = rows[at];
  return row?.kind === "message" && row.item.id === segment.prompt;
}

/**
 * An aborted assistant message right after a stop, from the response that was stopped: OMP records the stopped
 * stream once the turn has ended. It must carry the stop's binding and turn; a record without a turn id is judged
 * by adjacency alone. A message from another response (a prompt sent while the stopped one ran) is its own.
 */
function lateAbort(items: readonly ConversationItem[], index: number): boolean {
  const item = items[index]!, stop = items[index - 1];
  if (item.body.kind !== "assistant" || !item.body.aborted || stop?.body.kind !== "turn_ended" || stop.body.end !== "interrupted") return false;
  return item.binding_id === stop.binding_id && (item.turn_id == null || stop.turn_id == null || item.turn_id === stop.turn_id);
}

/** Whether appended items start or end a turn, and whether the last turn is running after them. */
function* advance(items: ConversationItem[], from: number, running: boolean): Generator<void, { changed: boolean; running: boolean }> {
  let changed = false;
  for (let index = from; index < items.length; index++) {
    if (index % 128 === 0) yield;
    const body = items[index]!.body;
    const boundary = startsTurn(items[index]!, running);
    // A late aborted message joins the stopped turn and starts no run.
    const late = lateAbort(items, index);
    if (boundary || body.kind === "turn_ended" || late) changed = true;
    if (boundary || (body.kind === "assistant" && !late)) running = true;
    else if (body.kind === "turn_ended") running = false;
  }
  return { changed, running };
}

/** A projection's changes, applied only once its cooperative work has finished. */
type Update = { running: boolean; replaced: Map<Segment, { segment: Segment; delta: number }>; tail: Segment[] | null };

/**
 * A fold's label in T3's words, without counts (apps/web/src/components/chat/MessagesTimeline.logic.ts:1184-1190
 * "Worked for" and "You stopped after", :1221 "Continued for", :1643 "Superseded attempt"), timed by `formatDuration`.
 */
export function foldLabel(fold: Pick<TurnFold, "kind" | "elapsedMs">): string {
  const duration = formatDuration(fold.elapsedMs);
  switch (fold.kind) {
    case "worked": return `Worked for ${duration}`;
    case "continued": return `Continued for ${duration}`;
    case "stopped": return `You stopped after ${duration}`;
    case "superseded": return "Superseded attempt";
  }
}

/** A superseded attempt's muted detail, or null: T3's "Cut off by a steer" (MessagesTimeline.tsx:1377), or "Stopped after an error". */
export function foldCause(fold: Pick<TurnFold, "cause">): string | null {
  return fold.cause === "steer" ? "Cut off by a steer" : fold.cause === "error" ? "Stopped after an error" : null;
}

/**
 * Closed turns are immutable on append; only the current prompt's segment is
 * revisited. Sub-agent cards are the exception: a child can start or stop, and
 * restored metadata can add a card, without a new record. The caller passes
 * the cards' placement and liveness (`subagentCards`); progress alone changes
 * neither, so it costs a comparison of the roster and reads no rows. A changed
 * card's segment comes from the segment that held it, or, for a new or moved
 * card, from a binary search over the prompts' times. Only those segments'
 * rows are read and derived again. A card that turns out to sit elsewhere
 * (out-of-order times) is caught and the whole conversation derived instead.
 */
export class TurnPresentationProjector {
  private key = "";
  private length = 0;
  private running = false;
  private last: ConversationItem | undefined;
  private cards: ReadonlyMap<string, SubagentCard> = new Map();
  private owners = new Map<string, Segment>();
  private segments: Segment[] = [];
  private result: TurnPresentation = { folds: new Map(), files: new Map(), terminal: new Set() };

  /**
   * `cards`: `subagentCards` for the roster and notifications the rows' cards were inserted from.
   * After the first projection, the result's maps are updated in place, only for the turns that
   * changed; each change returns a new result object holding them, so a consumer re-reads on identity.
   */
  *project(rows: GroupedConversationRow[], items: ConversationItem[], key: string, cards: ReadonlyMap<string, SubagentCard>): Generator<void, TurnPresentation> {
    const incremental = key === this.key && this.segments.length > 0 && items.length >= this.length && (!this.length || items[this.length - 1] === this.last);
    const update = incremental ? yield* this.update(rows, items, cards) : null;
    let segments = this.segments, owners = this.owners, result = this.result, running: boolean;
    if (update) {
      running = update.running;
      // Commit only after all cooperative work finishes. A cancelled pass changes nothing.
      if (update.replaced.size || update.tail) {
        const folds = result.folds as Map<string, TurnFold>, files = result.files as Map<string, TurnFiles>, terminal = result.terminal as Set<string>;
        // Swap one segment's cards, folds, changed files and answers for its replacements'; nothing else is visited.
        const move = (from: Segment, to: Segment[]) => {
          for (const id of from.cards) if (owners.get(id) === from) owners.delete(id);
          for (const fold of from.folds) if (folds.get(fold.id) === fold) folds.delete(fold.id);
          for (const [id, value] of from.files) if (files.get(id) === value) files.delete(id);
          for (const id of from.terminal) terminal.delete(id);
          for (const segment of to) {
            for (const id of segment.cards) owners.set(id, segment);
            for (const fold of segment.folds) folds.set(fold.id, fold);
            for (const [id, value] of segment.files) files.set(id, value);
            for (const id of segment.terminal) terminal.add(id);
          }
        };
        // From the first changed segment on: changed ones are swapped in (already placed), and the
        // later ones move by the rows the cards before them added or removed. They keep their identity for `owners`.
        const replaced = [...update.replaced].sort(([a], [b]) => a.index - b.index);
        let moved = 0, next = 0;
        for (let index = replaced[0]?.[0].index ?? segments.length; index < segments.length; index++) {
          if (!moved && next === replaced.length) break;
          const change = replaced[next]?.[0] === segments[index] ? replaced[next++]![1] : undefined;
          if (change) { move(segments[index]!, [change.segment]); segments[index] = change.segment; moved += change.delta; }
          else segments[index]!.row += moved;
        }
        const tail = segments.at(-1)!;
        if (update.tail) { move(tail, update.tail); segments.splice(-1, 1, ...update.tail); }
        result = { folds, files, terminal };
      }
    } else {
      ({ running } = yield* advance(items, 0, false));
      segments = yield* derive(rows, items);
      owners = new Map(segments.flatMap(segment => [...segment.cards].map(id => [id, segment] as const)));
      result = present(segments);
      this.fallbacks += incremental ? 1 : 0;
    }
    this.key = key; this.length = items.length; this.last = items.at(-1);
    this.segments = segments; this.owners = owners; this.result = result;
    this.running = running; this.cards = cards;
    return result;
  }

  /** How many incremental projections had to derive the whole conversation instead: a card was not where its time put it. */
  fallbacks = 0;

  /** The segment a card created at `ms` is inserted into: the last whose prompt came before it. */
  private ownerAt(ms: number): Segment {
    let low = 0, high = this.segments.length - 1;
    while (low < high) {
      const middle = (low + high + 1) >> 1;
      if (this.segments[middle]!.ms < ms) low = middle; else high = middle - 1;
    }
    return this.segments[low]!;
  }

  /** The appended items and changed cards' segments, or null when only a full derivation is right. */
  private *update(rows: GroupedConversationRow[], items: ConversationItem[], cards: ReadonlyMap<string, SubagentCard>): Generator<void, Update | null> {
    const segments = this.segments, tail = segments.at(-1)!;
    const dirty = new Set<Segment>(), placed: string[] = [], gone: string[] = [];
    for (const [id, card] of cards) {
      const was = this.cards.get(id);
      if (was && was.live === card.live && was.createdMs === card.createdMs) continue;
      const owner = this.owners.get(id);
      if (owner) dirty.add(owner);
      if (!owner || was?.createdMs !== card.createdMs) { dirty.add(this.ownerAt(card.createdMs)); placed.push(id); }
    }
    for (const id of this.cards.keys()) if (!cards.has(id)) { gone.push(id); const owner = this.owners.get(id); if (owner) dirty.add(owner); }
    let { changed, running } = yield* advance(items, this.length, this.running);
    if (dirty.has(tail)) changed = true;
    const replaced = new Map<Segment, { segment: Segment; delta: number }>();
    let shift = 0;
    for (const segment of [...dirty].filter(segment => segment !== tail).sort((a, b) => a.index - b.index)) {
      // Earlier changed segments moved this one by `shift` rows; its own cards may grow or shrink it.
      const start = segment.row + shift, following = segments[segment.index + 1]!;
      if (!opens(rows, start, segment)) return null;
      let end = start + 1;
      while (end < rows.length && !opens(rows, end, following)) { if ((end - start) % 128 === 0) yield; end++; }
      if (end === rows.length) return null;
      // Through the next prompt, which ends this segment's unfinished turn as in a full derivation.
      const [fresh] = yield* derive(rows.slice(start, end + 1), items.slice(segment.item, following.item + 1), segment.running);
      const delta = end - start - (following.row - segment.row);
      replaced.set(segment, { segment: { ...fresh!, index: segment.index, item: segment.item, row: start, ms: segment.ms, prompt: segment.prompt }, delta });
      shift += delta;
    }
    let derived: Segment[] | null = null;
    const tailRow = tail.row + shift;
    // A new, moved or removed card must be where it was looked for, and the latest prompt where the shifts put it.
    if ((changed || placed.length || gone.length) && !opens(rows, tailRow, tail)) return null;
    if (changed) {
      derived = (yield* derive(rows.slice(tailRow), items.slice(tail.item), tail.running)).map(segment => segment.index === 0
        ? { ...segment, index: tail.index, item: tail.item, row: tailRow, ms: tail.ms, prompt: tail.prompt }
        : { ...segment, index: segment.index + tail.index, item: segment.item + tail.item, row: segment.row + tailRow });
    }
    const touched = [...[...replaced.values()].map(next => next.segment), ...(derived ?? [])];
    if (placed.some(id => !touched.some(segment => segment.cards.has(id))) || gone.some(id => touched.some(segment => segment.cards.has(id)))) return null;
    return { running, replaced, tail: derived };
  }
}
