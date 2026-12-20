/**
 * Third-party licence attribution in a built bundle. The licence list names where each package's
 * code came from (its `sourceUrl`), a fork included, and that is credit, not identity. Only those
 * exact records are exempt from `check-identity --built`: the value must be one of the generated
 * manifest's `sourceUrl`s, and appear in the bundle as a `sourceUrl` field.
 */

/** Every `sourceUrl` in a generated licence manifest (`module.exports = {…};`, or plain JSON). */
export function licenceSourceUrls(manifestText: string): Set<string> {
  const json = manifestText
    .trim()
    .replace(/^module\.exports\s*=\s*/, "")
    .replace(/;$/, "");
  const manifest = JSON.parse(json) as { readonly entries?: unknown };
  if (!Array.isArray(manifest.entries)) throw new Error("not a licence manifest: no entries");
  return new Set(
    manifest.entries
      .map((entry: unknown) =>
        typeof entry === "object" && entry !== null ? Reflect.get(entry, "sourceUrl") : null,
      )
      .filter((url): url is string => typeof url === "string"),
  );
}

/**
 * The spans of a bundle's text that are licence attribution: the string value of a `sourceUrl`
 * field (as JavaScript writes it, `sourceUrl:"…"`, or JSON, `"sourceUrl":"…"`) equal to one of
 * `urls`.
 */
export function licenceAttributionSpans(
  text: string,
  urls: ReadonlySet<string>,
): Array<readonly [number, number]> {
  const spans: Array<readonly [number, number]> = [];
  for (const match of text.matchAll(/(?<![\w$])"?sourceUrl"?\s*:\s*("(?:[^"\\]|\\.)*")/g)) {
    let value: unknown;
    try {
      value = JSON.parse(match[1]!);
    } catch {
      continue;
    }
    if (typeof value !== "string" || !urls.has(value)) continue;
    const start = match.index + match[0].length - match[1]!.length;
    spans.push([start, start + match[1]!.length]);
  }
  return spans;
}

/** Whether `[index, index + length)` lies inside one of `spans`. */
export function withinSpans(
  index: number,
  length: number,
  spans: ReadonlyArray<readonly [number, number]>,
): boolean {
  return spans.some(([start, end]) => index >= start && index + length <= end);
}
