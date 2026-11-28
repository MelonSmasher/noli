import { expect, test } from "bun:test";
import type { ForgeResourceHandle, ForgeResourceKind } from "@melonsmasher/noli-contracts";
import { FORGE_RESOURCE_KINDS, resourceIdentifier, resourceLabel } from "./resource-labels";

const gitlab: ForgeResourceHandle = {
  origin: "https://git.example/base", account: "019a12a0-0000-7000-8000-000000000001",
  repository: { provider: "gitlab", project_id: "9007199254740993" }, kind: "review",
  resource: { type: "gitlab", id: "9007199254740997", number: "17" },
  web_url: "https://git.example/base/group/repo/-/merge_requests/17",
};
const github = { ...gitlab, repository: { provider: "github", repository_id: "9007199254740993", node_id: "repository-node" } } satisfies ForgeResourceHandle;

test("chips show the provider's own number, never the destination", () => {
  expect(resourceIdentifier(gitlab)).toBe("17");
  expect(resourceIdentifier({ ...gitlab, web_url: "https://git.example/base/group/renamed/-/merge_requests/99" })).toBe("17");
  // Unnumbered native resources fall back to their exact string id; large ids are never coerced to numbers.
  expect(resourceIdentifier({ ...gitlab, kind: "pipeline", resource: { type: "gitlab", id: "9007199254740997", number: null } })).toBe("9007199254740997");
  expect(resourceIdentifier({ ...github, kind: "job", resource: { type: "github", id: "9007199254740999", node_id: "job-node", number: null } })).toBe("9007199254740999");
});

test("every non-numeric resource identity names its own key", () => {
  const cases: [ForgeResourceHandle, string][] = [
    [{ ...gitlab, kind: "review_thread", resource: { type: "gitlab_discussion", discussion_id: "opaque-discussion" } }, "opaque-discussion"],
    [{ ...gitlab, kind: "release", resource: { type: "gitlab_release", tag_name: "v1.2" } }, "v1.2"],
    [{ ...gitlab, kind: "tag", resource: { type: "gitlab_tag", name: "release/1.2" } }, "release/1.2"],
    [{ ...gitlab, kind: "project_item", resource: { type: "gitlab_board_item", board_id: "9007199254740993", issue_id: "9007199254740997" } }, "9007199254740997"],
    [{ ...github, kind: "review_thread", resource: { type: "github_node", node_id: "opaque-node" } }, "opaque-node"],
    [{ ...github, kind: "tag", resource: { type: "github_tag", name: "v2" } }, "v2"],
  ];
  for (const [handle, identifier] of cases) expect(resourceIdentifier(handle)).toBe(identifier);
});

test("reviews read as the provider's term; every other kind uses its display name", () => {
  expect(resourceLabel(gitlab)).toBe("MR");
  expect(resourceLabel(github)).toBe("PR");
  for (const kind of Object.keys(FORGE_RESOURCE_KINDS) as ForgeResourceKind[]) {
    if (kind === "review") continue;
    for (const handle of [gitlab, github]) expect(resourceLabel({ ...handle, kind })).toBe(FORGE_RESOURCE_KINDS[kind]);
  }
  expect(Object.keys(FORGE_RESOURCE_KINDS).sort()).toEqual(["comment", "issue", "job", "label", "milestone", "pipeline", "project_item", "release", "repository", "review", "review_thread", "tag", "work_item"]);
});
