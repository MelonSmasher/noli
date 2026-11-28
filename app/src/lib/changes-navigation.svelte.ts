import { store } from "./store.svelte";

export const SHOW_CHANGES_EVENT = "noli-show-changes";

/** The file the Changes view selects when it next opens, if the workspace lists it. */
export const changesNavigation = $state<{ path: string | null }>({ path: null });

/** Whether the open thread has a Changes view: a writable, current Git workspace. */
export function changesAvailable(): boolean {
  return store.view === "inbox" && !!store.open && (store.workspaceGit?.is_git ?? !!store.openSummary?.git) && !store.openReadOnly && !store.viewingSuperseded;
}

/** Opens the Changes view at `path`, a path as an agent recorded it. */
export function showChangesAt(path: string | null): void {
  if (!changesAvailable()) return;
  changesNavigation.path = path;
  window.dispatchEvent(new CustomEvent(SHOW_CHANGES_EVENT));
}

/**
 * The workspace change a recorded path names. Agents record paths relative to
 * the workspace or absolute, so a change matches the same path or one ending
 * in `/` and its path; the longest such change wins.
 */
export function changeFor<T extends { path: string }>(changes: readonly T[], recorded: string): T | null {
  const path = recorded.replaceAll("\\", "/").replace(/^\.\//, "");
  let best: T | null = null;
  for (const change of changes) {
    if ((change.path === path || path.endsWith(`/${change.path}`)) && change.path.length > (best?.path.length ?? -1)) best = change;
  }
  return best;
}
