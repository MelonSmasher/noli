const KEY = "noli.code-wrap";
function readWrap(): boolean {
  try { return typeof localStorage !== "undefined" && localStorage.getItem(KEY) === "true"; }
  catch { return false; }
}
// Device-only reading preference, shared by mounted blocks without reparsing Markdown.
let enabled = $state(readWrap());
export const codeWrap = {
  get enabled() { return enabled; },
  toggle() {
    enabled = !enabled;
    try { localStorage.setItem(KEY, String(enabled)); } catch { /* Session preference still works when storage is unavailable. */ }
  },
};

// GFM table cells contain inline Markdown. Keep its formatting and safe links
// when copying Markdown, but use displayed values for spreadsheet formats.
function cellMarkdown(node: Node): string {
  if (node.nodeType === Node.TEXT_NODE) return (node.textContent ?? "").replace(/[\\`*_[\]]/g, "\\$&").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  if (!(node instanceof Element) || node.namespaceURI === "http://www.w3.org/2000/svg") return "";
  if (node.tagName === "BR") return "\n";
  if (node.tagName === "CODE") {
    const text = node.textContent ?? "";
    const fence = "`".repeat(Math.max(0, ...Array.from(text.matchAll(/`+/g), match => match[0].length)) + 1);
    const padding = /^[` ]|[` ]$/.test(text) ? " " : "";
    return `${fence}${padding}${text}${padding}${fence}`;
  }
  const content = Array.from(node.childNodes, cellMarkdown).join("");
  if (node.tagName === "STRONG" || node.tagName === "B") return `**${content}**`;
  if (node.tagName === "EM" || node.tagName === "I") return `*${content}*`;
  if (node.tagName === "DEL" || node.tagName === "S") return `~~${content}~~`;
  const href = node.tagName === "A" ? node.getAttribute("href") : null;
  if (href && /^https?:/i.test(href)) return `[${content}](<${href.replace(/ /g, "%20").replace(/>/g, "%3E")}>)`;
  return content;
}

/** Serialize displayed table data, not agent HTML or the trusted action controls. */
export function tableText(table: HTMLTableElement, format: "markdown" | "tsv" | "csv"): string {
  const rows = Array.from(table.rows, row => Array.from(row.cells, cell => {
    if (format === "markdown") return cellMarkdown(cell).trim();
    const copy = cell.cloneNode(true) as HTMLElement;
    for (const br of copy.querySelectorAll("br")) br.replaceWith("\n");
    return copy.textContent ?? "";
  }));
  if (!rows.length) return "";
  if (format === "markdown") {
    const line = (cells: string[]) => `| ${cells.map(value => value.replace(/\|/g, "\\|").replace(/\r?\n/g, "<br>")).join(" | ")} |`;
    return [line(rows[0]!), line(rows[0]!.map(() => "---")), ...rows.slice(1).map(line)].join("\n");
  }
  const delimiter = format === "csv" ? "," : "\t";
  return rows.map(row => row.map(value => {
    // Agent-authored data must remain data when pasted into a spreadsheet.
    const safe = /^[=+\-@\t\r]/.test(value) ? `'${value}` : value;
    return safe.includes(delimiter) || /["\r\n]/.test(safe) ? `"${safe.replace(/"/g, '""')}"` : safe;
  }).join(delimiter)).join(format === "csv" ? "\r\n" : "\n");
}
