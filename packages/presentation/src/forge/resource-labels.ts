import type { ForgeResourceHandle, ForgeResourceKind } from "@melonsmasher/noli-contracts";

/** Display name of every native resource kind; its keys are also the complete set of known kinds. */
export const FORGE_RESOURCE_KINDS: Readonly<Record<ForgeResourceKind, string>> = {
  repository: "Repository", issue: "Issue", comment: "Comment", review: "Review", review_thread: "Review thread",
  pipeline: "Pipeline", job: "Job", release: "Release", tag: "Tag", milestone: "Milestone", label: "Label", project_item: "Project item",
  work_item: "Work item",
};

export function resourceLabel(handle: ForgeResourceHandle): string {
  return handle.kind === "review" ? (handle.repository.provider === "github" ? "PR" : "MR") : FORGE_RESOURCE_KINDS[handle.kind];
}
export function resourceIdentifier(handle: ForgeResourceHandle): string {
  const id = handle.resource;
  switch (id.type) {
    case "github": case "gitlab": return id.number ?? id.id;
    case "github_node": return id.node_id;
    case "gitlab_discussion": return id.discussion_id;
    case "gitlab_release": return id.tag_name;
    case "gitlab_board_item": return id.issue_id;
    case "github_tag": case "gitlab_tag": return id.name;
  }
}
