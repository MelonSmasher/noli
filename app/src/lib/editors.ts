import type { CommandOption } from "@melonsmasher/noli-contracts";

export interface EditorInfo {
  id: string;
  name: string;
  command: string;
}

/** Native discovery supplies the initial popularity order. Never mutate that catalog. */
export function orderedEditors(catalog: EditorInfo[], lastUsed: string | null, remote: boolean, remoteEditors: string[] = []): EditorInfo[] {
  const available = remote ? catalog.filter(editor => ["vscode", "cursor", "windsurf", "zed", "terminal"].includes(editor.id)) : catalog.filter(editor => editor.id !== "iterm2" && !editor.id.startsWith("terminal:"));
  if (!available.some(editor => editor.id === "terminal") && catalog.some(editor => editor.id === "iterm2")) available.push({ id: "terminal", name: "Terminal", command: "terminal" });
  if (remote && available.some(editor => editor.id === "terminal")) {
    for (const id of ["nvim", "vim"]) if (remoteEditors.includes(id)) available.push({ id, name: id === "nvim" ? "Neovim" : "Vim", command: id });
  }
  const last = available.findIndex(editor => editor.id === lastUsed);
  if (last > 0) available.unshift(...available.splice(last, 1));
  return available;
}

export function editorCommand(text: string, available: EditorInfo[]) {
  const match = /^\/(\S+)([\s\S]*)$/.exec(text.trim());
  if (!match) return null;
  const editor = available.find(editor => editor.command === match[1]);
  return editor ? { editor, hasArguments: match[2]!.trim().length > 0 } : null;
}

/** Desktop-only `/command` entries that open the workspace in an installed editor. */
export function editorSlashCommands(available: EditorInfo[]): CommandOption[] {
  return available.map(editor => ({ name: editor.command, description: `Open this workspace in ${editor.name}`, source: "Noli" }));
}
