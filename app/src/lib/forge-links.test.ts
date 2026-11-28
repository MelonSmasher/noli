import { expect, test } from "bun:test";
import { forgeResource, mergeRequestUrl, type ForgeContext } from "./forge-links";

const context: ForgeContext = { forge: "gitlab", host: "git.example.com", path: "group/subgroup/project" };

test("GitLab routes distinguish equal resource numbers on a self-hosted nested project", () => {
  for (const [route, kind] of [["issues", "issue"], ["merge_requests", "merge-request"], ["pipelines", "pipeline"], ["jobs", "job"], ["milestones", "milestone"]] as const) {
    expect(forgeResource(`https://git.example.com/group/subgroup/project/-/${route}/1541#note_27`)).toEqual({ kind, id: "1541", repository: context.path });
  }
  expect(forgeResource("https://git.example.com/group/subgroup/project/-/commit/4b29678")).toEqual({ kind: "commit", id: "4b29678", repository: context.path });
  expect(forgeResource("https://git.example.com/group/subgroup/project/-/jobs/123/artifacts/browse")).toEqual({ kind: "artifact", id: "123/artifacts/browse", repository: context.path });
});

test("forge-specific routes cover GitHub and enterprise", () => {
  const cases = [
    ["https://github.com/org/repo/pull/6/files", "pull-request", "6"],
    ["https://github.com/org/repo/issues/6", "issue", "6"],
    ["https://github.com/org/repo/releases/tag/v1.0", "release", "v1.0"],
    ["https://github.com/org/repo/actions/runs/1541", "pipeline", "1541"],
    ["https://github.com/org/repo/actions/runs/1541/job/22", "job", "22"],
    ["https://github.com/org/repo/tree/feature/linking", "branch", "feature/linking"],
    ["https://github.com/org/repo/blob/main/a.ts#L2", "file", "main/a.ts"],
    ["https://github.com/org/repo/compare/main...dev", "compare", "main...dev"],
    ["https://github.com/org/repo/discussions/8", "discussion", "8"],
    ["https://github.com/org/repo/actions/workflows/check.yml", "workflow", "check.yml"],
  ] as const;
  for (const [url, kind, id] of cases) expect(forgeResource(url)).toMatchObject({ kind, id });
  const enterprise = { forge: "github", host: "git.company.test", path: "org/repo" };
  expect(forgeResource("https://git.company.test/org/repo/pull/6", enterprise)?.kind).toBe("pull-request");
  expect(forgeResource("https://unrelated.test/org/repo/pull/6", enterprise)).toBeNull();
});

test("explicit type hints cover arbitrary resources but canonical routes win", () => {
  expect(forgeResource("https://forge.test/projects/1/builds/1541", null, "noli:pipeline")).toEqual({ kind: "pipeline", id: "", repository: "forge.test" });
  expect(forgeResource("https://forge.test/team/repo", null, "noli:repository")?.kind).toBe("repository");
  expect(forgeResource("https://github.com/org/repo/issues/6", null, "noli:pipeline")?.kind).toBe("issue");
  expect(forgeResource("https://forge.test/page", null, "noli:unknown")).toBeNull();
});

test("ambiguous, malformed and unsafe destinations remain ordinary text or links", () => {
  for (const href of ["#1541", "!6", "1541", "/org/repo/issues/6", "javascript:alert(1)", "data:text/html,test", "https://user:password@git.example.com/org/repo/-/pipelines/6", "https://github.com/org/repo/issues/not-a-number", "https://github.com/org/repo/issues/", "https://github.com/org/repo/commit/not-a-sha", "https://example.com/docs", "https://github.com/org/repo/toString/6"]) {
    expect(forgeResource(href)).toBeNull();
  }
  expect(forgeResource("javascript:alert(1)", null, "noli:pipeline")).toBeNull();
});

test("MR shorthand is repository-scoped and never invents pipeline or issue URLs", () => {
  expect(mergeRequestUrl("6", context)).toBe("https://git.example.com/group/subgroup/project/-/merge_requests/6");
  expect(mergeRequestUrl("6", { ...context, host: "git.example.com:8443" })).toBe("https://git.example.com:8443/group/subgroup/project/-/merge_requests/6");
  expect(mergeRequestUrl("6", null)).toBeNull();
  expect(mergeRequestUrl("6", { ...context, forge: "github" })).toBeNull();
  expect(mergeRequestUrl("6", { ...context, host: "evil.test/path" })).toBeNull();
  for (const number of ["0", "-1", "6/path", "#1541"]) expect(mergeRequestUrl(number, context)).toBeNull();
});

test("upgrade leaves retired forge destinations as plain links", () => {
  for (const url of ["https://bitbucket.org/team/repo/pullrequests/7", "https://dev.azure.com/org/project/_git/repo/pullrequest/7", "https://org.visualstudio.com/project/_git/repo/pullrequest/7"]) {
    expect(forgeResource(url)).toBeNull();
    expect(forgeResource(url, null, "noli:pull-request")).toBeNull();
  }
});
