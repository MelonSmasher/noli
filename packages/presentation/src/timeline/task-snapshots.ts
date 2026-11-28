import type { TaskSnapshotChange, TaskSnapshotFieldDiff, TaskSnapshotLifecycle } from "@melonsmasher/noli-contracts";
import type { StableRepositoryId } from "@melonsmasher/noli-contracts";

export function snapshotRepositoryText(repository: StableRepositoryId): string {
  return repository.provider === "github" ? `Repository ID ${repository.repository_id}\nNode ID ${repository.node_id}` : `Project ID ${repository.project_id}`;
}

// Observed events, so past tense (#313); access states describe the present.
const lifecycleLabel: Record<TaskSnapshotLifecycle, string> = {
  changed: "The issue changed", closed: "The issue was closed", reopened: "The issue was reopened",
  transferred: "The issue moved to another repository", unavailable: "The issue is no longer available",
  permission_lost: "Lost access to the issue", restored: "Regained access to the issue",
};

export function snapshotChangeLabel(change: TaskSnapshotChange): string {
  const lifecycle = change.notice.lifecycle.filter((kind) => kind !== "changed");
  return lifecycle.length ? lifecycle.map((kind) => lifecycleLabel[kind]).join(". ") : lifecycleLabel.changed;
}

export type SnapshotDisplay = { text: string; absence: "not_set" | "empty" | null; values?: string[] };
const text = (value: string | null | undefined): SnapshotDisplay => ({ text: value ?? "", absence: value == null ? "not_set" : value === "" ? "empty" : null });

export function snapshotFieldSides(field: TaskSnapshotFieldDiff): { label: string; before: SnapshotDisplay; after: SnapshotDisplay } {
  switch (field.field) {
    case "title": return { label: "Title", before: text(field.before), after: text(field.after) };
    case "body": return { label: "Description", before: text(field.before), after: text(field.after) };
    case "state": return { label: "State", before: text(field.before), after: text(field.after) };
    case "labels": return { label: "Labels", before: { ...text(field.before.join("\n")), values: field.before }, after: { ...text(field.after.join("\n")), values: field.after } };
    case "assignees": {
      const users = (values: typeof field.before) => values.map((user) => `@${user.login}\nID ${user.id}\nName ${user.display_name === null ? "not set" : user.display_name === "" ? "empty" : user.display_name}`).join("\n\n");
      return { label: "Assignees", before: text(users(field.before)), after: text(users(field.after)) };
    }
    case "milestone": {
      const milestone = (value: typeof field.before) => value == null ? null : `${value.title}\nID ${value.id}`;
      return { label: "Milestone", before: text(milestone(field.before)), after: text(milestone(field.after)) };
    }
  }
}

