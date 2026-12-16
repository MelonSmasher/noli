// No theme library or GT import: the Open VSX package worker loads this too.

// Highlights token types and the TextMate scopes that stand for them, tried in order.
// An unmatched subtype such as `keyword.import` inherits its parent's style.
export const SYNTAX_SCOPES: ReadonlyArray<readonly [string, ...string[]]> = [
  ["comment", "comment"],
  ["string", "string"],
  ["string.escape", "constant.character.escape"],
  ["string.regex", "string.regexp"],
  ["number", "constant.numeric"],
  ["boolean", "constant.language.boolean", "constant.language"],
  ["constant", "variable.other.constant", "constant"],
  ["keyword", "keyword.control", "keyword", "storage"],
  ["keyword.declaration", "storage.type", "storage"],
  ["keyword.import", "keyword.control.import"],
  ["operator", "keyword.operator"],
  ["function", "entity.name.function", "support.function"],
  ["type", "entity.name.type", "entity.name.class", "support.type"],
  ["variable", "variable.other.readwrite", "variable"],
  ["variable.parameter", "variable.parameter"],
  ["variable.special", "variable.language"],
  ["property", "variable.other.property", "support.type.property-name"],
  ["punctuation", "punctuation"],
  ["tag", "entity.name.tag"],
  ["attribute", "entity.other.attribute-name"],
  ["namespace", "entity.name.namespace"],
  ["title", "markup.heading"],
  ["emphasis", "markup.italic"],
  ["emphasis.strong", "markup.bold"],
  ["link_uri", "markup.underline.link"],
  ["text.literal", "markup.inline.raw"],
  ["diff.plus", "markup.inserted"],
  ["diff.minus", "markup.deleted"],
];

// Every dotted prefix of a looked-up scope: `keyword` and `keyword.control` match `keyword.control`.
const CONVERTED_SELECTORS: ReadonlySet<string> = new Set(
  SYNTAX_SCOPES.flatMap(([, ...scopes]) =>
    scopes.flatMap((scope) =>
      scope.split(".").map((_, index, parts) => parts.slice(0, index + 1).join(".")),
    ),
  ),
);

/** The simple selectors of a TextMate rule's `scope`, the only kind the converter can match. */
export function tokenRuleSelectors(scope: unknown): string[] {
  const scopes: unknown[] = typeof scope === "string" ? scope.split(",") : [scope].flat();
  // Highlights tokens carry no parent scopes, so descendant and exclusion selectors never match.
  return scopes.flatMap((entry) =>
    typeof entry === "string" && /^\w[\w.-]*$/.test(entry.trim()) ? [entry.trim()] : [],
  );
}

/** Whether a selector matches any scope the converter looks up; other selectors never count. */
export function isConvertedSelector(selector: string): boolean {
  return CONVERTED_SELECTORS.has(selector);
}
