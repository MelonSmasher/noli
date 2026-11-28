/// <reference types="bun" />
import { expect, test } from "bun:test";
import { groupProjects, projectBadgeKey, projectGroupKey } from "./project-identity";
import type { Project } from "@melonsmasher/noli-contracts";

function checkout(machine: string, id: string, repository: string | null) {
  return { key: `${machine}/${id}`, project: { id, repository: repository === null ? null : { key: repository } } as Pick<Project, "id" | "repository"> };
}

test("different local IDs for the same remote repository share a project and badge identity", () => {
  const local = checkout("local", "a", "github.com/team/repo");
  const remote = checkout("remote", "b", "github.com/team/repo");
  expect(groupProjects([local, remote]).map(group => group.members)).toEqual([[local, remote]]);
  expect(projectBadgeKey(local.project)).toBe("github.com/team/repo");
  expect(projectBadgeKey(remote.project)).toBe(projectBadgeKey(local.project));
});

test("missing or empty remote identities remain independent even with matching local IDs", () => {
  const rows = [checkout("local", "a", null), checkout("remote", "a", null), checkout("local", "b", "")];
  expect(groupProjects(rows).map(group => group.members)).toEqual(rows.map(row => [row]));
  expect(projectBadgeKey(rows[0]!.project)).toBe("a");
  expect(projectBadgeKey(rows[1]!.project)).toBe("a");
  expect(projectBadgeKey(rows[2]!.project)).toBe("b");
});

test("distinct repository URLs never merge and a discovered remote joins its matching project", () => {
  const local = checkout("local", "a", null);
  const remote = checkout("remote", "b", "github.com/team/repo");
  const other = checkout("remote", "c", "github.com/other/repo");
  expect(groupProjects([local, remote, other]).map(group => group.members)).toEqual([[local], [remote], [other]]);
  local.project.repository = remote.project.repository;
  expect(projectGroupKey(local)).toBe(projectGroupKey(remote));
  expect(groupProjects([local, remote, other]).map(group => group.members)).toEqual([[local, remote], [other]]);
});

test("different hosting URLs stay separate even for mirrors of the same history", () => {
  const local = checkout("local", "a", "github.com/team/repo");
  const mirror = checkout("remote", "b", "git.internal/team/repo");
  expect(groupProjects([local, mirror]).map(group => group.members)).toEqual([[local], [mirror]]);
  expect(projectBadgeKey(mirror.project)).toBe("git.internal/team/repo");
});


function nativeCheckout(machine: string, id: string, path: string, origin: string, projectId: string) {
  const row = checkout(machine, id, `git.example/${path.toLowerCase()}`);
  row.project.repository = { ...row.project.repository!, forge: "gitlab", origin, stable: { provider: "gitlab", project_id: projectId } };
  return row;
}

test("stable native IDs preserve grouping and badges across rename, transfer and clone spelling", () => {
  const old = nativeCheckout("local", "a", "Old/Repo", "https://git.example", "9007199254740993");
  const moved = nativeCheckout("remote", "b", "New/Transferred", "https://git.example", "9007199254740993");
  expect(groupProjects([old, moved]).map(group => group.members)).toEqual([[old, moved]]);
  expect(projectBadgeKey(old.project)).toBe(projectBadgeKey(moved.project));
  expect(old.project.repository!.key).toBe("git.example/old/repo");
});

test("forks, deployments and providers remain distinct despite shared locators or numeric IDs", () => {
  const upstream = nativeCheckout("local", "a", "Group/Repo", "https://git.example", "37");
  const fork = nativeCheckout("remote", "b", "Group/Repo", "https://git.example", "38");
  const deployment = nativeCheckout("other", "c", "Group/Repo", "https://other.example", "37");
  const github = nativeCheckout("enterprise", "d", "Group/Repo", "https://git.example", "37");
  github.project.repository = { ...github.project.repository!, forge: "github", stable: { provider: "github", repository_id: "37", node_id: "R_37" } };
  const rows = [upstream, fork, deployment, github];
  expect(groupProjects(rows).map(group => group.members)).toEqual(rows.map(row => [row]));
});

test("historical and incomplete native observations retain the legacy key", () => {
  const row = nativeCheckout("local", "a", "Group/Repo", "https://git.example", "37");
  row.project.repository = { ...row.project.repository!, stable: null };
  expect(projectBadgeKey(row.project)).toBe("git.example/group/repo");
  row.project.repository = { ...row.project.repository!, stable: { provider: "github", repository_id: "37", node_id: "R_37" } };
  expect(projectBadgeKey(row.project)).toBe("git.example/group/repo");
});
