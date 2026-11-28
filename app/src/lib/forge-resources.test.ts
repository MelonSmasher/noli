import { expect, test } from "bun:test";
import { decodeForgeResource, freshnessText, isForgeResourceOwner, selectForgeResource } from "./forge-resources";
import type { ForgeResourceHandle, ForgeResourceSnapshot } from "@melonsmasher/noli-contracts";
import { forgeResource } from "./forge-links";

const handle: ForgeResourceHandle = {
  origin: "https://git.example/base", account: "019a12a0-0000-7000-8000-000000000001",
  repository: { provider: "gitlab", project_id: "9007199254740993" }, kind: "review",
  resource: { type: "gitlab", id: "9007199254740997", number: "17" },
  web_url: "https://git.example/base/group/repo/-/merge_requests/17",
};
function link(value: unknown): string { return `noli-forge:resource?${new URLSearchParams({ handle: JSON.stringify(value) })}`; }

test("handle chips preserve native string identities rather than interpreting the destination", () => {
  const decoded = decodeForgeResource(link(handle));
  expect(decoded).toEqual(handle);
  expect(decodeForgeResource(handle.web_url)).toBeNull();
  expect(decodeForgeResource(`${handle.web_url}?handle=${encodeURIComponent(JSON.stringify(handle))}`)).toBeNull();
});

test("unknown fields, kind/provider mismatches and credential-bearing destinations are not actions", () => {
  for (const value of [
    { ...handle, unknown: true },
    { ...handle, kind: "unknown" },
    { ...handle, repository: { ...handle.repository, path: "not-authority" } },
    { ...handle, resource: { type: "github", id: "9007199254740997", number: "17" } },
    { ...handle, resource: { type: "gitlab", id: 9007199254740997, number: "17" } },
    { ...handle, resource: { type: "gitlab", id: "9007199254740997", number: 17 } },
    { ...handle, resource: { type: "gitlab", id: "01", number: "17" } },
    { ...handle, web_url: "https://attacker.example/base/group/repo" },
    { ...handle, web_url: "https://git.example/baseevil/group/repo" },
    { ...handle, web_url: "https://user:password@git.example/base/group/repo" },
    { ...handle, web_url: `${handle.web_url}?token=secret` },
    { ...handle, web_url: "javascript:alert(1)" },
    { ...handle, account: "not-an-account" },
  ]) expect(decodeForgeResource(link(value))).toBeNull();
  expect(decodeForgeResource(`${link(handle)}&handle=duplicate`)).toBeNull();
  expect(decodeForgeResource(link(handle).replace("noli-forge:resource", "noli-forge://attacker/resource"))).toBeNull();
});

test("repository rename changes only the destination, not stable actor/repository/resource identities", () => {
  const renamed = { ...handle, web_url: "https://git.example/base/group/renamed/-/merge_requests/17" };
  const decoded = decodeForgeResource(link(renamed))!;
  expect(decoded.repository).toEqual(handle.repository);
  expect(decoded.account).toBe(handle.account);
  expect(decoded.resource).toEqual(handle.resource);
  expect(decoded.web_url).toBe(renamed.web_url);
});

test("offline snapshots show stale with the actual body and check timestamps", () => {
  const snapshot = { fetched_ms: 1000, freshness: { state: "stale", checked_ms: 2000, reason: "offline" } } as ForgeResourceSnapshot;
  const status = freshnessText(snapshot);
  expect(status.startsWith("Stale.")).toBe(true);
  expect(status).toContain(new Date(1000).toLocaleString());
  expect(status).toContain(new Date(2000).toLocaleString());
  expect(status.toLowerCase()).not.toContain("fresh");
});

test("repository chips reject contradictory known nodes and native-forbidden controls", () => {
  const repository: ForgeResourceHandle = {
    ...handle, kind: "repository", repository: { provider: "github", repository_id: "9007199254740993", node_id: "repository-node" },
    resource: { type: "github", id: "9007199254740993", node_id: "repository-node", number: null },
    web_url: "https://git.example/base/group/repo",
  };
  expect(decodeForgeResource(link(repository))).toEqual(repository);
  expect(decodeForgeResource(link({ ...repository, resource: { ...repository.resource, node_id: "different-node" } }))).toBeNull();
  expect(decodeForgeResource(link({ ...repository, repository: { ...repository.repository, node_id: "repository-node\u0085" } }))).toBeNull();
  expect(decodeForgeResource(link({ ...handle, kind: "tag", resource: { type: "gitlab_tag", name: "release\u0085" } }))).toBeNull();
});

test("ordinary canonical and hinted URLs cannot become backend handles", () => {
  const ordinary = [
    ["https://github.com/org/repo/pull/9007199254740993/files?diff=split#discussion_r17", "", "pull-request"],
    ["https://git.example/base/group/repo/-/merge_requests/17?view=parallel#note_27", "", "merge-request"],
    ["https://forge.example/custom/builds/17?filter=all#job", "noli:pipeline", "pipeline"],
  ] as const;
  for (const [href, hint, kind] of ordinary) {
    expect(forgeResource(href, null, hint)?.kind).toBe(kind);
    expect(decodeForgeResource(href)).toBeNull();
    expect(new URL(href).search).not.toBe("");
    expect(new URL(href).hash).not.toBe("");
  }
});

test("every native handle kind retains the provider's identity shape", () => {
  const github = { provider: "github", repository_id: "9007199254740993", node_id: "repository-node" } as const;
  for (const kind of ["repository", "issue", "comment", "review", "pipeline", "job", "release", "milestone", "label"] as const) {
    const resource = { type: "github", id: kind === "repository" ? github.repository_id : "9007199254740997", node_id: kind === "repository" ? github.node_id : "resource-node", number: ["issue", "review", "milestone"].includes(kind) ? "17" : null } as const;
    const value = { ...handle, repository: github, kind, resource };
    expect(decodeForgeResource(link(value))).toEqual(value);
  }
  for (const [kind, resource] of [
    ["review_thread", { type: "gitlab_discussion", discussion_id: "opaque-discussion" }],
    ["release", { type: "gitlab_release", tag_name: "v1.2" }],
    ["tag", { type: "gitlab_tag", name: "release/1.2" }],
    ["project_item", { type: "gitlab_board_item", board_id: "9007199254740993", issue_id: "9007199254740997" }],
  ] as const) {
    const value = { ...handle, kind, resource };
    expect(decodeForgeResource(link(value))).toEqual(value);
  }
  for (const kind of ["review_thread", "project_item"] as const) {
    const value: ForgeResourceHandle = { ...handle, repository: github, kind, resource: { type: "github_node", node_id: "opaque-node" } };
    expect(decodeForgeResource(link(value))).toEqual(value);
  }
});

test("resource details capture clicked machine and thread instead of following later selection", () => {
  const owner = { machineId: "machine-A", id: "thread-A" };
  const selected = selectForgeResource(link(handle), owner)!;
  owner.machineId = "machine-B"; owner.id = "thread-B";
  expect(selected).toEqual({ handle, machineId: "machine-A", threadId: "thread-A" });
  expect(isForgeResourceOwner(owner, selected.machineId, selected.threadId)).toBe(false);
  expect(isForgeResourceOwner({ machineId: "machine-A", id: "thread-B" }, selected.machineId, selected.threadId)).toBe(false);
  expect(isForgeResourceOwner({ machineId: "machine-B", id: "thread-A" }, selected.machineId, selected.threadId)).toBe(false);
  expect(isForgeResourceOwner(null, selected.machineId, selected.threadId)).toBe(false);
  expect(isForgeResourceOwner({ machineId: "machine-A", id: "thread-A" }, selected.machineId, selected.threadId)).toBe(true);
  expect(selectForgeResource(link(handle), null)).toBeNull();
  expect(selectForgeResource(handle.web_url, owner)).toBeNull();
});
