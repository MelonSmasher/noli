import type { ImageAttachment } from "@melonsmasher/noli-contracts";
import { CONTEXT_APPENDIX_MARKER, contextDisplayText } from "@melonsmasher/noli-presentation/composer";

export type FollowUpBehavior = "steer" | "queue";
export type ComposerDelivery = "prompt" | FollowUpBehavior;

export function resolveDelivery(running: boolean, preference: FollowUpBehavior, flipped: boolean, canSteer: boolean): ComposerDelivery {
  if (!running) return "prompt";
  const action = flipped ? preference === "steer" ? "queue" : "steer" : preference;
  return action === "steer" && !canSteer ? "queue" : action;
}

/** Rows mounted when the queue opens, and the most one "+N more" action adds. */
export const QUEUE_PAGE_ROWS = 20;
/** Characters a one-line queue row keeps; CSS ellipsizes whatever does not fit. */
export const QUEUE_PREVIEW_CHARS = 240;
/** Source characters one preview reads, leaving room for whitespace that collapses away. */
export const QUEUE_PREVIEW_SCAN = 2048;

/**
 * Keep queue previews literal and on one line; Markdown belongs in the timeline.
 * Normalizes at most QUEUE_PREVIEW_SCAN characters of display text however long the queued source is.
 */
export function queuePreview(source: string): string {
  const window = QUEUE_PREVIEW_SCAN + CONTEXT_APPENDIX_MARKER.length;
  const head = source.length > window ? source.slice(0, window) : source;
  // contextDisplayText hides only a verified appendix starting at its marker. A marker past the window
  // leaves the shown prefix unchanged. One inside it bounds the original, and verification formats only
  // that original, so neither path reads the rest of the source.
  const display = head.length < source.length && !head.includes(CONTEXT_APPENDIX_MARKER) ? head : contextDisplayText(source);
  const cut = display.length > QUEUE_PREVIEW_SCAN;
  const line = (cut ? display.slice(0, QUEUE_PREVIEW_SCAN) : display).replace(/\s+/g, " ").trim();
  if (!cut && line.length <= QUEUE_PREVIEW_CHARS) return line;
  let end = Math.min(line.length, QUEUE_PREVIEW_CHARS);
  const last = line.charCodeAt(end - 1);
  if (last >= 0xd800 && last <= 0xdbff) end--;
  return `${line.slice(0, end).trimEnd()}…`;
}

/** Insertion target after removing the moving row; undefined means no move. */
export function queueMoveTarget(ids: readonly string[], id: string, destination: number): string | null | undefined {
  const from = ids.indexOf(id);
  if (from < 0) return undefined;
  const to = Math.max(0, Math.min(ids.length - 1, destination));
  if (from === to) return undefined;
  return ids.filter(value => value !== id)[to] ?? null;
}

export interface QueueDraft {
  text: string;
  images: ImageAttachment[];
}

export function endQueueEdit(stashed: QueueDraft, edited: QueueDraft, reason: "save" | "cancel" | "gone"): QueueDraft {
  return reason === "gone" && !stashed.text.trim() && stashed.images.length === 0 ? edited : stashed;
}
