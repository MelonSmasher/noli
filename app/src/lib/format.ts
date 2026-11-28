// Small display helpers shared by components.

// `toLocaleDateString` with options builds a formatter per call; a sidebar of
// old threads formats hundreds of dates per render. Same locale and options.
const shortDate = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });

export function relativeTime(ms: number, now: number = Date.now()): string {
  const diff = Math.max(0, now - ms);
  const s = Math.floor(diff / 1000);
  if (s < 45) return "now";
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h`;
  const d = Math.floor(h / 24);
  if (d < 7) return `${d}d`;
  const w = Math.floor(d / 7);
  if (w < 5) return `${w}w`;
  return shortDate.format(ms);
}

export function clockTime(ms: number): string {
  return new Date(ms).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
}

export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} ${bytes === 1 ? "byte" : "bytes"}`;
  const unit = bytes < 1024 * 1024 ? "KiB" : "MiB";
  const size = bytes / (unit === "KiB" ? 1024 : 1024 * 1024);
  return `${size.toLocaleString(undefined, { maximumFractionDigits: 1 })} ${unit}`;
}

export function usd(n: number): string {
  if (n === 0) return "$0";
  if (n < 0.01) return `$${n.toFixed(4)}`;
  return `$${n.toFixed(2)}`;
}

/** The argument most worth showing inline for a tool call, if any. */
export function toolArgSummary(name: string, args: unknown): string | null {
  if (typeof args !== "object" || args === null) return null;
  const a = args as Record<string, unknown>;
  const keys = ["command", "path", "file_path", "pattern", "query", "url", "cmd", "glob"];
  for (const k of keys) {
    const v = a[k];
    if (typeof v === "string" && v.length > 0) return v;
  }
  if (name === "edit" || name === "write") {
    const v = a.input ?? a.content;
    if (typeof v === "string") return v.split("\n")[0] ?? null;
  }
  return null;
}

export function basename(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
}
