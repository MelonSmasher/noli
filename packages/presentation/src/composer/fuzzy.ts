/**
 * Fuzzy matching for pickers. Every whitespace-separated query term must match
 * one of an item's fields, where each next character either follows the
 * previous one, starts a word, or skips at most two letters within the same
 * word. So `gpt4o` finds "gpt-4o", `son45` and `cs4.5` find
 * "claude-sonnet-4-5", `sonet` tolerates a dropped letter, and
 * `anthropic opus` matches provider and name separately, while letters
 * scattered across unrelated words do not match. Contiguous runs, word starts,
 * field starts, earlier fields and shorter text score higher.
 */

/** Characters that start a new word in model ids and names. */
const SEPARATOR = /[\s/\-_.:@()[\],]/;
const DIGIT = /\d/;
/** Letters a term may skip inside one word (typos, dropped letters). */
const MAX_SKIP = 2;

function wordStarts(text: string): boolean[] {
  return Array.from(text, (ch, i) => {
    if (i === 0) return true;
    const prev = text[i - 1]!;
    if (SEPARATOR.test(prev)) return !SEPARATOR.test(ch);
    // Letter↔digit transitions split words: "gpt4", "o3mini".
    return !SEPARATOR.test(ch) && DIGIT.test(prev) !== DIGIT.test(ch);
  });
}

/** Best score of `term` in `text` (both lowercase), or null. */
function termScore(term: string, text: string): number | null {
  const starts = wordStarts(text);
  const n = text.length;
  // best[j]: best score with the current term character at text[j]. A field
  // start is only a tie-break over other word starts, so ids and providers
  // (which start with the provider) do not outrank a word in the name.
  let best: (number | null)[] = Array.from(text, (ch, j) => (ch === term[0] ? 1 + (starts[j] ? 6 : 0) + (j === 0 ? 1 : 0) : null));
  for (let k = 1; k < term.length; k++) {
    const next: (number | null)[] = new Array(n).fill(null);
    for (let j = 0; j < n; j++) {
      if (text[j] !== term[k]) continue;
      for (let p = j - 1; p >= 0; p--) {
        const prev = best[p];
        if (prev == null) continue;
        const gap = j - p - 1;
        let score: number;
        if (gap === 0) score = prev + 5;
        else if (starts[j]) score = prev + 7 - Math.min(gap, 6) * 0.3;
        else if (gap <= MAX_SKIP && !text.slice(p + 1, j).split("").some((c) => SEPARATOR.test(c))) score = prev + 1 - gap;
        else continue;
        if (next[j] == null || score > next[j]!) next[j] = score;
      }
    }
    best = next;
  }
  let top: number | null = null;
  for (const s of best) if (s != null && (top === null || s > top)) top = s;
  return top === null ? null : top - n * 0.01;
}

/** Score `query` against `fields` (most important first); null when any term is missing. */
export function fuzzyScore(query: string, fields: readonly string[]): number | null {
  const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!terms.length) return 0;
  const texts = fields.map((f) => f.toLowerCase());
  let total = 0;
  for (const term of terms) {
    let best: number | null = null;
    texts.forEach((text, i) => {
      const score = termScore(term, text);
      // Earlier fields (the display name) outrank later ones (ids, providers):
      // "op" prefers "Claude Opus" to provider "openai".
      if (score !== null && (best === null || score - i * 3 > best)) best = score - i * 3;
    });
    if (best === null) return null;
    total += best;
  }
  return total;
}

/** `items` matching `query`, best first; input order breaks ties. */
export function fuzzyFilter<T>(items: readonly T[], query: string, fields: (item: T) => readonly string[]): T[] {
  return items
    .map((item, index) => ({ item, index, score: fuzzyScore(query, fields(item)) }))
    .filter((r): r is { item: T; index: number; score: number } => r.score !== null)
    .sort((a, b) => b.score - a.score || a.index - b.index)
    .map((r) => r.item);
}
