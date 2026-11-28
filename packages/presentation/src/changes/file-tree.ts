export type ChangeTreeNode<T extends { path: string }> =
  | { type: "directory"; name: string; path: string; children: ChangeTreeNode<T>[] }
  | { type: "file"; name: string; path: string; file: T };

/** Group workspace paths without changing their identity or copying file records. */
export function buildChangeTree<T extends { path: string }>(files: readonly T[]): ChangeTreeNode<T>[] {
  const root: ChangeTreeNode<T>[] = [];
  const directories = new Map<string, ChangeTreeNode<T> & { type: "directory" }>();
  for (const file of files) {
    const parts = file.path.split("/");
    const name = parts.pop() ?? file.path;
    let children = root;
    let path = "";
    for (const part of parts) {
      path = path ? `${path}/${part}` : part;
      let directory = directories.get(path);
      if (!directory) {
        directory = { type: "directory", name: part, path, children: [] };
        directories.set(path, directory);
        children.push(directory);
      }
      children = directory.children;
    }
    children.push({ type: "file", name, path: file.path, file });
  }
  function sort(nodes: ChangeTreeNode<T>[]) {
    nodes.sort((a, b) => a.type === b.type ? a.name.localeCompare(b.name) : a.type === "directory" ? -1 : 1);
    for (const node of nodes) if (node.type === "directory") sort(node.children);
  }
  sort(root);
  return root;
}
