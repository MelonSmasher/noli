import { parseContextReferences } from "./context-references";
export type ComposerReference = { kind: "skill" | "file" | "context"; value: string; label: string; source: string; start: number; end: number };
export type ComposerTrigger = { kind: "slash" | "skill" | "file" | "thread"; query: string; start: number; end: number };

export function validWorkspacePath(path: string): boolean {
  return !!path && !path.startsWith("/") && !path.includes("\\") && !/[\u0000-\u001f\u007f]/.test(path)
    && !/^[a-z][a-z\d+.-]*:/i.test(path) && path.split("/").every(part => !!part && part !== "." && part !== "..");
}

export function fileReferenceSource(path: string): string {
  const label = path.split("/").at(-1)!.replace(/[\\\[\]]/g, "\\$&");
  const href = path.split("/").map(part => encodeURIComponent(part).replace(/[!'()*]/g, char => `%${char.charCodeAt(0).toString(16).toUpperCase()}`)).join("/");
  return `[${label}](${href})`;
}

/** Canonical source text is the persisted and submitted representation, not DOM HTML. */
export function composerReferences(text: string): ComposerReference[] {
  const references: ComposerReference[] = parseContextReferences(text).map(ref => ({ kind: "context", value: ref.source, label: ref.reference.label, source: ref.source, start: ref.start, end: ref.end }));
  // Ignore fenced/inline code and escaped tokens; source offsets stay unchanged.
  const pattern = /```[\s\S]*?(?:```|$)|~~~[\s\S]*?(?:~~~|$)|`+[^`]*`+|\\.|\/skill:([\p{L}\p{N}_:.-]+)|\[((?:\\.|[^\]\\]){1,512})\]\(([^\s)]+)\)/gu;
  for (const match of text.matchAll(pattern)) {
    const start = match.index!;
    if (start && !/[\s([{]/.test(text[start - 1]!)) continue;
    if (match[1]) {
      if (text[start + match[0].length] && !/[\s),.;!?\]}]/.test(text[start + match[0].length]!)) continue;
      references.push({ kind: "skill", value: match[1], label: match[1], source: match[0], start, end: start + match[0].length });
    } else if (match[2] && match[3]) {
      let path: string;
      try { path = decodeURIComponent(match[3]); } catch { continue; }
      const label = match[2].replace(/\\(.)/g, "$1");
      if (!validWorkspacePath(path) || label !== path.split("/").at(-1)) continue;
      references.push({ kind: "file", value: path, label, source: match[0], start, end: start + match[0].length });
    }
  }
  return references.sort((a, b) => a.start - b.start);
}

/** Treat unfinished code as literal while typing, including variable-length fences. */
export function literalAt(text: string, position: number): boolean {
  let fence: { marker: string; length: number } | null = null;
  let inline = 0;
  const references = composerReferences(text);
  let referenceIndex = 0;
  for (let i = 0; i <= position;) {
    while (referenceIndex < references.length && references[referenceIndex]!.end <= i) referenceIndex++;
    const reference = references[referenceIndex];
    if (!fence && !inline && reference?.start === i) { i = reference.end; continue; }
    const lineStart = i === 0 || text[i - 1] === "\n";
    if (lineStart && !inline) {
      const end = text.indexOf("\n", i);
      const line = text.slice(i, end < 0 ? text.length : end);
      const match = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
      if (match && (!fence || (match[1]![0] === fence.marker && match[1]!.length >= fence.length && !match[2]!.trim()))) {
        if (position < i + line.length) return true;
        fence = fence ? null : { marker: match[1]![0]!, length: match[1]!.length };
        i += line.length + 1;
        continue;
      }
      if (!fence && /^(?: {4}|\t)/.test(line) && position < i + line.length) return true;
    }
    if (fence) {
      if (i === position) return true;
      i++;
    } else if (!inline && text[i] === "\\") {
      if (position === i + 1) return true;
      i += 2;
    } else if (text[i] === "`") {
      let end = i + 1;
      while (text[end] === "`") end++;
      const length = end - i;
      if (!inline) inline = length;
      else if (inline === length) inline = 0;
      i = end;
    } else {
      if (i === position) return inline > 0;
      i++;
    }
  }
  return fence !== null || inline > 0;
}

export function composerTrigger(text: string, cursor: number): ComposerTrigger | null {
  cursor = Math.max(0, Math.min(cursor, text.length));
  if (composerReferences(text).some(ref => cursor > ref.start && cursor <= ref.end && (ref.kind !== "skill" || /\s/.test(text[ref.end] ?? "")))) return null;
  const lineStart = text.lastIndexOf("\n", cursor - 1) + 1;
  const line = text.slice(lineStart, cursor);
  if (/^\/\S*$/.test(line) && !literalAt(text, lineStart)) return { kind: "slash", query: line.slice(1), start: lineStart, end: cursor };
  // Inline slash completion and T3's `$` shortcut select native OMP skills.
  const skill = /(?:^|[\s([{])([$\/])([\p{L}\p{N}_:.-]*)$/u.exec(line);
  if (skill && (skill[1] === "/" || !/^\d[\d_]*(?:[kKmMbBtT]|[eE]\d+)?$/.test(skill[2]!))) {
    const start = cursor - skill[2]!.length - 1;
    return literalAt(text, start) ? null : { kind: "skill", query: skill[2]!, start, end: cursor };
  }
  const token = /(?:^|[\s([{])([@#])([^\s@]*)$/.exec(line);
  if (!token) return null;
  const query = token[2]!, start = cursor - query.length - 1;
  if (literalAt(text, start)) return null;
  if (token[1] === "#") {
    // Issue numbers and Markdown headings are prose, not implicit context.
    if (query.includes("#") || /^\d/.test(query) || /^\d/.test(text.slice(start + 1)) || (!line.slice(0, start - lineStart).trim() && /\s/.test(text[start + 1] ?? ""))) return null;
    return { kind: "thread", query, start, end: cursor };
  }
  return { kind: "file", query, start, end: cursor };
}

/** Exact/prefix matches lead; subsequence matching makes skill names discoverable. */
export function referenceSearchScore(query: string, name: string, description = ""): number {
  const q = query.toLowerCase(), n = name.toLowerCase();
  if (!q) return 1;
  if (n === q) return 1000;
  if (n.startsWith(q)) return 800 - n.length;
  if (n.includes(q)) return 600 - n.indexOf(q);
  let cursor = 0;
  for (const char of n) if (char === q[cursor]) cursor++;
  if (cursor === q.length) return 300 - n.length;
  return description.toLowerCase().includes(q) ? 100 : 0;
}
