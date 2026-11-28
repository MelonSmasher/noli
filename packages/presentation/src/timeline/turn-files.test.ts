import { expect, test } from "bun:test";
import { turnFileDirectories, turnFileTotals, turnFileTree, type TurnFileTreeNode } from "./turn-files";
import type { TurnFile } from "./turn-presentation";

const file = (path: string, additions: number, removals: number): TurnFile => ({ path, additions, removals, diff: "" });
/** A tree as `name +a −d` lines, indented by depth. */
const outline = (nodes: readonly TurnFileTreeNode[], depth = 0): string[] => nodes.flatMap(node => node.kind === "directory"
  ? [`${"  ".repeat(depth)}${node.name}/ +${node.additions} −${node.removals}`, ...outline(node.children, depth + 1)]
  : [`${"  ".repeat(depth)}${node.name} +${node.file.additions} −${node.file.removals}`]);

test("totals sum every file's additions and removals", () => {
  expect(turnFileTotals([file("e2e/login.spec.ts", 1, 1), file("docs/testing.md", 2, 1)])).toEqual({ additions: 3, removals: 2 });
  expect(turnFileTotals([])).toEqual({ additions: 0, removals: 0 });
});

test("the tree puts directories before files, sorts by name numerically and totals each directory", () => {
  const tree = turnFileTree([file("e2e/login.spec.ts", 1, 1), file("docs/testing.md", 2, 1), file("README.md", 4, 0), file("docs/step10.md", 1, 0), file("docs/step9.md", 1, 0)]);
  expect(outline(tree)).toEqual([
    "docs/ +4 −1",
    "  step9.md +1 −0",
    "  step10.md +1 −0",
    "  testing.md +2 −1",
    "e2e/ +1 −1",
    "  login.spec.ts +1 −1",
    "README.md +4 −0",
  ]);
  // A file keeps its recorded path, which the Changes view matches.
  expect(tree.at(-1)).toMatchObject({ kind: "file", path: "README.md" });
});

test("single-directory chains compact, absolute and Windows paths make no empty segment", () => {
  const tree = turnFileTree([file("/repo/app/src/lib/a.ts", 1, 0), file("/repo/app/src/lib/b.ts", 0, 2), file("C:\\work\\x.ts", 1, 1)]);
  expect(outline(tree)).toEqual([
    "C:/work/ +1 −1",
    "  x.ts +1 −1",
    "repo/app/src/lib/ +1 −2",
    "  a.ts +1 −0",
    "  b.ts +0 −2",
  ]);
  // A compacted directory is named by its innermost path.
  expect(turnFileDirectories(tree)).toEqual(["C:/work", "repo/app/src/lib"]);
});

test("directories nest and list outermost first", () => {
  const tree = turnFileTree([file("src/a/x.ts", 1, 0), file("src/b/y.ts", 1, 0), file("src/z.ts", 1, 0)]);
  expect(outline(tree)).toEqual(["src/ +3 −0", "  a/ +1 −0", "    x.ts +1 −0", "  b/ +1 −0", "    y.ts +1 −0", "  z.ts +1 −0"]);
  expect(turnFileDirectories(tree)).toEqual(["src", "src/a", "src/b"]);
});
