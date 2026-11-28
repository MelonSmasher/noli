// Wording of the timeline's message meta and dividers, after T3 Code's
// `MessagesTimeline` (compaction), `V2LifecycleRow` (interrupt) and
// `TimelineAssistantRows` (the answer's Copy).
import type { ConversationItem } from "./communication";
import { modelMarker, splitAdvisories } from "./activity";
import { providerError } from "./provider-error";
import { compactNumber } from "../metrics/compact-number";

/** `Context compacted from 182k tokens`; without a count, `Context compacted`. */
export function compactionLabel(tokensBefore: number | null | undefined): string {
  return tokensBefore ? `Context compacted from ${compactNumber(tokensBefore)} tokens` : "Context compacted";
}

/**
 * The detail after `Run interrupted ·`: the error's headline, or that the
 * reader stopped it when the agent recorded no other cause.
 */
export function interruptDetail(error: string | null | undefined): string {
  const text = error?.trim();
  if (!text || text === "Interrupted by user") return "You stopped the agent";
  return providerError(text)?.message ?? text.split(/\r?\n/).find(Boolean)!;
}

/** A marker as a divider: a model change reads `Switched to {model}`; anything else in sentence case. */
export function markerLabel(text: string): string {
  const trimmed = text.trim();
  const model = modelMarker(trimmed);
  if (model) return `Switched to ${model}`;
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
}

/**
 * What Copy on a final answer copies: the item's text after its last tool
 * call, the prose the answer row shows, without advisories. Each fragment is a
 * paragraph.
 */
export function answerText(item: ConversationItem): string {
  if (item.body.kind !== "assistant") return "";
  const blocks = item.body.blocks;
  const after = blocks.findLastIndex(block => block.type === "tool_call") + 1;
  return blocks.slice(after).flatMap(block => block.type === "text" ? splitAdvisories(block.text) : [])
    .flatMap(part => part.kind === "text" && part.text.trim() ? [part.text.trim()] : []).join("\n\n");
}
