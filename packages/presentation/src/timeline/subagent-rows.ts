import type { SubagentInfo } from "@melonsmasher/noli-contracts";
import type { ConversationItem } from "./communication";
import type { GroupedConversationRow, SubagentRow, WakeStatus } from "./communication-groups";
import { agentStartMs, agentStatus, isActive } from "./subagent-model";
import { applyLiveConversation, type ActivityEntry, type ConversationRow, type DurableConversation } from "./activity";
import { deriveCommunicationRows, groupCommunicationRows } from "./communication-groups";
import type { ConversationContext } from "./communication";
import type { StreamDraft } from "./stream-draft";
import type { RunningTool } from "@melonsmasher/noli-contracts";
import type { LiveOrder } from "./live-order";
import { ACTIVITY_ROW_ENTRIES, boundActivityRows, pushActivityChunks } from "./timeline-rows";

/** Stable identity and lifecycle only; cards resolve progress from the live roster. */
export type SubagentIdentity = Pick<SubagentInfo, "id" | "agent" | "parent_id" | "kind" | "created_at" | "status" | "state" | "description" | "task" | "streaming">;

export function subagentIdentity(agent: SubagentIdentity): SubagentIdentity {
  // Keep streaming only when it adds liveness beyond the lifecycle. A running
  // child's streaming toggles remain progress-only, but idle/unknown can stream.
  const streaming = !isActive(agentStatus({ status: agent.status, state: agent.state })) && subagentIsLive(agent);
  return { id: agent.id, agent: agent.agent, parent_id: agent.parent_id, kind: agent.kind, created_at: agent.created_at, status: agent.status, state: agent.state, description: agent.description, task: agent.task, streaming };
}

/** Folding uses lifecycle plus streaming liveness, never tool/intent/counter progress. */
export function subagentIsLive(agent: SubagentIdentity): boolean {
  return isActive(agentStatus({ status: agent.status, state: agent.state, streaming: agent.streaming }));
}

type Notification = { agent: SubagentIdentity; createdMs: number; status: WakeStatus; sourceId?: string; report?: string };
type ItemIndex = { timestamps: Map<string, number>; resultCalls: Map<string, string> };
const indexes = new WeakMap<ConversationItem[], ItemIndex>();
/** The newest indexed transcript; its successor is usually it plus a changed tail. */
let latest: { items: WeakRef<ConversationItem[]>; index: ItemIndex } | null = null;

/** Durable timestamp/completion lookup is reused by every live-only projection.
 * A transcript that keeps the previous one's items, by identity, up to its
 * changed tail extends that index with the tail only (#326). Both are keyed
 * by stable record ids, so the earlier transcript's lookups stay correct;
 * an id dropped from the tail is never looked up again. */
function* itemIndex(items: ConversationItem[]): Generator<void, ItemIndex> {
  const cached = indexes.get(items);
  if (cached) return cached;
  let value: ItemIndex = { timestamps: new Map(), resultCalls: new Map() };
  let from = 0;
  const previous = latest?.items.deref();
  if (previous) {
    const limit = Math.min(previous.length, items.length);
    let shared = 0;
    while (shared < limit && previous[shared] === items[shared]) shared++;
    if (shared > 0 && shared >= limit - 8) { value = latest!.index; from = shared; }
  }
  let processed = 0;
  for (let position = from; position < items.length; position++) {
    if (++processed % 128 === 0) yield;
    const item = items[position]!;
    value.timestamps.set(item.id, item.created_ms);
    if (item.body.kind === "tool_result") value.resultCalls.set(item.id, item.body.call_id);
    if (item.body.kind === "assistant") item.body.blocks.forEach((block, index) => {
      value.timestamps.set(`${item.id}:${index}`, item.created_ms);
      if (block.type === "tool_call") value.timestamps.set(`tool:${block.call_id}`, item.created_ms);
      if (block.type === "tool_call") value.resultCalls.set(`tool:${block.call_id}`, block.call_id);
    });
  }
  indexes.set(items, value);
  latest = { items: new WeakRef(items), index: value };
  return value;
}

/** Insert observed launches chronologically; only consecutive launches fold.
 * Descendants belong to their parent's card, never a duplicate root roster.
 */
export function inlineSubagentRows(rows: GroupedConversationRow[], items: ConversationItem[], agents: SubagentIdentity[], parentId: string | null, notifications: Notification[] = []): GroupedConversationRow[] {
  const work = deriveInlineSubagentRows(rows, items, agents, parentId, notifications);
  let step = work.next();
  while (!step.done) step = work.next();
  return step.value;
}

type SubagentScope = { direct: SubagentIdentity[]; directIds: Set<string>; replaced: Set<string>; completedCalls: Set<string> };
/** The sub-agents this view shows cards for: the parent's direct children, or the main agent's. */
function directSubagents(agents: SubagentIdentity[], parentId: string | null): SubagentIdentity[] {
  const byId = new Map(agents.map(agent => [agent.id, agent]));
  return agents.filter(agent => agent.kind !== "main" && (parentId ? agent.parent_id === parentId : !agent.parent_id || byId.get(agent.parent_id)?.kind === "main" || !byId.has(agent.parent_id)));
}

/** Where a sub-agent card sits (its insertion time) and whether its child still works: all a turn's fold depends on. */
export type SubagentCard = { createdMs: number; live: boolean };

/**
 * The cards `deriveInlineSubagentRows` inserts for these inputs, keyed by card
 * id: `subagent:<child>` for a launch (consecutive launches share one row) and
 * the event row's id for a completion. Progress (current tool, counters)
 * changes none of these, so a turn presentation keyed on them ignores it.
 * Costs one pass over the roster and notifications, never the history.
 */
export function subagentCards(agents: SubagentIdentity[], parentId: string | null, notifications: Notification[] = []): Map<string, SubagentCard> {
  const cards = new Map<string, SubagentCard>();
  const direct = directSubagents(agents, parentId), ids = new Set(direct.map(agent => agent.id));
  for (const agent of direct) cards.set(`subagent:${agent.id}`, { createdMs: agentStartMs(agent) ?? Infinity, live: subagentIsLive(agent) });
  for (const event of notifications) if (ids.has(event.agent.id)) cards.set(`subagent-event:${event.agent.id}:${event.createdMs}`, { createdMs: event.createdMs, live: subagentIsLive(event.agent) });
  return cards;
}

/** The complete cooperative-pass input, without retaining or reading roster progress. */
export function subagentProjection(agents: SubagentIdentity[], parentId: string | null, notifications: Notification[] = []) {
  const identities = agents.map(subagentIdentity);
  const events = notifications.map(event => ({ agent: subagentIdentity(event.agent), createdMs: event.createdMs, status: event.status, sourceId: event.sourceId, report: event.report }));
  return { agents: identities, parentId, notifications: events, cards: [...subagentCards(identities, parentId, events)] };
}

/** The direct sub-agents of this view and the work-log records their completion notifications replace; null without any. */
function* subagentScope(items: ConversationItem[], agents: SubagentIdentity[], parentId: string | null, notifications: Notification[]): Generator<void, SubagentScope | null> {
  const direct = directSubagents(agents, parentId);
  if (!direct.length) return null;
  const directIds = new Set(direct.map(agent => agent.id));
  const replaced = new Set(notifications.filter(event => directIds.has(event.agent.id) && event.sourceId).map(event => event.sourceId!));
  const { resultCalls } = yield* itemIndex(items);
  const completedCalls = new Set([...replaced].flatMap(id => resultCalls.has(id) ? [resultCalls.get(id)!] : []));
  return { direct, directIds, replaced, completedCalls };
}
/**
 * When an entry happened: its record's time, or for a detail (`item:block`,
 * an advisory's `item:block:part`, a marker's `item:part`) its item's. A
 * detail without one would count as Infinity, and every later card would be
 * inserted ahead of its row (#330).
 */
function entryTime(timestamps: Map<string, number>, entry: ActivityEntry): number {
  if (entry.kind === "item") return entry.item.created_ms;
  for (let id = entry.id; ; id = id.slice(0, id.lastIndexOf(":"))) {
    const time = timestamps.get(id);
    if (time !== undefined) return time;
    if (!id.includes(":")) return Infinity;
  }
}
/**
 * When each work-log entry was recorded (noli#338: a work row's hover time), from the
 * durable items: its record's time, or null for live work not yet recorded. The index
 * is shared with the card projection and extends with an appended tail only (#326).
 */
export function entryTimes(items: ConversationItem[]): (entry: ActivityEntry) => number | null {
  const index = itemIndex(items);
  let step = index.next();
  while (!step.done) step = index.next();
  const { timestamps } = step.value;
  return entry => { const time = entryTime(timestamps, entry); return Number.isFinite(time) ? time : null; };
}
const keepsEntry = (scope: SubagentScope, entry: ActivityEntry) => entry.kind === "tool" ? !scope.completedCalls.has(entry.block.call_id) : entry.kind !== "item" || !scope.replaced.has(entry.item.id);

/** Same chronological insertion as staging, with bounded full-history steps. */
export function* deriveInlineSubagentRows(rows: GroupedConversationRow[], items: ConversationItem[], agents: SubagentIdentity[], parentId: string | null, notifications: Notification[] = [], range?: { after: number; through: number }): Generator<void, GroupedConversationRow[]> {
  let processed = 0;
  const scope = yield* subagentScope(items, agents, parentId, notifications);
  if (!scope) return rows;
  const { direct, directIds, replaced } = scope;
  const launches = direct.map(agent => ({ id: `subagent:${agent.id}`, kind: "subagents" as const, agents: [subagentIdentity(agent)], createdMs: agentStartMs(agent) ?? Infinity }));
  const events: SubagentRow[] = [...launches, ...notifications.filter(event => directIds.has(event.agent.id)).map(event => ({ id: `subagent-event:${event.agent.id}:${event.createdMs}`, kind: "subagents" as const, agents: [subagentIdentity(event.agent)], createdMs: event.createdMs, notification: { status: event.status, createdMs: event.createdMs, report: event.report } }))].filter(event => !range || (event.createdMs > range.after && event.createdMs <= range.through)).sort((a, b) => a.createdMs - b.createdMs);
  const { timestamps } = yield* itemIndex(items);
  const result: GroupedConversationRow[] = [];
  const emit = (event: SubagentRow) => {
    const previous = result.at(-1);
    if (previous?.kind === "subagents" && !previous.notification && !event.notification) previous.agents.push(...event.agents);
    else result.push({ ...event, agents: [...event.agents] });
  };
  let index = 0;
  for (const row of rows) {
    if (++processed % 128 === 0) yield;
    const timestamp = row.kind === "message" ? row.item.created_ms
      : row.kind === "exchange" ? row.messages[0]?.item.created_ms ?? 0
      : row.kind === "activity" ? Math.min(...row.entries.map(entry => entryTime(timestamps, entry))) : Infinity;
    while (index < events.length && events[index]!.createdMs <= timestamp) emit(events[index++]!);
    if (row.kind === "message" && replaced.has(row.item.id)) continue;
    if (row.kind === "activity") {
      const entries = row.entries.filter(entry => keepsEntry(scope, entry));
      if (entries.length) result.push(entries.length === row.entries.length ? row : { ...row, entries });
    } else result.push(row);
  }
  while (index < events.length) emit(events[index++]!);
  return result;
}

export type HistoricalProjection = {
  prefix: GroupedConversationRow[];
  tail: DurableConversation;
  items: ConversationItem[];
  context: ConversationContext;
  childView: boolean;
  agents: SubagentIdentity[];
  parentId: string | null;
  notifications: Notification[];
  after: number;
};

type HistoricalSegment = { rows: GroupedConversationRow[]; after: number; through: number };
// A persistent size index: replacing a turn does not copy or renumber all
// later turns, and an abandoned cooperative pass cannot mutate its predecessor.
type SegmentIndex = { size: number; count: number; left?: SegmentIndex; right?: SegmentIndex; segment?: HistoricalSegment };
function* segmentIndex(segments: HistoricalSegment[], sizes: number[], from = 0, to = segments.length): Generator<void, SegmentIndex> {
  if (to - from === 1) { if (from % 128 === 127) yield; return { count: 1, size: sizes[from]!, segment: segments[from]! }; }
  const middle = (from + to) >> 1, left = yield* segmentIndex(segments, sizes, from, middle), right = yield* segmentIndex(segments, sizes, middle, to);
  return { count: left.count + right.count, size: left.size + right.size, left, right };
}
function indexedSegment(index: SegmentIndex, at: number): { segment: HistoricalSegment; offset: number; size: number } {
  if (index.segment) return { segment: index.segment, offset: 0, size: index.size };
  if (at < index.left!.count) return indexedSegment(index.left!, at);
  const found = indexedSegment(index.right!, at - index.left!.count);
  return { ...found, offset: found.offset + index.left!.size };
}
function resizeSegment(index: SegmentIndex, at: number, size: number): SegmentIndex {
  if (index.segment) return { ...index, size };
  const left = at < index.left!.count ? resizeSegment(index.left!, at, size) : index.left!;
  const right = at < index.left!.count ? index.right! : resizeSegment(index.right!, at - index.left!.count, size);
  return { ...index, left, right, size: left.size + right.size };
}
type HistoricalIndex = { tree: SegmentIndex | null; through: number[]; sources: Map<string, Set<number>>; tail: ConversationRow[] };
const historicalIndexes = new WeakMap<HistoricalProjection, HistoricalIndex>();
function rowTime(row: GroupedConversationRow, timestamps: Map<string, number>): number {
  return row.kind === "message" ? row.item.created_ms : row.kind === "exchange" ? row.messages[0]?.item.created_ms ?? 0 : row.kind === "activity" ? Math.min(...row.entries.map(entry => entryTime(timestamps, entry))) : Infinity;
}
const promptRow = (row: GroupedConversationRow) => row.kind === "message" && !row.annotation && (row.item.body.kind === "prompt" || row.item.body.kind === "user_message");

/** Index the already-grouped prefix once. Cards immediately before the next
 * prompt belong to the preceding segment, exactly as chronological insertion
 * (and the fold projector's strict prompt-time comparison) places them. */
function* indexHistory(plan: HistoricalProjection, grouped: GroupedConversationRow[], tail: ConversationRow[], timestamps: Map<string, number>): Generator<void, void> {
  const starts = [0], through: number[] = [], sources = new Map<string, Set<number>>();
  let processed = 0;
  for (let at = 1; at < grouped.length; at++) {
    if (++processed % 128 === 0) yield;
    if (promptRow(grouped[at]!)) starts.push(at);
  }
  // Notification replacement can remove a prompt. Such a prompt is not a
  // boundary in the rendered conversation either; retain its source in the
  // preceding segment rather than inventing a separate placement boundary.
  const rendered = new Set<string>();
  for (const row of plan.prefix) { if (++processed % 128 === 0) yield; if (promptRow(row)) rendered.add(row.id); }
  const boundaries = starts.filter(at => at === 0 || rendered.has(grouped[at]!.id));
  const boundaryIds = new Map(boundaries.slice(1).map((at, index) => [grouped[at]!.id, index + 1]));
  const positions = [0];
  for (let at = 0; at < plan.prefix.length; at++) {
    if (++processed % 128 === 0) yield;
    const boundary = boundaryIds.get(plan.prefix[at]!.id);
    if (boundary !== undefined) positions[boundary] = at;
  }
  const segments: HistoricalSegment[] = [], sizes: number[] = [];
  let maximum = -Infinity;
  const remember = (id: string, segment: number) => { let owners = sources.get(id); if (!owners) sources.set(id, owners = new Set()); owners.add(segment); };
  const rememberRow = function* (row: GroupedConversationRow, segment: number): Generator<void, void> {
    if (row.kind === "message") remember(row.item.id, segment);
    if (row.kind === "activity") for (const entry of row.entries) {
      if (++processed % 128 === 0) yield;
      if (entry.kind === "tool") remember(`call:${entry.block.call_id}`, segment);
      else if (entry.kind === "item") remember(entry.item.id, segment);
    }
  };
  for (let at = 0; at < boundaries.length; at++) {
    const rows = grouped.slice(boundaries[at], boundaries[at + 1] ?? grouped.length), after = maximum;
    for (const row of rows) { if (++processed % 128 === 0) yield; maximum = Math.max(maximum, rowTime(row, timestamps)); yield* rememberRow(row, at); }
    if (boundaries[at + 1] !== undefined) maximum = Math.max(maximum, rowTime(grouped[boundaries[at + 1]!]!, timestamps));
    through.push(maximum);
    segments.push({ rows, after, through: maximum });
    sizes.push((positions[at + 1] ?? plan.prefix.length) - positions[at]!);
  }
  for (const row of tail) { if (++processed % 128 === 0) yield; yield* rememberRow(row, -1); }
  historicalIndexes.set(plan, { tree: segments.length ? yield* segmentIndex(segments, sizes) : null, through, sources, tail });
}

/** Roster/notification-only changes reuse communication grouping and durable
 * indexes. Locate the old and new insertion segments by binary search; only
 * those turns (and replaced completion-source turns) inspect historical rows.
 * Flat output arrays copy references for publication, never read/rederive the
 * untouched rows. All indexes are persistent until the pass is installed. */
export function* updateHistoricalProjection(plan: HistoricalProjection, agents: SubagentIdentity[], parentId: string | null, notifications: Notification[] = plan.notifications, context: ConversationContext = plan.context): Generator<void, HistoricalProjection> {
  const index = historicalIndexes.get(plan)!;
  agents = agents.map(subagentIdentity);
  notifications = notifications.map(event => ({ ...event, agent: subagentIdentity(event.agent) }));
  const before = subagentCards(plan.agents, plan.parentId, plan.notifications), after = subagentCards(agents, parentId, notifications);
  const identities = new Map(plan.agents.map(agent => [agent.id, JSON.stringify(agent)]));
  const changedAgents = new Set(agents.filter(agent => identities.get(agent.id) !== JSON.stringify(agent)).map(agent => agent.id));
  const oldEvents = new Map(plan.notifications.map(event => [`subagent-event:${event.agent.id}:${event.createdMs}`, event]));
  const newEvents = new Map(notifications.map(event => [`subagent-event:${event.agent.id}:${event.createdMs}`, event]));
  const dirty = new Set<number>();
  const owner = (ms: number) => {
    if (ms > plan.after || !index.tree) return;
    let low = 0, high = index.through.length - 1;
    while (low < high) { const middle = (low + high) >> 1; if (index.through[middle]! >= ms) high = middle; else low = middle + 1; }
    dirty.add(low);
  };
  for (const [id, card] of before) {
    const next = after.get(id);
    const oldEvent = oldEvents.get(id), newEvent = newEvents.get(id);
    const eventChanged = oldEvent?.report !== newEvent?.report || oldEvent?.sourceId !== newEvent?.sourceId || oldEvent?.status !== newEvent?.status || JSON.stringify(oldEvent?.agent) !== JSON.stringify(newEvent?.agent);
    if (!next || next.createdMs !== card.createdMs || next.live !== card.live || (id.startsWith("subagent:") ? changedAgents.has(id.slice(9)) : eventChanged)) { owner(card.createdMs); if (next) owner(next.createdMs); }
  }
  for (const [id, card] of after) if (!before.has(id)) owner(card.createdMs);
  // Adding/removing a direct child can expose/hide its old notification's
  // source and paired tool call, even when that source is in a different turn.
  const oldScope = yield* subagentScope(plan.items, plan.agents, plan.parentId, plan.notifications);
  const newScope = yield* subagentScope(plan.items, agents, parentId, notifications);
  for (const [oldIds, newIds, prefix] of [[oldScope?.replaced, newScope?.replaced, ""], [oldScope?.completedCalls, newScope?.completedCalls, "call:"]] as const) {
    for (const id of oldIds ?? []) if (!newIds?.has(id)) for (const at of index.sources.get(prefix + id) ?? []) dirty.add(at);
    for (const id of newIds ?? []) if (!oldIds?.has(id)) for (const at of index.sources.get(prefix + id) ?? []) dirty.add(at);
  }
  let tree = index.tree, prefix = plan.prefix;
  const changes: { offset: number; size: number; rows: GroupedConversationRow[] }[] = [];
  for (const at of [...dirty].filter(at => at >= 0).sort((a, b) => a - b)) {
    const found = indexedSegment(index.tree!, at), segment = found.segment;
    const rows = boundActivityRows(yield* deriveInlineSubagentRows(segment.rows, plan.items, agents, parentId, notifications, { after: segment.after, through: segment.through }));
    changes.push({ offset: found.offset, size: found.size, rows });
    tree = resizeSegment(tree!, at, rows.length);
  }
  if (changes.length) {
    const chunks: GroupedConversationRow[][] = []; let from = 0;
    for (const change of changes) { chunks.push(plan.prefix.slice(from, change.offset), change.rows); from = change.offset + change.size; }
    chunks.push(plan.prefix.slice(from));
    prefix = chunks.flat();
  }
  let tail = plan.tail;
  if (dirty.has(-1)) {
    const { timestamps } = yield* itemIndex(plan.items), rows: ConversationRow[] = [];
    for (const row of index.tail) { yield; rows.push(row.kind === "activity" && row.entries.length > ACTIVITY_ROW_ENTRIES ? yield* freezeLog(row, newScope, timestamps) : row); }
    tail = { ...tail, rows };
  }
  const next = { ...plan, prefix, tail, agents, parentId, notifications, context };
  historicalIndexes.set(next, { ...index, tree });
  return next;
}

/** Freeze completed history independently of live deltas. Only the semantic
 * tail can change: unresolved tools/results, the open exchange and the last
 * activity group. All earlier grouping and chronological insertion is reused.
 */
export function* deriveHistoricalProjection(base: DurableConversation, items: ConversationItem[], context: ConversationContext, childView: boolean, agents: SubagentIdentity[], parentId: string | null, notifications: Notification[], order?: LiveOrder): Generator<void, HistoricalProjection> {
  agents = agents.map(subagentIdentity);
  notifications = notifications.map(event => ({ agent: subagentIdentity(event.agent), createdMs: event.createdMs, status: event.status, sourceId: event.sourceId, report: event.report }));
  let start = Math.max(0, base.rows.length - 1);
  let exchangeStart = -1;
  let processed = 0;
  // Only inputs newer than still-unpersisted output can interleave with live
  // rows. Earlier inputs stay frozen, even in a long-lived open conversation.
  let earliestPending = Infinity;
  for (const position of Object.values(order?.pending ?? {})) earliestPending = Math.min(earliestPending, position);
  const mutableTool = (id: string) => {
    const tool = base.tools.get(id);
    return tool && !tool.block.result;
  };
  for (let index = 0; index < base.rows.length; index++) {
    if (++processed % 128 === 0) yield;
    const row = base.rows[index]!;
    if (row.kind === "message" && row.annotation?.kind === "communication" && row.annotation.exchange) {
      if (exchangeStart < 0) exchangeStart = index;
    } else if (childView || (row.kind === "message" && (row.item.body.kind === "prompt" || row.item.body.kind === "user_message"))) exchangeStart = -1;
    if (row.kind === "message" && (row.item.body.kind === "prompt" || row.item.body.kind === "user_message") && (order?.items[row.item.id] ?? -Infinity) > earliestPending) start = Math.min(start, index);
    if (row.kind === "activity" && row.entries.some(entry => entry.kind === "tool" ? mutableTool(entry.block.call_id) : entry.kind === "item" && entry.item.body.kind === "tool_result")) start = Math.min(start, index);
    if (row.kind === "message" && row.id.startsWith("tool:") && mutableTool(row.id.slice(5))) start = Math.min(start, index);
  }
  if (exchangeStart >= 0) start = Math.min(start, exchangeStart);
  // Boundary invariant: no live change in the tail may merge with or regroup
  // a prefix row. A mutable communication can become an ordinary tool, so
  // retain preceding activity before closing over its root/child exchange
  // scope. Moving to that scope's first message can expose activity again.
  while (start > 0 && base.rows[start - 1]?.kind === "activity") start--;
  let scope = -1;
  for (let index = 0; index <= start && index < base.rows.length; index++) {
    if (++processed % 128 === 0) yield;
    const row = base.rows[index]!;
    if (row.kind === "message" && row.annotation?.kind === "communication" && row.annotation.exchange) { if (scope < 0) scope = index; }
    else if (childView || (row.kind === "message" && (row.item.body.kind === "prompt" || row.item.body.kind === "user_message"))) scope = -1;
  }
  if (scope >= 0) start = Math.min(start, scope);
  while (start > 0 && base.rows[start - 1]?.kind === "activity") start--;
  const historical = base.rows.slice(0, start);
  const { timestamps } = yield* itemIndex(items);
  const grouped = yield* deriveCommunicationRows(historical, context, childView);
  let after = -Infinity;
  for (const row of grouped) {
    if (++processed % 128 === 0) yield;
    const time = row.kind === "message" ? row.item.created_ms : row.kind === "exchange" ? row.messages[0]?.item.created_ms ?? 0 : row.kind === "activity" ? Math.min(...row.entries.map(entry => entryTime(timestamps, entry))) : Infinity;
    after = Math.max(after, time);
  }
  const prefix = boundActivityRows(yield* deriveInlineSubagentRows(grouped, items, agents, parentId, notifications, { after: -Infinity, through: after }));
  const scopeInfo = yield* subagentScope(items, agents, parentId, notifications);
  const tail: ConversationRow[] = [];
  for (const row of base.rows.slice(start)) {
    if (++processed % 128 === 0) yield;
    tail.push(row.kind === "activity" && row.entries.length > ACTIVITY_ROW_ENTRIES ? yield* freezeLog(row, scopeInfo, timestamps) : row);
  }
  const plan = { prefix, tail: { ...base, rows: tail }, items, context, childView, agents, parentId, notifications, after };
  yield* indexHistory(plan, grouped, base.rows.slice(start), timestamps);
  return plan;
}

/** The bounded rows of a long log's completed start, keyed by the entry standing in for them in the live tail. */
const frozenLogs = new WeakMap<ActivityEntry, { entries: ActivityEntry[]; size: number; rows: GroupedConversationRow[] }>();
/** Entries a live update can replace or drop: unresolved tools and separate tool results. */
const changesLive = (entry: ActivityEntry) => entry.kind === "tool" ? !entry.block.result : entry.kind === "item" && entry.item.body.kind === "tool_result";

/**
 * Keeps a long tail log's completed start out of every live update (#326).
 * Its entries before the first one a live update can change, in whole
 * bounded rows of the log as shown (after sub-agent replacement), are bounded
 * once here. One stand-in entry takes their place, so a live update visits
 * only the log's changing end, while live grouping and sub-agent insertion
 * still see one log with its first entry's identity and earliest time.
 */
function* freezeLog(row: Extract<ConversationRow, { kind: "activity" }>, scope: SubagentScope | null, timestamps: Map<string, number>): Generator<void, ConversationRow> {
  let kept = 0, cut = 0;
  for (let index = 0; index < row.entries.length; index++) {
    if (index % 128 === 127) yield;
    const entry = row.entries[index]!;
    if (changesLive(entry)) break;
    if (!scope || keepsEntry(scope, entry)) { kept++; if (kept % ACTIVITY_ROW_ENTRIES === 0) cut = index + 1; }
  }
  if (!cut) return row;
  const completed = row.entries.slice(0, cut), rest = row.entries.slice(cut);
  let createdMs = Infinity;
  for (const entry of completed) createdMs = Math.min(createdMs, entryTime(timestamps, entry));
  const entries = scope ? completed.filter(entry => keepsEntry(scope, entry)) : completed;
  const size = entries.length + (scope ? rest.filter(entry => keepsEntry(scope, entry)).length : rest.length);
  const rows: GroupedConversationRow[] = [];
  pushActivityChunks(row, entries, 0, size, rows);
  const stand: ActivityEntry = { id: row.entries[0]!.id, kind: "item", label: "", item: { id: `frozen:${row.id}`, created_ms: createdMs, binding_id: "", entry_id: null, turn_id: null, on_path: true, body: { kind: "marker", text: "" } } };
  frozenLogs.set(stand, { entries, size, rows });
  return { ...row, entries: [stand, ...rest] };
}

/** Bounds live tail logs; a frozen start is reused, not revisited. */
function boundLiveRows(rows: GroupedConversationRow[]): GroupedConversationRow[] {
  const out: GroupedConversationRow[] = [];
  for (const row of rows) {
    if (row.kind !== "activity") { out.push(row); continue; }
    const at = row.entries.findIndex(entry => frozenLogs.has(entry));
    const rest = at === 0 ? row.entries.slice(1) : [];
    // Only a log that starts with its own completed rows, and holds no other
    // log's, reuses them; a live merge of several logs is expanded whole.
    if (at === 0 && !rest.some(entry => frozenLogs.has(entry))) {
      const frozen = frozenLogs.get(row.entries[0]!)!;
      const size = frozen.entries.length + rest.length;
      if (size <= ACTIVITY_ROW_ENTRIES) { out.push({ ...row, entries: [...frozen.entries, ...rest] }); continue; }
      // Only the log's length changed: its completed rows keep their entries.
      if (size !== frozen.size) { frozen.rows = frozen.rows.map(chunk => chunk.kind === "activity" && chunk.log ? { ...chunk, log: { ...chunk.log, size } } : chunk); frozen.size = size; }
      out.push(...frozen.rows);
      pushActivityChunks(row, rest, frozen.entries.length, size, out);
      continue;
    }
    // A live change merged logs, or a log into earlier activity: bound the merge whole.
    const entries = at < 0 ? row.entries : row.entries.flatMap(entry => frozenLogs.get(entry)?.entries ?? [entry]);
    if (entries.length <= ACTIVITY_ROW_ENTRIES) out.push(at < 0 ? row : { ...row, entries });
    else pushActivityChunks(row, entries, 0, entries.length, out);
  }
  return out;
}

/** Publish the latest live tail without scheduling or rescanning the prefix. */
export function applyProjectedLive(plan: HistoricalProjection, tools: RunningTool[], drafts: StreamDraft[], order?: LiveOrder): GroupedConversationRow[] {
  const grouped = groupCommunicationRows(applyLiveConversation(plan.tail, tools, drafts, order), plan.context, plan.childView);
  const work = deriveInlineSubagentRows(grouped, plan.items, plan.agents, plan.parentId, plan.notifications, { after: plan.after, through: Infinity });
  let step = work.next();
  while (!step.done) step = work.next();
  const tail = boundLiveRows(step.value);
  const last = plan.prefix.at(-1), first = tail[0];
  if (last?.kind === "subagents" && first?.kind === "subagents" && !last.notification && !first.notification) return [...plan.prefix.slice(0, -1), { ...last, agents: [...last.agents, ...first.agents] }, ...tail.slice(1)];
  return [...plan.prefix, ...tail];
}
