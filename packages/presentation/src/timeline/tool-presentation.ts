import type { ToolResultInfo } from "@melonsmasher/noli-contracts";

export function mergeToolResults(inline: ToolResultInfo | null | undefined, separate: ToolResultInfo): ToolResultInfo {
  const inlineFailure = inline?.is_error && !inline.interruption;
  const separateFailure = separate.is_error && !separate.interruption;
  return {
    text: inlineFailure ? inline!.text : separateFailure ? separate.text : inline?.is_error ? inline.text : separate.text,
    is_error: Boolean(inline?.is_error || separate.is_error),
    interruption: inlineFailure || separateFailure ? undefined : inline?.interruption ?? separate.interruption,
  };
}

export type ToolSection = { title: string; text: string; language?: string; diff?: boolean };
const record = (value: unknown): Record<string, unknown> => value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
export function toolSections(name: string, args: unknown): ToolSection[] {
  const a = record(args);
  const text = (key: string) => typeof a[key] === "string" ? a[key] as string : "";
  const path = text("path") || text("file_path");
  const tool = name.split(/[.:/]/).at(-1);
  if (tool === "bash" || tool === "shell" || tool === "exec") return text("command") ? [{ title: text("cwd") || "Command", text: text("command"), language: "bash" }] : [];
  if (tool === "write" && text("content")) return [{ title: path || "File content", text: text("content"), language: fileLanguage(path) }];
  if (tool === "edit" || tool === "apply_patch") {
    if (Array.isArray(a.perFileDiffPreview)) {
      const previews = a.perFileDiffPreview.flatMap(value => {
        const file = record(value);
        if (typeof file.path !== "string") return [];
        if (typeof file.diff === "string" && file.diff) return [{ title: file.path, text: file.diff, language: fileLanguage(file.path), diff: true }];
        if (typeof file.error === "string") return [{ title: file.path, text: `Preview unavailable: ${file.error}`, language: "plaintext", diff: false }];
        return [];
      });
      if (previews.length) return previews;
    }
    if (text("previewDiff")) return [{ title: path || "Proposed edit", text: text("previewDiff"), language: fileLanguage(path), diff: true }];
    if (text("old_string") || text("new_string")) return [{ title: path || "Proposed edit", text: text("old_string").split("\n").map(s => `-${s}`).concat(text("new_string").split("\n").map(s => `+${s}`)).join("\n"), language: fileLanguage(path), diff: true }];
    if (text("input")) return text("input").split(/(?=^\[[^\n]+\]\s*$)/m).filter(s => s.trim()).map(chunk => {
      const match = /^\[([^\n]+?)(?:#[A-Fa-f0-9]+)?\]\s*\n/.exec(chunk);
      return { title: match?.[1] || "Proposed edit", text: match ? chunk.slice(match[0].length) : chunk, language: fileLanguage(match?.[1] || path), diff: true };
    });
    if (text("patch") || text("diff")) return [{ title: path || "Proposed edit", text: text("patch") || text("diff"), language: fileLanguage(path), diff: true }];
  }
  if (tool === "todo") {
    const sections: ToolSection[] = [];
    if (Array.isArray(a.list)) for (const phase of a.list) { const p = record(phase); if (Array.isArray(p.items)) sections.push({title: String(p.phase || "Tasks"), text: p.items.filter(i => typeof i === "string").map(i => `☐ ${i}`).join("\n")}); }
    if (Array.isArray(a.items)) sections.push({title: text("phase") || "Tasks", text: a.items.filter(i => typeof i === "string").map(i => `☐ ${i}`).join("\n")});
    if (text("task")) sections.push({title: text("op") || "Task", text: text("task")});
    return sections;
  }
  if (tool === "grep" || tool === "web_search") return [{ title: path || "Search", text: text("pattern") || text("query") }].filter(s => s.text);
  if (tool === "eval") return text("code") ? [{ title: "Code", text: text("code"), language: text("language") === "py" ? "python" : "javascript" }] : [];
  return path ? [{ title: "Location", text: path }] : [];
}
export function fileLanguage(path: string): string {
  const ext = path.replace(/:[^/]*$/, "").split(".").at(-1)?.toLowerCase();
  return ({ts:"typescript",tsx:"typescript",js:"javascript",jsx:"javascript",rs:"rust",py:"python",json:"json",jsonc:"json",html:"xml",svelte:"xml",xml:"xml",css:"css",sh:"bash",bash:"bash",yaml:"yaml",yml:"yaml",toml:"ini",md:"markdown",sql:"sql",go:"go",c:"c",h:"c",cpp:"cpp",swift:"swift"} as Record<string,string>)[ext || ""] || "plaintext";
}
export function readableOutput(text: string): string {
  try {
    const value: unknown = JSON.parse(text);
    const obj = record(value);
    const content = Array.isArray(value) ? value : obj.content;
    if (Array.isArray(content) && content.every(v => record(v).type === "text" && typeof record(v).text === "string")) return content.map(v => record(v).text).join("\n\n");
    for (const key of ["text", "output", "message"]) if (typeof obj[key] === "string") return obj[key] as string;
  } catch { /* Plain output is already readable. */ }
  return text;
}
