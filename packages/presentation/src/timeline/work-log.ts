import type { ActivityEntry } from "./activity";
import { activityCategory, activityLine, activityPreview, isForgeChangeEntry, toolAction, type ToolAction } from "./activity-category";
import { commandDisplayText, commandProgramName } from "./command-label/command-label";
import type { StatusKind } from "./status";
import { toolActivity, toolSentence } from "./wording";

// T3 Code's work log (defb7e6e), in Noli's tool vocabulary (spec 3.4):
// grouping and rows from apps/web/src/components/chat/MessagesTimeline.logic.ts:1669-1815,
// summaries from packages/client-runtime/src/work-log/presentation.ts:549-735,
// labels from MessagesTimeline.logic.ts:92-174 and 229-261.

/** What a work group's header shows: one action's icon, the effort brain for thoughts only, or `layers` for a mix. */
export type WorkLogKind = ToolAction | "thought" | "mixed";

/**
 * One work log as a timeline row (see `mergeWorkLogs`). A long log keeps the
 * bounded parts the projection split it into (#326), so a live change to its
 * last part reads and copies only that part; nothing flattens the log.
 */
export type WorkLogRow = { id: string; kind: "worklog"; parts: readonly (readonly ActivityEntry[])[]; foldedTurn?: boolean };

/**
 * One row of a work log (T3 `MessagesTimeline.logic.ts:1721-1815`): a group
 * with one visible tool is a single row; anything else is a group header with
 * a summary, closed by default. A single row's id is its entry's; a group's
 * is `group:` and its first entry's id, so it stays put while entries append.
 * A group keeps its entries in their bounded parts, for windowing its open list.
 */
export type WorkLogItem =
  | { kind: "single"; id: string; entry: ActivityEntry; label: string; failed: boolean }
  | { kind: "group"; id: string; parts: readonly (readonly ActivityEntry[])[]; summary: string; icon: WorkLogKind; failed: boolean };

/**
 * How an entry takes part in a group: a tool counts and can fail; an update
 * (advisory, coordination) counts; a thought is summarised only when nothing
 * else is; a note shows only in the open list; an empty thought not at all.
 */
type Role = "tool" | "update" | "thought" | "note" | "hidden";
type Facts = { role: Role; action: ToolAction; bucket: Bucket; status: StatusKind | null; source: string | null; paths: readonly string[]; agents: number };
/** Summary buckets: the actions, plus the to-do list, whose sentence differs from other updates'. */
type Bucket = ToolAction | "todo";

const record = (value: unknown): Record<string, unknown> => value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
const text = (value: unknown) => typeof value === "string" ? value.trim() : "";

/** Paths an edit names: `path`/`file_path`, per-file previews, hashline headers and patch file lines. */
function changedPaths(args: unknown): string[] {
  const a = record(args);
  const paths = new Set<string>();
  for (const value of [a.path, a.file_path]) if (text(value)) paths.add(text(value));
  if (Array.isArray(a.perFileDiffPreview)) for (const file of a.perFileDiffPreview) if (text(record(file).path)) paths.add(text(record(file).path));
  for (const source of [a.input, a.patch]) {
    if (typeof source !== "string") continue;
    for (const match of source.matchAll(/^\[([^\n\]#]+?)(?:#[A-Fa-f0-9]+)?\]\s*$/gm)) paths.add(match[1]!.trim());
    for (const match of source.matchAll(/^\*\*\* (?:Add|Update|Delete) File: (.+)$/gm)) paths.add(match[1]!.trim());
  }
  return [...paths];
}

const facts = new WeakMap<ActivityEntry, Facts>();
/** What one entry contributes to its group, computed once per entry object. */
function factsOf(entry: ActivityEntry): Facts {
  let known = facts.get(entry);
  if (known) return known;
  const action = toolAction(entry);
  const category = activityCategory(entry);
  const role: Role = category === "thinking" ? (entry.kind === "detail" && entry.text.trim() ? "thought" : "hidden")
    : category === "advisor" || category === "coordination" ? "update"
    : category === "notes" ? "note" : "tool";
  const name = entry.kind === "tool" ? entry.block.name : entry.kind === "item" && entry.item.body.kind === "tool_result" ? entry.item.body.tool : "";
  const args = entry.kind === "tool" ? entry.block.arguments : null;
  const tasks = record(args).tasks;
  known = {
    role, action,
    bucket: action === "update" && name.split(/[.:/]/).at(-1) === "todo" ? "todo" : action,
    status: role === "tool" ? activityLine(entry).status : null,
    source: /^mcp__(.+?)__/.exec(name)?.[1] ?? null,
    paths: action === "edit" ? changedPaths(args) : [],
    agents: Array.isArray(tasks) && tasks.length ? tasks.length : 1,
  };
  facts.set(entry, known);
  return known;
}

const plural = (count: number, one: string, many: string) => `${count} ${count === 1 ? one : many}`;
/** T3's `toolGroupActionLabel` (presentation.ts:549-584), with Noli's own actions. */
function bucketLabel(bucket: Bucket, count: number): string {
  switch (bucket) {
    case "read": return `Read ${plural(count, "file", "files")}`;
    case "edit": return `Changed ${plural(count, "file", "files")}`;
    case "command": return `Ran ${plural(count, "command", "commands")}`;
    case "code-search": return `Searched code ${plural(count, "time", "times")}`;
    case "search": return `Searched the web ${plural(count, "time", "times")}`;
    case "delegate": return `Started ${plural(count, "sub-agent", "sub-agents")}`;
    case "skill": return `Read ${plural(count, "skill", "skills")}`;
    case "memory": return `Used memory ${plural(count, "time", "times")}`;
    case "wait": return `Waited ${plural(count, "time", "times")}`;
    case "todo": return count === 1 ? "Updated the to-do list" : `Updated the to-do list ${count} times`;
    case "update": return `Received ${plural(count, "update", "updates")}`;
    case "forge": return `Proposed ${plural(count, "forge change", "forge changes")}`;
    case "other": return `Used ${plural(count, "tool", "tools")}`;
  }
}
/** T3's `summaryActionPriority` (presentation.ts:609-649): mutations first, other tools and updates last. */
function priority(bucket: Bucket): number {
  return bucket === "command" || bucket === "edit" || bucket === "delegate" || bucket === "forge" ? 0
    : bucket === "other" || bucket === "update" || bucket === "todo" ? 2 : 1;
}
/** "a", "a and b", "a, b, and c". */
function series(parts: readonly string[]): string {
  return parts.length < 3 ? parts.join(" and ") : `${parts.slice(0, -1).join(", ")}, and ${parts.at(-1)}`;
}

type BucketTally = { entries: number; count: number };
/**
 * What a run of entries adds up to, for a summary and the live row. Tallied
 * once per bounded part and added up part by part, so a log whose last part
 * changed reads only that part's entries again. Distinct edit paths aren't
 * added up this way; see `distinctPaths`.
 */
type Tally = {
  /** Summary buckets in first-seen order. */
  buckets: ReadonlyMap<Bucket, BucketTally>;
  sources: readonly string[];
  actions: ReadonlySet<ToolAction>;
  counted: number; sourced: number; thoughts: number; notes: number; visible: number;
  first: ActivityEntry | null;
  latestTool: ActivityEntry | null;
  latestRunning: ActivityEntry | null;
  latestThought: ActivityEntry | null;
};
const EMPTY: Tally = { buckets: new Map(), sources: [], actions: new Set(), counted: 0, sourced: 0, thoughts: 0, notes: 0, visible: 0, first: null, latestTool: null, latestRunning: null, latestThought: null };

const tallies = new WeakMap<readonly ActivityEntry[], Tally>();
/** Each run's distinct edit paths, kept once per array. */
const ownPaths = new WeakMap<readonly ActivityEntry[], ReadonlySet<string>>();
/** One run of entries' tally, read once per array. */
function tallyOf(entries: readonly ActivityEntry[]): Tally {
  let tally = tallies.get(entries);
  if (tally) return tally;
  const buckets = new Map<Bucket, { entries: number; count: number }>();
  const paths = new Set<string>();
  const sources: string[] = [];
  const actions = new Set<ToolAction>();
  tally = { ...EMPTY, buckets, sources, actions };
  for (const entry of entries) {
    const known = factsOf(entry);
    if (known.role === "hidden") continue;
    tally.visible++;
    tally.first ??= entry;
    if (known.role === "thought") { tally.thoughts++; tally.latestThought = entry; continue; }
    if (known.role === "note") { tally.notes++; continue; }
    tally.counted++;
    actions.add(known.action);
    if (known.role === "tool") {
      tally.latestTool = entry;
      if (known.status === "running" || known.status === "waiting") tally.latestRunning = entry;
    }
    if (known.source) {
      tally.sourced++;
      if (!sources.includes(known.source)) sources.push(known.source);
      continue;
    }
    let group = buckets.get(known.bucket);
    if (!group) buckets.set(known.bucket, group = { entries: 0, count: 0 });
    group.entries++;
    // An edit counts the distinct files it changed, or once without them; a spawn its agents.
    if (known.bucket === "edit" && known.paths.length) for (const path of known.paths) paths.add(path);
    else group.count += known.bucket === "delegate" ? known.agents : 1;
  }
  tallies.set(entries, tally);
  ownPaths.set(entries, paths);
  return tally;
}

/** Two consecutive tallies as one: `before`'s buckets keep their places. */
function add(before: Tally, after: Tally): Tally {
  const buckets = new Map(before.buckets);
  for (const [bucket, next] of after.buckets) {
    const known = buckets.get(bucket);
    buckets.set(bucket, known ? { entries: known.entries + next.entries, count: known.count + next.count } : next);
  }
  return {
    buckets,
    sources: [...before.sources, ...after.sources.filter(source => !before.sources.includes(source))],
    actions: new Set([...before.actions, ...after.actions]),
    counted: before.counted + after.counted, sourced: before.sourced + after.sourced, thoughts: before.thoughts + after.thoughts,
    notes: before.notes + after.notes, visible: before.visible + after.visible,
    first: before.first ?? after.first,
    latestTool: after.latestTool ?? before.latestTool,
    latestRunning: after.latestRunning ?? before.latestRunning,
    latestThought: after.latestThought ?? before.latestThought,
  };
}

// The running total through each part, keyed by the part and checked against
// the total before it: an unchanged prefix of parts is never added up again.
const totals = new WeakMap<readonly ActivityEntry[], { before: Tally | null; total: Tally }>();
/** The tally of a log's parts in order. */
function tallyParts(parts: readonly (readonly ActivityEntry[])[]): Tally {
  let total: Tally | null = null;
  for (const part of parts) {
    const known = totals.get(part);
    if (known && known.before === total) { total = known.total; continue; }
    const next: Tally = total ? add(total, tallyOf(part)) : tallyOf(part);
    totals.set(part, { before: total, total: next });
    total = next;
  }
  return total ?? EMPTY;
}

/**
 * Distinct changed paths across a log's parts, kept per log (by its first
 * part) as an index of each path to the part that first named it. A new list
 * of parts sharing a prefix with the last one rolls back only the parts after
 * it and adds the new ones, so an update to the last part costs that part, and
 * the index holds each distinct path once.
 */
const pathIndexes = new WeakMap<readonly ActivityEntry[], { parts: (readonly ActivityEntry[])[]; first: Map<string, number> }>();
function distinctPaths(parts: readonly (readonly ActivityEntry[])[]): number {
  const key = parts[0];
  if (!key) return 0;
  let index = pathIndexes.get(key);
  if (!index) pathIndexes.set(key, index = { parts: [], first: new Map() });
  let same = 0;
  while (same < index.parts.length && same < parts.length && index.parts[same] === parts[same]) same++;
  for (let at = index.parts.length - 1; at >= same; at--) {
    for (const path of ownPaths.get(index.parts[at]!) ?? []) if (index.first.get(path) === at) index.first.delete(path);
  }
  index.parts.length = same;
  for (let at = same; at < parts.length; at++) {
    const part = parts[at]!;
    tallyOf(part);
    index.parts.push(part);
    for (const path of ownPaths.get(part)!) if (!index.first.has(path)) index.first.set(path, at);
  }
  return index.first.size;
}

/** A log's tally in T3's words (`summarizeToolGroup`, presentation.ts:651-735). */
function summarize(parts: readonly (readonly ActivityEntry[])[]): { summary: string; kind: WorkLogKind; failed: boolean } {
  const tally = tallyParts(parts);
  if (!tally.counted && tally.thoughts) return { summary: tally.thoughts === 1 ? "Thought" : `Thought (×${tally.thoughts})`, kind: "thought", failed: false };
  // Notes alone read as the updates they are.
  if (!tally.counted) return { summary: `Received ${plural(tally.notes, "update", "updates")}`, kind: "update", failed: false };
  const order = [...tally.buckets.keys()];
  const selected = [...tally.buckets].sort(([a], [b]) => priority(a) - priority(b) || order.indexOf(a) - order.indexOf(b)).slice(0, 2).sort(([a], [b]) => order.indexOf(a) - order.indexOf(b));
  const labels = selected.map(([bucket, group]) => bucketLabel(bucket, group.count + (bucket === "edit" ? distinctPaths(parts) : 0)));
  if (tally.sources.length) labels.unshift(`Used ${series(tally.sources)}`);
  const remaining = tally.counted - tally.sourced - selected.reduce((sum, [, group]) => sum + group.entries, 0);
  if (remaining > 0) labels.push(`Performed ${plural(remaining, "other action", "other actions")}`);
  return {
    summary: series(labels.map((label, index) => index ? label.charAt(0).toLowerCase() + label.slice(1) : label)),
    kind: tally.actions.size === 1 ? tally.actions.values().next().value! : "mixed",
    failed: !!tally.latestTool && factsOf(tally.latestTool).status === "failed",
  };
}

/** T3's `summarizeToolGroup` with Noli's tool vocabulary: "Read 3 files, ran 2 commands, and performed 1 other action". */
export function summarizeWorkGroup(entries: readonly ActivityEntry[]): { summary: string; kind: WorkLogKind; failed: boolean } {
  return summarize([entries]);
}

/**
 * What the live row of a work log stands for: its latest running tool, its
 * latest tool, and its latest thought with text. Read from the log's tallies,
 * so a long live log is not scanned again on each update.
 */
export function workLogLatest(source: readonly ActivityEntry[] | WorkLogRow): { running: ActivityEntry | null; tool: ActivityEntry | null; thought: ActivityEntry | null } {
  const tally = tallyParts(partsOf(source));
  return { running: tally.latestRunning, tool: tally.latestTool, thought: tally.latestThought };
}

const LIVE_VERB: Readonly<Record<StatusKind, string>> = { running: "Running", waiting: "Running", done: "Ran", unknown: "Ran", failed: "Failed", stopped: "Stopped" };

/** T3's `formatSearchToolLabel`: "Searched setTimeout in e2e", "Searched files *.ts in src". */
function searchLabel(tool: string, args: unknown): string | null {
  const a = record(args);
  const query = text(a.pattern) && tool !== "glob" && tool !== "find" ? text(a.pattern) : text(a.query) || text(a.q);
  const glob = text(a.glob) || (tool === "glob" || tool === "find" ? text(a.pattern) : "");
  const where = text(a.path) || text(a.cwd);
  // A glob tool given only a path searches for that pattern.
  if (!query && !glob && (tool === "glob" || tool === "find") && where) return `Searched files ${where}`;
  const target = where.split(/[\\/]/).findLast(part => part && part !== ".");
  if (query && target) return `Searched ${query} in ${target}`;
  if (glob && target) return `Searched files ${glob} in ${target}`;
  if (glob) return `Searched files ${glob}`;
  if (query) return `Searched ${query}`;
  return target ? `Searched in ${target}` : null;
}

/**
 * One entry's label in a work log: T3's factual label (spec 3.4, owner
 * decision), never the agent's intent, which the expanded details show. A
 * command reads as its text, a read as `Read path`, a search as T3's search
 * label and an edit as `path +N more`; a tool T3 has no label for reads as
 * what it does, from its name and status ("Used browser"). `live` words
 * commands by program in the present tense ("Running bun"); `expanded` names
 * a thought ("Thought") whose trace is open beneath it.
 */
export function workEntryLabel(entry: ActivityEntry, opts?: { expanded?: boolean; live?: boolean }): string {
  if (entry.kind === "detail") {
    if (activityCategory(entry) === "thinking") return (!opts?.expanded && activityPreview(entry)) || (entry.active ? "Thinking" : "Thought");
    return activityLine(entry).lead ?? activityPreview(entry);
  }
  if (isForgeChangeEntry(entry)) return entry.change.text;
  const line = activityLine(entry);
  const action = toolAction(entry);
  const command = entry.kind === "item" ? entry.item.body.kind === "bash" ? entry.item.body.command.trim() : "" : action === "command" ? text(record(entry.block.arguments).command) : "";
  // T3 shows the command without its shell wrapper (`commandDisplayText`) and, live, its program (`liveWorkEntryLabel`).
  if (command) return opts?.live ? `${LIVE_VERB[line.status ?? "unknown"]} ${commandProgramName(command) ?? "command"}` : commandDisplayText(command);
  // A separate tool result's line never carries an intent.
  if (entry.kind !== "tool") return line.text;
  const tool = entry.block.name.split(/[.:/]/).at(-1) ?? "";
  const args = record(entry.block.arguments);
  const path = text(args.path) || text(args.file_path);
  if (action === "read") return path ? `Read ${path}` : "Read file";
  const search = action === "code-search" || action === "search" ? searchLabel(tool, entry.block.arguments) : null;
  if (search) return search;
  const paths = factsOf(entry).paths;
  if (action === "edit" && paths.length) return paths.length === 1 ? paths[0]! : `${paths[0]} +${paths.length - 1} more`;
  // A device invocation (`write` to `xd://…`) names the device it used.
  const activity = action === "other" && tool === "write" && path.startsWith("xd://") ? `Using ${path}` : toolActivity(entry.block.name, entry.block.arguments);
  return toolSentence(activity, line.status ?? "unknown", entry.block.result?.interruption);
}

const partsOf = (source: readonly ActivityEntry[] | WorkLogRow): readonly (readonly ActivityEntry[])[] => "parts" in source ? source.parts : [source];

/** One log's rows: a single row for one visible tool, else one group. */
function itemsOf(parts: readonly (readonly ActivityEntry[])[]): WorkLogItem[] {
  const tally = tallyParts(parts);
  const only = tally.visible === 1 ? tally.first : null;
  if (!tally.visible) return [];
  if (only && factsOf(only).role === "tool") {
    // T3 names a lone edit by its summary ("Changed 2 files").
    const label = factsOf(only).action === "edit" ? summarizeWorkGroup([only]).summary : workEntryLabel(only);
    return [{ kind: "single", id: only.id, entry: only, label, failed: factsOf(only).status === "failed" }];
  }
  const { summary, kind, failed } = summarize(parts);
  // A lone thought, update or note keeps the header with its own words (T3 logic:1785-1797).
  return [{ kind: "group", id: `group:${parts[0]![0]!.id}`, parts, summary: only ? workEntryLabel(only) : summary, icon: kind, failed }];
}

// Entries are immutable and reused across live updates (see `activityLine`).
// A list or row seen before returns its items. A new list holding the same
// entries as the last one with the same first entry, or a new row holding the
// same parts, returns those items, so an unchanged group keeps its object and
// its rendered row. A changed log tallies only its changed parts again.
const bySource = new WeakMap<object, WorkLogItem[]>();
const byFirst = new WeakMap<object, { parts: readonly (readonly ActivityEntry[])[]; items: WorkLogItem[] }>();
/**
 * The rows of one work log: a run of activity entries, or a `WorkLogRow` from
 * `mergeWorkLogs`. Memoized per entry identity like `activityLine`.
 */
export function workLog(source: readonly ActivityEntry[] | WorkLogRow): WorkLogItem[] {
  let items = bySource.get(source);
  if (items) return items;
  const parts = partsOf(source);
  // A list is matched by its first entry; a row by its first part.
  const key = "parts" in source ? parts[0] : parts[0]?.[0];
  const previous = key && byFirst.get(key);
  const same = (a: readonly unknown[], b: readonly unknown[]) => a.length === b.length && a.every((value, index) => value === b[index]);
  if (previous && ("parts" in source ? same(previous.parts, parts) : same(previous.parts[0]!, parts[0]!))) items = previous.items;
  else {
    items = itemsOf(parts);
    if (key) byFirst.set(key, { parts, items });
  }
  bySource.set(source, items);
  return items;
}

/** T3's `liveThoughtLine` (presentation.ts:764-776): a thought's bold heading, else its first sentence, as plain text. */
export function thoughtLine(markdown: string): string {
  const heading = /^\s*\*\*([^*\r\n]+)\*\*[ \t]*\r?(?:\n|$)/.exec(markdown)?.[1];
  const plain = (heading ?? markdown)
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/^[ \t]*(?:#{1,6}|[-*+]|\d+\.)[ \t]+/gm, "")
    .replace(/`+|\*\*|~~/g, "")
    .replace(/(^|[^\w*])[*_]([^*_\n]+)[*_](?![\w*])/g, "$1$2")
    .replace(/\s+/g, " ")
    .trim();
  if (heading !== undefined) return plain;
  const end = /[.?!]["'”’)]?(?=\s)/.exec(plain);
  return end ? plain.slice(0, end.index + end[0].length) : plain;
}
