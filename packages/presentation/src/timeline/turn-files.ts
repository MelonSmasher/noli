// The changed-files card under a turn's final answer: its totals and its
// directory tree, after T3 Code's `turnDiffTree` (`summarizeTurnDiffStats`,
// `buildTurnDiffTree`).
import type { TurnFile } from "./turn-presentation";

export type TurnFileTotals = { additions: number; removals: number };
export type TurnFileTreeNode =
  | { kind: "directory"; name: string; path: string; additions: number; removals: number; children: TurnFileTreeNode[] }
  | { kind: "file"; name: string; path: string; file: TurnFile };

/** Lines added and removed across a turn's recorded edits. */
export function turnFileTotals(files: readonly TurnFile[]): TurnFileTotals {
  let additions = 0, removals = 0;
  for (const file of files) { additions += file.additions; removals += file.removals; }
  return { additions, removals };
}

type Directory = { name: string; path: string; additions: number; removals: number; directories: Map<string, Directory>; files: TurnFileTreeNode[] };
type DirectoryNode = Extract<TurnFileTreeNode, { kind: "directory" }>;
const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
const byName = (a: { name: string }, b: { name: string }) => collator.compare(a.name, b.name);

function nodes(directory: Directory): TurnFileTreeNode[] {
  const directories = [...directory.directories.values()].sort(byName).map((child): TurnFileTreeNode => {
    let node: DirectoryNode = { kind: "directory", name: child.name, path: child.path, additions: child.additions, removals: child.removals, children: nodes(child) };
    // A directory whose only entry is a directory reads as one segment: `src/lib`.
    for (let only: TurnFileTreeNode | undefined = node.children[0]; node.children.length === 1 && only?.kind === "directory"; only = node.children[0]) {
      node = { ...only, name: `${node.name}/${only.name}` };
    }
    return node;
  });
  return [...directories, ...[...directory.files].sort(byName)];
}

/**
 * A turn's files as a tree: directories first, then files, each by name in
 * numeric order. A directory carries the totals of everything under it, and a
 * chain of single directories compacts into one node. Paths split on `/` or
 * `\`; an absolute path's leading separator makes no empty directory.
 */
export function turnFileTree(files: readonly TurnFile[]): TurnFileTreeNode[] {
  const root: Directory = { name: "", path: "", additions: 0, removals: 0, directories: new Map(), files: [] };
  for (const file of files) {
    const segments = file.path.replaceAll("\\", "/").split("/").filter(Boolean);
    const name = segments.pop();
    if (!name) continue;
    let directory = root;
    for (const segment of segments) {
      let next = directory.directories.get(segment);
      if (!next) {
        next = { name: segment, path: directory.path ? `${directory.path}/${segment}` : segment, additions: 0, removals: 0, directories: new Map(), files: [] };
        directory.directories.set(segment, next);
      }
      next.additions += file.additions;
      next.removals += file.removals;
      directory = next;
    }
    directory.files.push({ kind: "file", name, path: file.path, file });
  }
  return nodes(root);
}

/** Every directory's path in `tree`, outermost first: what "Expand all folders" opens. */
export function turnFileDirectories(tree: readonly TurnFileTreeNode[]): string[] {
  return tree.flatMap(node => node.kind === "directory" ? [node.path, ...turnFileDirectories(node.children)] : []);
}
