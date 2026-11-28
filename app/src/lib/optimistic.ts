import type { ImageAttachment, MessageQueue, QueuedMessage, PromptDelivery, Settlement, ThreadSettings, ThreadSummary, TimelineItem } from "@melonsmasher/noli-contracts";

export interface PendingSend {
  id: string;
  key: string;
  text: string;
  images: ImageAttachment[];
  delivery: PromptDelivery | "queue";
  created: number;
  dispatched?: boolean;
  cancelled?: boolean;
  state?: "pending" | "delivering" | "sent" | "cancelled";
}
export interface SettingOverride { id: string; patch: Partial<ThreadSettings> }

export function beginSend(id: string, key: string, text: string, images: ImageAttachment[], delivery: PendingSend["delivery"], created = Date.now()): PendingSend {
  return { id, key, text, images: [...images], delivery, created };
}
export function moveSends(sends: PendingSend[], from: string, to: string): PendingSend[] {
  return sends.map(send => send.key === from ? { ...send, key: to } : send);
}
export function pendingItem(send: PendingSend, binding: string): TimelineItem {
  return { id: `turn:${send.id}`, turn_id: send.id, binding_id: binding, on_path: true, entry_id: null, created_ms: send.created, body: { kind: "prompt", text: send.text, images: send.images, delivery: send.delivery === "queue" ? "follow_up" : send.delivery, state: send.cancelled ? "cancelled" : send.state ?? "pending" } };
}
/** Durable turn identities replace the optimistic row in place. Native queue
 * snapshots acknowledge admission, never consumption, and are not receipts. */
export function reconcileSends(sends: PendingSend[], items: TimelineItem[]): PendingSend[] {
  const receipts = new Set(items.flatMap(item =>
    (item.body.kind === "prompt" || item.body.kind === "user_message") && item.turn_id ? [item.turn_id] : []));
  return sends.filter(send => !receipts.has(send.id));
}
export function canRestoreDraft(current: { textVersion: number; imagesVersion: number }, cleared: { textVersion: number; imagesVersion: number }): boolean {
  return current.textVersion === cleared.textVersion && current.imagesVersion === cleared.imagesVersion;
}
export function projectSettings(settings: ThreadSettings, overrides: SettingOverride[]): ThreadSettings {
  return overrides.reduce((value, override) => ({ ...value, ...override.patch }), settings);
}
export function reconcileSettings(overrides: SettingOverride[], settings: ThreadSettings): SettingOverride[] {
  const confirmed: Partial<Record<keyof ThreadSettings, number>> = {};
  overrides.forEach((override, index) => {
    for (const field of Object.keys(override.patch) as (keyof ThreadSettings)[]) {
      const expected = override.patch[field], actual = settings[field];
      const agrees = field === "prewalk"
        ? (expected as ThreadSettings["prewalk"])?.enabled == (actual as ThreadSettings["prewalk"])?.enabled && (expected as ThreadSettings["prewalk"])?.target == (actual as ThreadSettings["prewalk"])?.target
        : (expected ?? null) === (actual ?? null);
      if (agrees) confirmed[field] = index;
    }
  });
  return overrides.flatMap((override, index) => {
    const patch = Object.fromEntries(Object.entries(override.patch).filter(([field]) => index > (confirmed[field as keyof ThreadSettings] ?? -1)));
    return Object.keys(patch).length ? [{ ...override, patch }] : [];
  });
}
export function revertOperation<T extends { id: string }>(operations: T[], id: string): T[] {
  return operations.filter(operation => operation.id !== id);
}
/** Scans only while answers are pending; an unchanged result keeps its identity, so callers can skip a write. */
export function reconcileAnswers(answered: string[], ...sources: readonly Pick<TimelineItem, "body">[][]): string[] {
  if (!answered.length) return answered;
  const live = new Set<string>();
  for (const items of sources) for (const item of items) if (item.body.kind === "input" && item.body.state === "live") live.add(item.body.request_id);
  const remaining = answered.filter(id => live.has(id));
  return remaining.length === answered.length ? answered : remaining;
}
export function projectAnswers(items: TimelineItem[], answered: string[]): TimelineItem[] {
  if (!answered.length) return items;
  return items.map(item => item.body.kind === "input" && answered.includes(item.body.request_id)
    ? { ...item, body: { ...item.body, state: "answered" } } : item);
}


export type MessageQueueOverride = { id: string } & (
  | { action: "edit"; message: QueuedMessage }
  | { action: "move"; messageId: string; before: string | null }
  | { action: "remove" | "steer"; messageId: string; revision: number }
  | { action: "resume" }
);

export function projectMessageQueue(queue: MessageQueue, operations: MessageQueueOverride[]): MessageQueue {
  const next: MessageQueue = { ...queue, items: [...queue.items] };
  for (const operation of operations) {
    if (operation.action === "resume") { next.held = null; continue; }
    const id = operation.action === "edit" ? operation.message.id : operation.messageId;
    const index = next.items.findIndex(message => message.id === id);
    if (index < 0) continue;
    if (operation.action === "edit") next.items[index] = operation.message;
    else {
      const [message] = next.items.splice(index, 1);
      if (operation.action === "move") {
        const before = next.items.findIndex(message => message.id === operation.before);
        next.items.splice(before < 0 ? next.items.length : before, 0, message!);
      }
    }
  }
  return next;
}

/** Later receipts supersede earlier edits/moves of the same server-owned ID. */
export function reconcileMessageQueue(operations: MessageQueueOverride[], queue: MessageQueue): MessageQueueOverride[] {
  const confirmed = new Map<string, number>();
  const removed = new Map<string, number>();
  const token = (operation: MessageQueueOverride) => operation.action === "resume" ? "resume"
    : `${operation.action === "edit" ? operation.message.id : operation.messageId}:${operation.action}`;
  operations.forEach((operation, index) => {
    if (operation.action === "resume") { if (!queue.held) confirmed.set(token(operation), index); return; }
    const id = operation.action === "edit" ? operation.message.id : operation.messageId;
    const position = queue.items.findIndex(message => message.id === id);
    const message = queue.items[position];
    const agrees = operation.action === "edit" ? !!message && message.text === operation.message.text && (message.context_source ?? null) === (operation.message.context_source ?? null) && JSON.stringify(message.images ?? []) === JSON.stringify(operation.message.images ?? [])
      : operation.action === "move" ? position >= 0 && (operation.before === null ? position === queue.items.length - 1 : queue.items[position + 1]?.id === operation.before)
      : position < 0 && queue.revision > operation.revision;
    if (agrees) {
      confirmed.set(token(operation), index);
      if (operation.action === "remove" || operation.action === "steer") removed.set(id, index);
    }
  });
  return operations.filter((operation, index) => {
    const id = operation.action === "resume" ? "" : operation.action === "edit" ? operation.message.id : operation.messageId;
    return index > (confirmed.get(token(operation)) ?? -1) && index > (removed.get(id) ?? -1);
  });
}

/** A thread lifecycle change shown before its reply. `removed` hides the row
 * (archive, delete); `restored` supplies a row the inbox does not hold (unarchive). */
export type ThreadPatch = Partial<Omit<ThreadSummary, "id" | "revision" | "settlement">> & { settlement?: Partial<Settlement> };
export interface ThreadOverlay { id: string; patch: ThreadPatch; removed?: boolean; restored?: ThreadSummary }

/** Applies pending lifecycle changes in issue order; `null` means the row is hidden.
 * Presence follows the latest operation that sets it: a restore issued after an
 * archive shows the row again. */
export function projectThread(thread: ThreadSummary, overlays: readonly ThreadOverlay[]): ThreadSummary | null {
  let next = thread;
  let hidden = false;
  for (const overlay of overlays) {
    if (overlay.removed) hidden = true;
    else if (overlay.restored || overlay.patch.state === "active") hidden = false;
    const { settlement, ...fields } = overlay.patch;
    next = { ...next, ...fields, settlement: settlement ? { ...next.settlement, ...settlement } : next.settlement };
  }
  return hidden ? null : next;
}
/** An operation that decides whether the row is listed (archive, delete, restore). */
export function setsPresence(overlay: Pick<ThreadOverlay, "patch" | "removed" | "restored">): boolean {
  return !!overlay.removed || !!overlay.restored || "state" in overlay.patch;
}
