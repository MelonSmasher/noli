import type { LiveEvent, TimelineItem } from "@melonsmasher/noli-contracts";
import type { StreamDraft } from "./stream-draft";

/** First-observed positions; updates never move earlier output across an input. */
export interface LiveOrder {
  next: number;
  blocks: Record<string, number>;
  tools: Record<string, number>;
  items: Record<string, number>;
  completed: Record<string, number>;
  pending: Record<string, number>;
  nativeTail: number | null;
}
export function newLiveOrder(): LiveOrder {
  return { next: 0, blocks: {}, tools: {}, items: {}, completed: {}, pending: {}, nativeTail: null };
}
export function draftBlockKey(messageId: string, block: number): string {
  return JSON.stringify([messageId, block]);
}
export function observeLiveOrder(order: LiveOrder, event: LiveEvent): void {
  if (event.event === "stream_delta") {
    const key = draftBlockKey(event.message_id, event.block);
    order.blocks[key] ??= order.next++;
    if (event.kind !== "tool_arguments") order.pending[`block:${key}`] = order.blocks[key]!;
  } else if (event.event === "tool_started") {
    order.tools[event.tool.call_id] ??= order.next++;
    order.pending[`tool:${event.tool.call_id}`] = order.tools[event.tool.call_id]!;
  } else if (event.event === "tool_ended") {
    delete order.pending[`tool:${event.call_id}`];
  } else if (event.event === "stream_ended") {
    order.completed[event.message_id] ??= order.next++;
  }
}

/** Inputs keep their first observed position from optimistic send through native
 * consumption. Late history must not move the user's message past newer output. */
export function observeTimelineOrder(order: LiveOrder, item: TimelineItem, drafts: StreamDraft[] = []): string | undefined {
  if (item.body.kind === "assistant") {
    const body = item.body;
    // HistorySync emits native responses in append order. Finalized text can
    // differ from the stream, so content equality is not message identity.
    const draft = body.blocks.some(block => block.type === "text" || block.type === "thinking") ? drafts.find(draft => draft.role === "assistant" && draft.ended) : undefined;
    if (draft) {
      const positions = draft.blocks.map((_, index) => order.blocks[draftBlockKey(draft.messageId, index)] ?? -1);
      order.nativeTail = order.completed[draft.messageId] ?? Math.max(...positions);
      draft.blocks.forEach((_, index) => { delete order.pending[`block:${draftBlockKey(draft.messageId, index)}`]; });
      return draft.messageId;
    }
    const positions = body.blocks.flatMap(block => block.type === "tool_call" && order.tools[block.call_id] !== undefined ? [order.tools[block.call_id]!] : []);
    if (positions.length) order.nativeTail = Math.max(order.nativeTail ?? -1, ...positions);
    return;
  }
  if (item.body.kind !== "prompt" && item.body.kind !== "user_message") return;
  if (order.items[item.id] !== undefined) return;
  // Integral positions belong to observed live work. Several inputs at the
  // same native boundary fit strictly before the next integral position.
  const position = order.nativeTail === null ? order.next++ : order.nativeTail + (Math.floor(order.nativeTail) + 1 - order.nativeTail) / 2;
  order.items[item.id] = position;
  if (order.nativeTail !== null) order.nativeTail = position;
}
