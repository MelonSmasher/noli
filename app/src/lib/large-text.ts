// Very large text (#277). Laying out megabytes of text at once blocks the
// renderer's main thread for seconds (4 MiB in one paragraph: ~7 s of WebKit
// line layout and shaping on macOS), and Markdown or highlighting adds a
// parse over all of it. Text above `LARGE_TEXT_CHARS` is shown as plain text
// in chunks the browser lays out only near the viewport
// (`content-visibility: auto`, see LargeText.svelte). Every chunk stays in
// the DOM, so scrolling, find, selection and copy still reach all of it.

/** Above this many UTF-16 code units, Markdown and code are shown as chunked plain text. */
export const LARGE_TEXT_CHARS = 64 * 1024;

/** Most UTF-16 code units in one chunk. */
export const TEXT_CHUNK_CHARS = 16 * 1024;

/**
 * Splits text into chunks of at most `size` code units. A chunk ends after
 * its last newline when that falls in its second half, otherwise at `size`
 * (never inside a surrogate pair). A boundary depends only on text before
 * it, so appending text changes only the last chunk and adds new ones: a
 * growing reply reinstalls only its tail.
 */
export function textChunks(text: string, size = TEXT_CHUNK_CHARS): string[] {
  const chunks: string[] = [];
  let start = 0;
  while (text.length - start > size) {
    // Only the chunk's second half is searched (`lastIndexOf` would scan
    // back to the start of the text, quadratic in a text with no newlines).
    const half = start + size / 2;
    let end = start + size;
    let at = end - 1;
    while (at >= half && text.charCodeAt(at) !== 10) at--;
    if (at >= half) end = at + 1;
    else if (text.charCodeAt(end - 1) >= 0xd800 && text.charCodeAt(end - 1) <= 0xdbff) end--;
    chunks.push(text.slice(start, end));
    start = end;
  }
  chunks.push(text.slice(start));
  return chunks;
}

/**
 * Lines a chunk occupies before it is first laid out: one per source line,
 * or with `columns` set, as many as a monospace line of that many characters
 * wraps to. A final newline starts no line of its own.
 */
export function chunkLines(chunk: string, columns: number | null): number {
  let lines = 0;
  for (let from = 0; from < chunk.length;) {
    let to = chunk.indexOf("\n", from);
    if (to < 0) to = chunk.length;
    lines += columns ? Math.max(1, Math.ceil((to - from) / columns)) : 1;
    from = to + 1;
  }
  return lines;
}
