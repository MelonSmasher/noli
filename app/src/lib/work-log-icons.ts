import type { IconName } from "@melonsmasher/noli-presentation/brand";
import type { ToolAction, WorkLogKind } from "@melonsmasher/noli-presentation/timeline";

/** Noli's icon for each work-log action (noli#338 spec 3.4); thoughts use the effort brain instead. */
export const WORK_ICONS: Readonly<Record<ToolAction, IconName>> = {
  read: "folder", edit: "pencil", command: "terminal", "code-search": "search", search: "network", delegate: "layers",
  skill: "book-open", memory: "database", wait: "clock", update: "list", forge: "pr", other: "gear",
};

/** A group header's icon: its one action's, or `layers` for a mix. Null for thoughts only, which show the effort brain. */
export function workGroupIcon(kind: WorkLogKind): IconName | null {
  return kind === "thought" ? null : kind === "mixed" ? "layers" : WORK_ICONS[kind];
}
