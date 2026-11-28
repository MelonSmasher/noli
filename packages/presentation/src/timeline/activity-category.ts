import type { ActivityEntry } from "./activity";
import type { ForgeChange } from "../forge/forge-change";
import { isTaskWait } from "./task-waiting";
import { bashStatus, toolStatus, type StatusKind } from "./status";
import { toolActivity, toolSentence } from "./wording";

// The work log is chronological: one row per entry, in source order (#314).
// Each entry still has a category for its icon, wording and behaviour.
export type ActivityCategory = "tools" | "waiting" | "edits" | "skills" | "memory" | "thinking" | "advisor" | "coordination" | "notes" | "forge";
/** An activity entry recording a forge write; see forge-change.ts. */
export type ForgeChangeEntry = Extract<ActivityEntry, { kind: "item" }> & { change: ForgeChange };
export function isForgeChangeEntry(entry: ActivityEntry): entry is ForgeChangeEntry {
  return entry.kind === "item" && !!entry.change;
}
function toolCategory(entry: ActivityEntry): ActivityCategory {
  if (entry.kind === "item" && entry.item.body.kind === "tool_result") return /(?:^|[.:/])(?:edit|apply_patch)$/.test(entry.item.body.tool) ? "edits" : "tools";
  if (entry.kind !== "tool") return "tools";
  if (isTaskWait(entry.block.name, entry.block.arguments)) return "waiting";
  const tool = entry.block.name.split(/[.:/]/).at(-1);
  if (tool === "edit" || tool === "apply_patch") return "edits";
  const args = entry.block.arguments;
  if (!args || typeof args !== "object" || Array.isArray(args)) return "tools";
  const a = args as Record<string, unknown>;
  const path = a.path ?? a.file_path;
  if (typeof path !== "string") return "tools";
  if ((tool === "read" || tool === "write") && /^xd:\/\/(?:retain|recall|reflect)(?=$|[/:?])/.test(path)) return "memory";
  return tool === "read" && path.startsWith("skill://") ? "skills" : "tools";
}
/** The category of one activity entry. */
export function activityCategory(entry: ActivityEntry): ActivityCategory {
  if (entry.kind === "detail") return entry.label === "Thinking" ? "thinking" : entry.label === "Advisory" ? "advisor" : /^(?:\s*IRC\b|\s*Incoming IRC\b|\s*<irc\b)/i.test(entry.text) ? "coordination" : "notes";
  if (entry.kind === "item" && entry.item.body.kind === "unrecognized") return "notes";
  if (isForgeChangeEntry(entry)) return "forge";
  return toolCategory(entry);
}

/** What a work-log entry did, for T3-style group summaries and icons (spec 3.4). */
export type ToolAction = "read" | "edit" | "command" | "code-search" | "search" | "delegate" | "skill" | "memory" | "wait" | "update" | "forge" | "other";
/** Tool names, by their last segment, and the action each counts as; other tools are "other". */
const TOOL_ACTIONS: Readonly<Record<string, ToolAction>> = {
  read: "read", write: "edit", bash: "command", shell: "command", exec: "command", eval: "command",
  grep: "code-search", search: "code-search", glob: "code-search", find: "code-search", web_search: "search", fetch: "search",
  task: "delegate", agent: "delegate", todo: "update",
};
/**
 * The action one activity entry counts as in a work group's summary. Memory,
 * skills, task waits and edits follow their category; details (thoughts,
 * advisories, notes) are updates. A `write` to an `xd://` device other than
 * memory invokes the device rather than changing a file, so it is "other".
 */
export function toolAction(entry: ActivityEntry): ToolAction {
  switch (activityCategory(entry)) {
    case "tools": break;
    case "edits": return "edit";
    case "waiting": return "wait";
    case "skills": return "skill";
    case "memory": return "memory";
    case "forge": return "forge";
    default: return "update";
  }
  const name = entry.kind === "tool" ? entry.block.name : entry.kind === "item" && entry.item.body.kind === "tool_result" ? entry.item.body.tool : null;
  if (name === null) return entry.kind === "item" && entry.item.body.kind === "bash" ? "command" : "update";
  const tool = name.split(/[.:/]/).at(-1) ?? name;
  if (tool === "write" && entry.kind === "tool") {
    const args = entry.block.arguments;
    const path = args && typeof args === "object" ? "path" in args && typeof args.path === "string" ? args.path : "file_path" in args && typeof args.file_path === "string" ? args.file_path : "" : "";
    if (path.startsWith("xd://")) return "other";
  }
  return Object.hasOwn(TOOL_ACTIONS, tool) ? TOOL_ACTIONS[tool]! : "other";
}
export function activityPreview(entry: ActivityEntry): string {
  const text = entry.kind === "tool" ? entry.block.intent || entry.block.name : entry.kind === "detail" ? entry.text : entry.label;
  return text.replace(/<[^>]+>/g, "").replace(/[*`#]/g, "").replace(/\s+/g, " ").trim().slice(0, 160);
}

/**
 * One work-log row in words (#313): an optional lead ("Thought"), the
 * sentence, its status (#315) and the glyph's name. Shared by the rendered
 * row and find/copy, so both read the same text.
 */
export interface ActivityLine { lead: string | null; text: string; status: StatusKind | null; label: string }
const ADVISOR: Readonly<Record<string, string>> = { concern: "Advisor raised a concern", warning: "Advisor raised a warning", critical: "Advisor raised a critical issue", error: "Advisor reported an error" };
// Entries are immutable: a live update replaces only the entries that changed
// and reuses the rest. Keyed by entry, an unchanged row keeps its sentence and
// line object, so live updates neither re-conjugate it nor re-render its card.
const lines = new WeakMap<ActivityEntry, ActivityLine>();
/** An entry's line, computed once per entry object and shared by the work log, find and copy. */
export function activityLine(entry: ActivityEntry): ActivityLine {
  let line = lines.get(entry);
  if (!line) lines.set(entry, line = lineOf(entry));
  return line;
}
function lineOf(entry: ActivityEntry): ActivityLine {
  if (isForgeChangeEntry(entry)) return { lead: null, text: entry.change.text, status: entry.change.status, label: entry.change.description };
  if (entry.kind === "tool") {
    const running = !!entry.running && !entry.block.result;
    const status = toolStatus({ result: entry.block.result, running, waiting: running && isTaskWait(entry.block.name, entry.block.arguments) });
    const text = toolSentence(entry.block.intent?.trim() || toolActivity(entry.block.name, entry.block.arguments), status, entry.block.result?.interruption);
    return { lead: null, text, status, label: text };
  }
  if (entry.kind === "item") {
    const body = entry.item.body;
    if (body.kind === "bash") {
      const status = bashStatus(body.exit_code);
      const text = toolSentence("Running a shell command", status);
      return { lead: null, text, status, label: body.exit_code ? `${text}. It exited with code ${body.exit_code}` : text };
    }
    if (body.kind === "tool_result") {
      const status = toolStatus({ result: body, running: false });
      const text = toolSentence(toolActivity(body.tool, null), status, body.interruption);
      return { lead: null, text, status, label: text };
    }
    const text = body.kind === "unrecognized" ? `Noli can't show this item yet: ${body.native_kind}` : activityPreview(entry);
    return { lead: null, text, status: null, label: text };
  }
  const preview = activityPreview(entry);
  const category = activityCategory(entry);
  if (category === "thinking" || category === "advisor") {
    const lead = category === "thinking" ? entry.active ? "Thinking" : "Thought"
      : entry.active ? "Advisor is reviewing" : ADVISOR[entry.severity?.toLowerCase() ?? ""] ?? "Advisor noted";
    return { lead, text: preview, status: entry.active ? "running" : "done", label: lead };
  }
  return { lead: null, text: preview, status: null, label: preview };
}
