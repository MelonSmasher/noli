import { describe, expect, test } from "bun:test";
import { preferredBase } from "./remote-branch-preferences";
import type { GitBranch, ProjectBranches } from "@melonsmasher/noli-contracts";

const branch = (reference: string): GitBranch => ({ reference, name: reference.replace(/^refs\/(heads|remotes)\//, ""), remote: reference.startsWith("refs/remotes/"), committed_ms: 1 });
const list: ProjectBranches = { project_id: "p", current: "refs/heads/main", branches: [branch("refs/heads/main"), branch("refs/remotes/origin/main"), branch("refs/remotes/origin/development")] };
const saved = { reference: "refs/remotes/origin/development" };

describe("remote worktree defaults", () => {
  test("prefers remotes over checked-out local branches and restores development", () => {
    expect(preferredBase(list, "main")).toBe("refs/remotes/origin/main");
    expect(preferredBase(list, "main", saved)).toBe(saved.reference);
    expect(preferredBase(list, "main", { ...saved, reference: "refs/remotes/origin/deleted" })).toBe("refs/remotes/origin/main");
    expect(preferredBase({ ...list, branches: [branch("refs/heads/main")] }, "main", saved)).toBe("refs/heads/main");
  });
  test("maps a differently named remote only when unambiguous", () => {
    const alternate = { ...list, branches: [branch("refs/remotes/upstream/development")] };
    expect(preferredBase(alternate, "main", saved)).toBe("refs/remotes/upstream/development");
    expect(preferredBase({ ...alternate, branches: [...alternate.branches, branch("refs/remotes/fork/development"), branch("refs/remotes/origin/main")] }, "main", saved)).toBe("refs/remotes/origin/main");
  });
  test("keeps full-ref identity despite local short-name collisions", () => {
    expect(preferredBase({ ...list, branches: [branch("refs/heads/origin/development"), ...list.branches] }, "main", saved)).toBe(saved.reference);
  });
});

