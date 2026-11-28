/// <reference types="bun" />
import { expect, test } from "bun:test";
import { Marked } from "marked";
import { linkRepositoryReferences, repositoryWebUrl, textRepositoryReferences, urlRepositoryReference, workspaceReferenceContext, type RepositoryReferenceContext } from "./repository-references";
import type { WorkspaceGitState } from "@melonsmasher/noli-contracts";

const gitlab: RepositoryReferenceContext = { forge: "gitlab", host: "git.internal:8443", path: "group/sub/repo", web_url: "https://reviews.internal:9443/group/sub/repo" };
const github: RepositoryReferenceContext = { forge: "github", host: "github.com", path: "team/repo" };

function rendered(source: string, context: RepositoryReferenceContext | null = gitlab) {
  const marked = new Marked({ gfm: true });
  const tokens = marked.lexer(source);
  const references = linkRepositoryReferences(tokens, context, "test-marker");
  return { html: marked.parser(tokens), references: [...references.values()] };
}

test("GitLab references use canonical mapped host/port and distinguish work items from merge requests", () => {
  const result = rendered("See !123 and issue #456.");
  expect(result.references.map(item => [item.href, item.kind, item.label])).toEqual([
    ["https://reviews.internal:9443/group/sub/repo/-/merge_requests/123", "merge-request", "!123"],
    ["https://reviews.internal:9443/group/sub/repo/-/issues/456", "work-item", "#456"],
  ]);
  expect(result.references[0]!.tooltip).toBe("reviews.internal:9443/group/sub/repo · Merge request 123");
});

test("GitHub number references stay unified unless explicit pull-request prose supplies type", () => {
  expect(rendered("issue #12 PR #13 pull request #14 !15", github).references.map(item => [item.kind, item.href])).toEqual([
    ["issue", "https://github.com/team/repo/issues/12"],
    ["pull-request", "https://github.com/team/repo/pull/13"],
    ["pull-request", "https://github.com/team/repo/pull/14"],
  ]);
});

test("explicit merge-request wording supplies GitLab request type without lifecycle attachment", () => {
  expect(rendered("MR #12 merge request #13 issue #14 pipeline #1541 #999").references.map(item => [item.kind, item.href])).toEqual([
    ["merge-request", "https://reviews.internal:9443/group/sub/repo/-/merge_requests/12"],
    ["merge-request", "https://reviews.internal:9443/group/sub/repo/-/merge_requests/13"],
    ["work-item", "https://reviews.internal:9443/group/sub/repo/-/issues/14"],
  ]);
});

test("inline, fenced, indented code, escaped punctuation and existing anchors stay literal", () => {
  const source = "`!1 #2`\n\n```text\n!3 #4\n```\n\n    !5 #6\n\n\\!7 \\#8 [!9](https://example.com) [#10][ref]\n\n[ref]: https://example.com\n\n!11";
  const result = rendered(source);
  expect(result.references.map(item => item.label)).toEqual(["!11"]);
  expect(result.html).toContain("<code>!1 #2</code>");
  expect(result.html).toContain('<a href="https://example.com">!9</a>');
});

test("parsed emphasis, tables, headings and blockquotes preserve prose references", () => {
  expect(rendered("# Heading\n\n> **!12** and *issue #13*\n\n| Review |\n| --- |\n| !14 |\n\n- issue #15").references.map(item => item.label)).toEqual(["!12", "#13", "!14", "#15"]);
  expect(rendered("# 123\n\n## 456").references).toEqual([]);
});

test("word, numeric, URL and qualified-reference boundaries avoid false positives", () => {
  expect(textRepositoryReferences("abc#1 abc!2 #0 #01 #12abc !13_name #14.5 #15/xx repo#16 #17-foo", gitlab)).toEqual([]);
  expect(rendered("https://example.com/path#18 mail@example.com !19").references.map(item => item.label)).toEqual(["!19"]);
  expect(textRepositoryReferences("(!20), [#21]; !22!", gitlab).map(item => item.label)).toEqual(["!20", "!22"]);
});

test("full public and trusted self-hosted URL references infer type without network lookup", () => {
  const result = rendered("https://github.com/other/repo/pull/12 https://gitlab.com/team/repo/-/merge_requests/13 https://reviews.internal:9443/other/repo/-/work_items/14");
  expect(result.references.map(item => item.kind)).toEqual(["pull-request", "merge-request", "work-item"]);
  expect(urlRepositoryReference("https://unknown.example/team/repo/-/issues/1", gitlab)).toBeNull();
  expect(urlRepositoryReference("https://github.com.evil.example/team/repo/pull/1", github)).toBeNull();
  expect(urlRepositoryReference("https://reviews.internal:9444/team/repo/-/issues/1", gitlab)).toBeNull();
});

test("no live target suppresses shorthand while public full URLs remain self describing", () => {
  expect(rendered("!123 #456", null).references).toEqual([]);
  expect(rendered("https://github.com/team/repo/issues/12", null).references[0]!.kind).toBe("issue");
});

test("raw HTML anchors and injection cannot supply reference metadata or trigger recognition", () => {
  expect(rendered('<a href="https://evil.example" title="test-marker:0">!123</a>').references).toEqual([]);
  expect(rendered('<code>!123 #456</code>').references).toEqual([]);
  expect(rendered('<svg onload="alert(1)">!123</svg>').references).toEqual([]);
  expect(rendered('[!123](javascript:alert%281%29)').references).toEqual([]);
  expect(urlRepositoryReference("javascript:alert(1)", gitlab)).toBeNull();
  expect(urlRepositoryReference("https://user:password@github.com/team/repo/pull/1", github)).toBeNull();
});

test("unsafe configured hosts, paths and URLs cannot become reference destinations", () => {
  for (const overrides of [
    { host: "javascript:alert(1)", web_url: null },
    { host: "safe.example@evil.example", web_url: null },
    { path: "../repo" },
    { path: "group/repo?<svg>" },
    { web_url: "javascript:alert(1)" },
    { web_url: "https://user:password@safe.example/group/sub/repo" },
    { web_url: "https://safe.example/group/sub/repo?token=secret" },
    { web_url: "https://safe.example/other/repo" },
  ]) expect(repositoryWebUrl({ ...gitlab, ...overrides })).toBeNull();
});

test("streaming re-render resolves the current completed token without mutating source", () => {
  const first = "Working on !";
  const next = `${first}123 and #456`;
  expect(rendered(first).references).toEqual([]);
  expect(rendered(next).references.map(item => item.label)).toEqual(["!123"]);
  expect(next).toBe("Working on !123 and #456");
});

test("workspace context identity is semantic: refresh-only Git fields never change it, target changes do", () => {
  const target = { forge: "gitlab" as const, host: "git.internal:8443", path: "group/sub/repo", key: "k", remote: "origin" };
  const git = (checked_ms: number, overrides: Partial<WorkspaceGitState> = {}): WorkspaceGitState => ({
    ahead: 0, behind: 0, checked_ms, dirty: checked_ms % 2 === 0, has_commits: true, is_git: true, target,
    remotes: [{ name: "origin", fetch_url: "f", push_url: "p", identity: target, web_url: "https://reviews.internal:9443/group/sub/repo" }],
    ...overrides,
  });
  const key = (state: WorkspaceGitState | null) => JSON.stringify(workspaceReferenceContext(state));
  expect(workspaceReferenceContext(git(1))).toEqual(gitlab);
  expect(key(git(2))).toBe(key(git(1)));
  expect(key(git(1, { target: { ...target, path: "group/other" } }))).not.toBe(key(git(1)));
  // Pending or unsupported discovery never borrows stale context.
  for (const state of [null, git(1, { is_git: false }), git(1, { target: null }), git(1, { target: { ...target, forge: null } })]) {
    expect(workspaceReferenceContext(state)).toBeNull();
  }
});
