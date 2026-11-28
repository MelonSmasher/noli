// Tabs and splits for the workspace terminal, modelled on VS Code's terminal
// panel: each tab in the list on the right is a group of one or more
// side-by-side panes, and each pane is its own shell.

export interface TerminalPaneState { id: number; title: string }
export interface TerminalGroup { id: number; panes: TerminalPaneState[]; /** Width fractions, one per pane, summing to 1. */ sizes: number[]; active: number }
export interface TerminalLayout { groups: TerminalGroup[]; active: number; next: number }

/** Narrowest a split pane may get, as a fraction of the group's width, when few panes share it. */
export const MIN_PANE_FRACTION = 0.12;

/** The minimum for `count` panes: at most half an even share, so every split can still be resized. */
export const minPaneFraction = (count: number) => Math.min(MIN_PANE_FRACTION, 0.5 / count);

const even = (count: number) => Array.from({ length: count }, () => 1 / count);

/** A layout with one tab holding one shell. */
export function initialLayout(): TerminalLayout {
  return { groups: [{ id: 1, panes: [{ id: 2, title: "" }], sizes: [1], active: 2 }], active: 1, next: 3 };
}

export function activeGroup(layout: TerminalLayout): TerminalGroup | undefined {
  return layout.groups.find((group) => group.id === layout.active);
}

/** Opens a new tab with one shell and makes it active. */
export function addGroup(layout: TerminalLayout): TerminalLayout {
  const group = { id: layout.next, panes: [{ id: layout.next + 1, title: "" }], sizes: [1], active: layout.next + 1 };
  return { groups: [...layout.groups, group], active: group.id, next: layout.next + 2 };
}

/** Splits the active tab: a new shell opens to the right of its active pane, and the panes share the width evenly. */
export function splitActive(layout: TerminalLayout): TerminalLayout {
  const group = activeGroup(layout);
  if (!group) return addGroup(layout);
  const at = group.panes.findIndex((pane) => pane.id === group.active) + 1;
  const panes = [...group.panes.slice(0, at), { id: layout.next, title: "" }, ...group.panes.slice(at)];
  return replace({ ...layout, next: layout.next + 1 }, { ...group, panes, sizes: even(panes.length), active: layout.next });
}

/** Removes a shell; its tab closes with its last pane, and the neighbouring tab or pane becomes active. */
export function closePane(layout: TerminalLayout, paneId: number): TerminalLayout {
  const groupIndex = layout.groups.findIndex((group) => group.panes.some((pane) => pane.id === paneId));
  if (groupIndex < 0) return layout;
  const group = layout.groups[groupIndex]!;
  const index = group.panes.findIndex((pane) => pane.id === paneId);
  if (group.panes.length === 1) {
    const groups = layout.groups.filter((_, i) => i !== groupIndex);
    const active = layout.active === group.id ? groups[Math.min(groupIndex, groups.length - 1)]?.id ?? 0 : layout.active;
    return { ...layout, groups, active };
  }
  const panes = group.panes.filter((pane) => pane.id !== paneId);
  // The freed width goes to the neighbour that takes the closed pane's place.
  const sizes = group.sizes.filter((_, i) => i !== index);
  sizes[Math.min(index, sizes.length - 1)]! += group.sizes[index]!;
  const active = group.active === paneId ? panes[Math.min(index, panes.length - 1)]!.id : group.active;
  return replace(layout, { ...group, panes, sizes, active });
}

/** Activates a pane and its tab. */
export function focusPane(layout: TerminalLayout, paneId: number): TerminalLayout {
  const group = layout.groups.find((g) => g.panes.some((pane) => pane.id === paneId));
  if (!group) return layout;
  return replace({ ...layout, active: group.id }, { ...group, active: paneId });
}

/** Activates the tab `step` places from the active one, wrapping around. */
export function cycleGroup(layout: TerminalLayout, step: 1 | -1): TerminalLayout {
  const count = layout.groups.length;
  if (count === 0) return layout;
  const at = Math.max(0, layout.groups.findIndex((group) => group.id === layout.active));
  return { ...layout, active: layout.groups[(at + step + count) % count]!.id };
}

/**
 * Moves the divider after pane `divider` of a tab by `delta` (a fraction of the
 * tab's width). Only the two panes beside it change, neither shrinks below the
 * minimum for the tab's pane count, and a pane already narrower than that is
 * never made narrower.
 */
export function resizeSplit(layout: TerminalLayout, groupId: number, divider: number, delta: number): TerminalLayout {
  const group = layout.groups.find((g) => g.id === groupId);
  if (!group || divider < 0 || divider >= group.sizes.length - 1) return layout;
  const min = minPaneFraction(group.sizes.length);
  const left = group.sizes[divider]!, right = group.sizes[divider + 1]!;
  const moved = Math.max(Math.min(0, min - left), Math.min(Math.max(0, right - min), delta));
  if (moved === 0) return layout;
  const sizes = [...group.sizes];
  sizes[divider] = left + moved;
  sizes[divider + 1] = right - moved;
  return replace(layout, { ...group, sizes });
}

/** Records a shell's title (from the escape sequence a shell sets), blank for none. */
export function setTitle(layout: TerminalLayout, paneId: number, title: string): TerminalLayout {
  const group = layout.groups.find((g) => g.panes.some((pane) => pane.id === paneId));
  if (!group) return layout;
  return replace(layout, { ...group, panes: group.panes.map((pane) => (pane.id === paneId ? { ...pane, title: title.trim() } : pane)) });
}

/** Shells open across every tab; each one holds a server terminal. */
export function paneCount(layout: TerminalLayout): number {
  return layout.groups.reduce((sum, group) => sum + group.panes.length, 0);
}

function replace(layout: TerminalLayout, group: TerminalGroup): TerminalLayout {
  return { ...layout, groups: layout.groups.map((g) => (g.id === group.id ? group : g)) };
}
