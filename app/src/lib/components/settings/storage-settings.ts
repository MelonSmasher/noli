export type RetentionKey = "worktree_after_days" | "browser_artifacts_after_days" | "logs_after_days";
export type ToggleKey = "worktree_on_delete" | "worktree_on_merge" | "worktree_unchanged";

export function retentionDays(value: string): number | null {
  const days = Number(value);
  if (value.trim() === "" || !Number.isFinite(days)) return null;
  return Math.min(3650, Math.max(1, Math.round(days)));
}

export function retentionEnabled(enabled: boolean): number | null {
  return enabled ? 8 : null;
}
