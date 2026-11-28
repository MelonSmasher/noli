import { expect, test } from "bun:test";
import { composerReferences, composerTrigger, fileReferenceSource, referenceSearchScore, validWorkspacePath } from "./composer-references";

test("selected file references preserve spaces, punctuation and full paths", () => {
  for (const path of ["src/main.ts", "docs/my notes (draft).md", "src/[widget]#1.ts", "résumé.md"]) {
    const source = fileReferenceSource(path);
    expect(composerReferences(`Fix ${source} please`)).toEqual([{ kind: "file", value: path, label: path.split("/").at(-1)!, source, start: 4, end: 4 + source.length }]);
  }
});

test("unsafe paths and unrelated links cannot become workspace references", () => {
  for (const path of ["/etc/passwd", "../outside", "src/../secret", "https://example.com", "a\\b", "a\u0000b"]) expect(validWorkspacePath(path)).toBe(false);
  for (const source of ["[passwd](/etc/passwd)", "[outside](../outside)", "[main.ts](https://example.com/main.ts)", "[different](src/main.ts)", "[x](%ZZ)"]) expect(composerReferences(source)).toEqual([]);
});

test("skill chips preserve native invocation and do not reinterpret code", () => {
  expect(composerReferences("/skill:work inspect").map(ref => ref.source)).toEqual(["/skill:work"]);
  expect(composerReferences("Use /skill:team:review now").map(ref => ref.value)).toEqual(["team:review"]);
  expect(composerReferences("`/skill:work` \\/skill:work\n```\n/skill:work\n```\n[email](https://example.com)")).toEqual([]);
});

test("caret autocomplete replaces only the active token on its line", () => {
  expect(composerTrigger("first line\n/rev suffix", 15)).toEqual({ kind: "slash", query: "rev", start: 11, end: 15 });
  expect(composerTrigger("Fix @src/ma now", 11)).toEqual({ kind: "file", query: "src/ma", start: 4, end: 11 });
  expect(composerTrigger("email@example.com", 17)).toBeNull();
  expect(composerTrigger("/skill:work ", 8)).toBeNull();
  const source = fileReferenceSource("src/main.ts");
  expect(composerTrigger(source, source.length)).toBeNull();
});

test("inline skill completion works mid-message without stealing amounts or literals", () => {
  for (const text of ["Use $rev", "Use /rev", "Use /skill:rev", "$", "/"]) {
    const start = text.lastIndexOf(" ") + 1;
    expect(composerTrigger(text, text.length)).toEqual({ kind: text === "/" ? "slash" : "skill", query: text.slice(start + 1), start, end: text.length });
  }
  for (const text of ["Costs $5", "Costs $2k", "Costs $10_000", "price$review", "\\$review", "`$review", "```\n$review", "    $review", "https://site/rev"]) {
    expect(composerTrigger(text, text.length)).toBeNull();
  }
  expect(composerTrigger("Use $3d", 7)?.query).toBe("3d");
});

test("thread selector starts at a word boundary without stealing headings or issue numbers", () => {
  expect(composerTrigger("Compare #", 9)).toEqual({ kind: "thread", query: "", start: 8, end: 9 });
  expect(composerTrigger("Use (#remote later", 12)).toEqual({ kind: "thread", query: "remote", start: 5, end: 12 });
  expect(composerTrigger("#review", 7)).toEqual({ kind: "thread", query: "review", start: 0, end: 7 });
  for (const literal of ["# Heading", "## Heading", "###", "#123", "See #123abc", "issue#title", "https://site/#fragment", "\\#review", "Use \\#review"]) {
    expect(composerTrigger(literal, literal.length)).toBeNull();
  }
  expect(composerTrigger("# Heading", 1)).toBeNull();
  expect(composerTrigger("  # Heading", 3)).toBeNull();
  expect(composerTrigger("#123", 1)).toBeNull();
  // Workspace paths may contain # and must retain their existing selector.
  expect(composerTrigger("@src/foo#1.ts", 13)?.kind).toBe("file");
});

test("code and escaped contexts keep unfinished selector tokens literal", () => {
  for (const literal of ["`#review", "`code #review`", "``code #review", "```ts\n#review", "~~~~\n#review", "    #review", "\t#review", "```\n@src", "```\n/rev"]) {
    expect(composerTrigger(literal, literal.length)).toBeNull();
  }
  expect(composerTrigger("````\n```\n#review", 19)).toBeNull();
  const closed = "```\n#literal\n```\n#review";
  expect(composerTrigger(closed, closed.length)?.kind).toBe("thread");
  const escapedCode = "\\`literal #review";
  expect(composerTrigger(escapedCode, escapedCode.length)?.kind).toBe("thread");
});

test("atomic file labels containing backticks cannot turn following selectors into code", () => {
  const chip = fileReferenceSource("a`b.txt");
  for (const token of ["#review", "@src"]) {
    const text = `${chip} ${token}`;
    expect(composerTrigger(text, text.length)?.kind).toBe(token.startsWith("#") ? "thread" : "file");
  }
  const unfinished = `${chip} \`unfinished #review`;
  expect(composerTrigger(unfinished, unfinished.length)).toBeNull();
});

test("skill search ranks exact names before prefixes, subsequences and descriptions", () => {
  expect(referenceSearchScore("work", "work")).toBeGreaterThan(referenceSearchScore("work", "workflows"));
  expect(referenceSearchScore("rev", "review")).toBeGreaterThan(referenceSearchScore("rev", "request-evidence"));
  expect(referenceSearchScore("rev", "request-evidence")).toBeGreaterThan(referenceSearchScore("rev", "other", "review files"));
  expect(referenceSearchScore("zz", "work", "inspect files")).toBe(0);
});
