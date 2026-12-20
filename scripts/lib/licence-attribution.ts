/**
 * Third-party licence attribution in a built bundle. The licence list names where each package's
 * code came from (its `sourceUrl`), a fork included, and that is credit, not identity. Only those
 * exact records are exempt from `check-identity --built`: a `sourceUrl` field followed by its
 * `version` field, the pair as one entry of the generated manifest gives them.
 */

const recordKey = (sourceUrl: string, version: string | null) =>
  JSON.stringify([sourceUrl, version]);

/**
 * The `sourceUrl` and `version` pairs of a generated licence manifest (`module.exports = {…};`, or
 * plain JSON). Only a web URL can be a source.
 */
export function licenceRecords(manifestText: string): Set<string> {
  const json = manifestText
    .trim()
    .replace(/^module\.exports\s*=\s*/, "")
    .replace(/;$/, "");
  const manifest: unknown = JSON.parse(json);
  const entries: unknown =
    typeof manifest === "object" && manifest !== null ? Reflect.get(manifest, "entries") : null;
  if (!Array.isArray(entries)) throw new Error("not a licence manifest: no entries");
  const records = new Set<string>();
  for (const entry of entries as ReadonlyArray<unknown>) {
    if (typeof entry !== "object" || entry === null) continue;
    const sourceUrl: unknown = Reflect.get(entry, "sourceUrl");
    const version: unknown = Reflect.get(entry, "version");
    if (typeof sourceUrl !== "string" || !/^https?:\/\//.test(sourceUrl)) continue;
    if (typeof version !== "string" && version !== null) continue;
    records.add(recordKey(sourceUrl, version));
  }
  return records;
}

// A record's fields as the bundle writes them: unquoted keys from the minifier, or JSON's quoted
// ones, each `sourceUrl` starting a field and followed by its own entry's `version`. A string
// literal ends at its line, so an unclosed quote can't run on into a real record.
const RECORD =
  /(?<=[{,]\s*)(?:sourceUrl|"sourceUrl")\s*:\s*("(?:[^"\\\r\n]|\\.)*")\s*,\s*(?:version|"version")\s*:\s*("(?:[^"\\\r\n]|\\.)*"|null)/dg;

const decoded = (literal: string): unknown => {
  try {
    return JSON.parse(literal);
  } catch {
    return undefined;
  }
};

/**
 * The spans of a bundle's text that are licence attribution: the `sourceUrl` string of a record
 * whose `sourceUrl` and `version` pair is one of `records`.
 */
export function licenceAttributionSpans(
  text: string,
  records: ReadonlySet<string>,
): Array<readonly [number, number]> {
  const spans: Array<readonly [number, number]> = [];
  for (const match of text.matchAll(RECORD)) {
    const sourceUrl = decoded(match[1]!);
    const version = decoded(match[2]!);
    if (typeof sourceUrl !== "string") continue;
    if (typeof version !== "string" && version !== null) continue;
    if (!records.has(recordKey(sourceUrl, version))) continue;
    spans.push(match.indices![1]!);
  }
  return spans;
}

export function withinSpans(
  index: number,
  length: number,
  spans: ReadonlyArray<readonly [number, number]>,
): boolean {
  return spans.some(([start, end]) => index >= start && index + length <= end);
}
