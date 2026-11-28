import { expect, test } from "bun:test";
import { CONTEXT_APPENDIX_MARKER, contextDisplayText, contextReferenceSource, formatContextDelivery, type ContextReference } from "@melonsmasher/noli-presentation/composer";
import { resolveDelivery, queueMoveTarget, endQueueEdit, queuePreview, QUEUE_PREVIEW_CHARS, QUEUE_PREVIEW_SCAN, type QueueDraft } from "./composer-queue";

test("running delivery honors device preference and modifier flip", () => {
  expect(resolveDelivery(true, "steer", false, true)).toBe("steer");
  expect(resolveDelivery(true, "steer", true, true)).toBe("queue");
  expect(resolveDelivery(true, "queue", false, true)).toBe("queue");
  expect(resolveDelivery(true, "queue", true, true)).toBe("steer");
});

test("unavailable steering always falls back to server queue and idle always prompts", () => {
  for (const preference of ["steer", "queue"] as const) for (const flipped of [false, true]) {
    expect(resolveDelivery(true, preference, flipped, false)).toBe("queue");
    expect(resolveDelivery(false, preference, flipped, true)).toBe("prompt");
    expect(resolveDelivery(false, preference, flipped, false)).toBe("prompt");
  }
});

test("queue reorder targets use final start order for both directions and boundaries", () => {
  const ids = ["a", "b", "c", "d"];
  expect(queueMoveTarget(ids, "c", 1)).toBe("b");
  expect(queueMoveTarget(ids, "a", 2)).toBe("d");
  expect(queueMoveTarget(ids, "b", 3)).toBeNull();
  expect(queueMoveTarget(ids, "d", -1)).toBe("a");
  expect(queueMoveTarget(ids, "a", 99)).toBeNull();
  expect(queueMoveTarget(ids, "a", -1)).toBeUndefined();
  expect(queueMoveTarget(ids, "d", 99)).toBeUndefined();
  expect(queueMoveTarget(ids, "missing", 0)).toBeUndefined();
  expect(queueMoveTarget([], "missing", 0)).toBeUndefined();
});

test("queue edit save and cancel restore the stashed text and images", () => {
  const stash: QueueDraft = { text: "unsent draft", images: [{ name: "draft.png", mime_type: "image/png", data: "AA==" }] };
  const edited: QueueDraft = { text: "edited queue", images: [] };
  expect(endQueueEdit(stash, edited, "save")).toBe(stash);
  expect(endQueueEdit(stash, edited, "cancel")).toBe(stash);
});

test("gone queued edits become normal drafts only when the stash was empty", () => {
  const edited: QueueDraft = { text: "edited queue", images: [{ name: "edit.png", mime_type: "image/png", data: "AA==" }] };
  expect(endQueueEdit({ text: "  ", images: [] }, edited, "gone")).toBe(edited);
  const textStash: QueueDraft = { text: "unsent draft", images: [] };
  const imageStash: QueueDraft = { text: "", images: edited.images };
  expect(endQueueEdit(textStash, edited, "gone")).toBe(textStash);
  expect(endQueueEdit(imageStash, edited, "gone")).toBe(imageStash);
});

test("queue previews collapse whitespace without interpreting Markdown or dropping attachment labels", () => {
  expect(queuePreview("  **keep literal**\n\n`code`\t[image.png]  ")).toBe("**keep literal** `code` [image.png]");
  expect(queuePreview("\n\t")).toBe("");
});

// The unbounded preview this module used to compute for every row.
const fullPreview = (source: string) => contextDisplayText(source).replace(/\s+/g, " ").trim();
const reference: ContextReference = { version: 1, kind: "quote", label: "Quoted reply", mode: "captured", text: "selected output", source: { threadId: "thread", itemId: "reply" } };

function expectBoundedPrefix(source: string): string {
  const preview = queuePreview(source);
  expect(preview.length).toBeLessThanOrEqual(QUEUE_PREVIEW_CHARS + 1);
  expect(preview.endsWith("…")).toBe(true);
  expect(fullPreview(source).startsWith(preview.slice(0, -1))).toBe(true);
  expect(preview).not.toMatch(/\p{Cs}/u);
  return preview;
}

test("queue previews hide verified context appendices exactly like the full display text", () => {
  const original = `Review ${contextReferenceSource({ ...reference, label: "Q", text: "x", source: {} })}\nplease`;
  const delivered = formatContextDelivery(original);
  expect(delivered).toContain(CONTEXT_APPENDIX_MARKER);
  expect(fullPreview(delivered).length).toBeLessThanOrEqual(QUEUE_PREVIEW_CHARS);
  expect(queuePreview(delivered)).toBe(fullPreview(delivered));
  expect(queuePreview(delivered)).toBe(queuePreview(original));
  expect(queuePreview(delivered)).not.toContain("Referenced context");
});

test("queue previews of huge sources stay bounded prefixes of the full display text", () => {
  const longOriginal = `${"x".repeat(QUEUE_PREVIEW_SCAN * 2)} ${contextReferenceSource(reference)}`;
  expect(expectBoundedPrefix(formatContextDelivery(longOriginal))).toBe(`${"x".repeat(QUEUE_PREVIEW_CHARS)}…`);
  const lookalike = expectBoundedPrefix(`Short note${CONTEXT_APPENDIX_MARKER}${"pasted prose\n".repeat(100_000)}`);
  expect(lookalike.startsWith("Short note --- Referenced context")).toBe(true);
  expectBoundedPrefix(`${"line\n".repeat(1 << 18)}tail`);
  expectBoundedPrefix(`a${"😀".repeat(QUEUE_PREVIEW_CHARS)}`);
});
