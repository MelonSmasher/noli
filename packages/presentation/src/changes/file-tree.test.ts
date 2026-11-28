import { expect, test } from "bun:test";
import { buildChangeTree } from "./file-tree";

test("groups nested paths, sorts directories first and preserves file identity", () => {
  const nestedFile = { path: "src/lib/a.ts", additions: 3 };
  const files = [{ path: "z.ts", additions: 1 }, { path: "src/z.ts", additions: 2 }, nestedFile, { path: "src/a.ts", additions: 4 }, { path: ".gitignore", additions: 5 }];
  const tree = buildChangeTree(files);
  expect(tree.map(node => node.path)).toEqual(["src", ".gitignore", "z.ts"]);
  const src = tree[0];
  if (src?.type !== "directory") throw new Error("Expected directory");
  expect(src.children.map(node => node.path)).toEqual(["src/lib", "src/a.ts", "src/z.ts"]);
  const lib = src.children[0];
  if (lib?.type !== "directory") throw new Error("Expected nested directory");
  expect(lib.children).toEqual([{ type: "file", name: "a.ts", path: "src/lib/a.ts", file: nestedFile }]);
  const nested = lib.children[0];
  if (nested?.type !== "file") throw new Error("Expected nested file");
  expect(nested.file).toBe(nestedFile);
  expect(files.map(file => file.path)).toEqual(["z.ts", "src/z.ts", "src/lib/a.ts", "src/a.ts", ".gitignore"]);
});

test("empty and filtered trees contain no empty directories or conflated basenames", () => {
  expect(buildChangeTree([])).toEqual([]);
  const tree = buildChangeTree([{ path: "one/a.ts" }, { path: "two/a.ts" }]);
  expect(tree.flatMap(node => node.type === "directory" ? node.children.map(child => child.path) : [node.path])).toEqual(["one/a.ts", "two/a.ts"]);
  expect(buildChangeTree([{ path: "two/a.ts" }]).map(node => node.path)).toEqual(["two"]);
});

test("file-to-directory replacements retain the deleted file and its new descendants", () => {
  const removed = { path: "config", kind: "deleted" };
  const added = { path: "config/app.toml", kind: "added" };
  const tree = buildChangeTree([removed, added]);
  expect(tree.map(node => [node.type, node.path])).toEqual([["directory", "config"], ["file", "config"]]);
  const directory = tree[0];
  if (directory?.type !== "directory") throw new Error("Expected replacement directory");
  expect(directory.children[0]).toEqual({ type: "file", name: "app.toml", path: added.path, file: added });
  expect(tree[1]).toEqual({ type: "file", name: "config", path: removed.path, file: removed });
});
