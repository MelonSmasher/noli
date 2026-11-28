import { expect, test } from "bun:test";
import { diffHunkTitle, diffLineRange, parseDiffLines } from "./diff-lines";

test("new files reference real added lines without zero old coordinates", () => {
  const lines = parseDiffLines("diff --git a/new b/new\nnew file mode 100644\n--- /dev/null\n+++ b/new\n@@ -0,0 +1,2 @@\n+first\n+second\n");
  expect(lines.filter(line => line.newLine !== undefined).map(line => [line.text, line.newLine, line.oldLine])).toEqual([["+first", 1, undefined], ["+second", 2, undefined]]);
  expect(diffLineRange(lines)).toEqual({ lineStart: 1, lineEnd: 2 });
});

test("deleted files reference old lines, never an invented current line", () => {
  const lines = parseDiffLines("--- a/removed\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-first\n-second\n\\ No newline at end of file\n");
  expect(lines.filter(line => line.oldLine !== undefined).map(line => [line.text, line.oldLine, line.newLine])).toEqual([["-first", 1, undefined], ["-second", 2, undefined]]);
  expect(diffLineRange(lines)).toEqual({ lineStart: 1, lineEnd: 2 });
});

test("no-final-newline metadata consumes neither side of a replacement hunk", () => {
  const lines = parseDiffLines("@@ -4,2 +7,2 @@\n-old\n\\ No newline at end of file\n+new\n\\ No newline at end of file\n tail\n");
  expect(lines.map(line => [line.kind, line.oldLine, line.newLine])).toEqual([
    ["hunk", undefined, undefined], ["del", 4, undefined], ["meta", undefined, undefined],
    ["add", undefined, 7], ["meta", undefined, undefined], ["ctx", 5, 8],
  ]);
  expect(diffLineRange(lines)).toEqual({ lineStart: 7, lineEnd: 8 });
});

test("file metadata and text outside valid hunk counts have no coordinates", () => {
  const lines = parseDiffLines("--- a/a\n+++ b/a\n+outside\n@@ malformed\n outside\n@@ -1 +1 @@\n same\n trailing\n+overflow\n");
  expect(lines.filter(line => line.oldLine !== undefined || line.newLine !== undefined).map(line => line.text)).toEqual([" same"]);
  expect(diffLineRange(lines.filter(line => line.text !== " same"))).toEqual({});
});

test("hunk titles prefer function context and fall back to line ranges", () => {
  expect(diffHunkTitle("@@ -4,2 +7,3 @@ function openThread(row) {")).toBe("function openThread(row) {");
  expect(diffHunkTitle("@@ -4,2 +7,3 @@   ")).toBe("-4,2 +7,3");
  expect(diffHunkTitle("@@ -1 +1 @@")).toBe("-1 +1");
  expect(diffHunkTitle("@@ malformed")).toBe("@@ malformed");
});
