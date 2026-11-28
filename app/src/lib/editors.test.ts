import { expect, test } from "bun:test";
import { slashCommands } from "@melonsmasher/noli-presentation/composer";
import { editorCommand, editorSlashCommands, orderedEditors, type EditorInfo } from "./editors";

const catalog: EditorInfo[] = [
  { id: "vscode", name: "VS Code", command: "code" },
  { id: "zed", name: "Zed", command: "zed" },
  { id: "files", name: "Finder", command: "files" },
  { id: "vim", name: "Vim", command: "vim" },
  { id: "terminal", name: "Terminal", command: "terminal" },
];

test("remote launchers exclude local-only applications without losing preference order", () => {
  expect(orderedEditors(catalog, "zed", false).map(e => e.id)).toEqual(["zed", "vscode", "files", "vim", "terminal"]);
  expect(orderedEditors(catalog, "files", true).map(e => e.id)).toEqual(["vscode", "zed", "terminal"]);
  expect(orderedEditors(catalog, "terminal", true).map(e => e.id)).toEqual(["terminal", "vscode", "zed"]);
  expect(orderedEditors(catalog, "uninstalled", false)).toEqual(catalog);
  expect(catalog[0]!.id).toBe("vscode");
});

test("only installed exact editor tokens are intercepted, arguments are distinguished", () => {
  expect(editorCommand(" /code \n", catalog)?.editor.id).toBe("vscode");
  expect(editorCommand("/vim", catalog)?.hasArguments).toBe(false);
  expect(editorCommand("/zed\nother content", catalog)?.hasArguments).toBe(true);
  for (const text of ["/code-extra", "Please /code", "/cursor", "/toString"]) expect(editorCommand(text, catalog)).toBeNull();
  expect(editorCommand("/files", orderedEditors(catalog, null, true))).toBeNull();
});

test("dynamic slash names supersede agent conflicts only while installed and supported", () => {
  const native = [{ name: "code", source: "OMP" }, { name: "compact", source: "OMP" }];
  expect(slashCommands(native, editorSlashCommands(catalog)).filter(c => c.name === "code")).toEqual([{ name: "code", description: "Open this workspace in VS Code", source: "Noli" }]);
  expect(slashCommands(native, editorSlashCommands([])).find(c => c.name === "code")?.source).toBe("OMP");
  expect(slashCommands(native, editorSlashCommands(orderedEditors(catalog, null, true))).some(c => c.name === "vim")).toBe(false);
});

test("remote Vim availability belongs to the server and requires a local terminal", () => {
  const iterm = { id: "iterm2", name: "iTerm2", command: "iterm2" };
  expect(orderedEditors([iterm], null, true, ["nvim", "vim", "arbitrary"]).map(e => e.id)).toEqual(["terminal", "nvim", "vim"]);
  expect(orderedEditors([], null, true, ["vim"])).toEqual([]);
  expect(orderedEditors(catalog, null, true, []).some(e => e.id === "vim")).toBe(false);
  expect(orderedEditors([...catalog, iterm], null, false).filter(e => ["terminal", "iterm2"].includes(e.id)).map(e => e.id)).toEqual(["terminal"]);
});

test("Linux terminal preferences do not become duplicate Open or slash entries", () => {
  const installed = [...catalog, { id: "terminal:kitty", name: "Kitty", command: "terminal" }, { id: "terminal:foot", name: "foot", command: "terminal" }];
  for (const remote of [false, true]) {
    const available = orderedEditors(installed, "terminal:kitty", remote);
    expect(available.filter(e => e.command === "terminal").map(e => e.id)).toEqual(["terminal"]);
    expect(available.some(e => e.id.startsWith("terminal:"))).toBe(false);
  }
});
