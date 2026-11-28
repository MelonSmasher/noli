export type DiffLineKind = "add" | "del" | "hunk" | "meta" | "ctx";
export interface DiffLine {
  kind: DiffLineKind;
  text: string;
  oldLine?: number;
  newLine?: number;
}

/** Use the function context when Git provides one, otherwise retain the exact line range. */
export function diffHunkTitle(header: string): string {
  const match = /^@@\s+(.+?)\s+@@\s*(.*)$/.exec(header);
  return match ? match[2]?.trim() || match[1] || header : header;
}

/** Coordinates exist only for actual lines consumed by a valid unified hunk. */
export function parseDiffLines(diff: string): DiffLine[] {
  let oldLine = 0, newLine = 0, oldRemaining = 0, newRemaining = 0;
  return diff.replace(/\n$/, "").split("\n").map(text => {
    const header = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(text);
    if (header) {
      oldLine = Number(header[1]); newLine = Number(header[3]);
      oldRemaining = Number(header[2] ?? 1); newRemaining = Number(header[4] ?? 1);
      return { kind: "hunk", text };
    }
    if (text.startsWith("\\")) return { kind: "meta", text };
    const line: DiffLine = { kind: "meta", text };
    if (oldRemaining > 0 || newRemaining > 0) {
      if (text.startsWith(" ") && oldRemaining > 0 && newRemaining > 0 && oldLine > 0 && newLine > 0) {
        line.kind = "ctx"; line.oldLine = oldLine++; line.newLine = newLine++;
        oldRemaining--; newRemaining--;
      } else if (text.startsWith("-") && oldRemaining > 0 && oldLine > 0) {
        line.kind = "del"; line.oldLine = oldLine++; oldRemaining--;
      } else if (text.startsWith("+") && newRemaining > 0 && newLine > 0) {
        line.kind = "add"; line.newLine = newLine++; newRemaining--;
      } else { oldRemaining = 0; newRemaining = 0; }
    }
    return line;
  });
}

/** Prefer current-file coordinates; a deletion-only hunk references old lines. */
export function diffLineRange(lines: DiffLine[]): { lineStart?: number; lineEnd?: number } {
  let first = Infinity, last = 0;
  const useNew = lines.some(line => line.newLine !== undefined);
  for (const line of lines) {
    const position = useNew ? line.newLine : line.oldLine;
    if (position !== undefined) { first = Math.min(first, position); last = Math.max(last, position); }
  }
  return last ? { lineStart: first, lineEnd: last } : {};
}
