import { expect, test } from "bun:test";
import { BoardReader, fieldValueLabel, groupBoardItems, groupIssuePage, projectFieldValue } from "./forge-boards";
import type { IssueReadSelection } from "./forge-issues";
import type { ForgeBoardItem, ForgeBoardsResponse, ForgeIssue, ForgeProjectField } from "@melonsmasher/noli-contracts";

const selection: IssueReadSelection = { machineId: "board-fixture", owner: { type: "repository", repository: { origin: "https://forge.fixture.invalid", id: { provider: "gitlab", project_id: "17" } }, account: "019a12a0-0000-7000-8000-000000000176" }, connectionGeneration: 1, authorizationGeneration: 3 };
function response(): ForgeBoardsResponse {
  if (selection.owner.type !== "repository") throw new Error("Expected repository fixture");
  return { owner: selection.owner, context: { repository: selection.owner.repository, account: selection.owner.account, authorization_generation: 3, binding_generation: 1, origin_revision: 1, ca_policy: null }, snapshot: { data: { type: "boards", value: { items: [], next: null, truncated: false } }, fetched_ms: 1000, freshness: { state: "fresh", checked_ms: 1000 }, validators: { etag: null, last_modified: null } } };
}

test("board reads discard old success and denial after account, machine or connection change", async () => {
  for (const next of [{ ...selection, machineId: "other" }, { ...selection, authorizationGeneration: 4 }, { ...selection, connectionGeneration: 2 }, null]) {
    for (const denied of [false, true]) {
      const pending = Promise.withResolvers<ForgeBoardsResponse>();
      const reader = new BoardReader(() => pending.promise, () => null); reader.reset(selection);
      const read = reader.read("items", { action: "discover", after: null }); reader.reset(next);
      if (denied) pending.reject(new Error("old account denial")); else pending.resolve(response());
      expect(await read).toBeNull();
    }
  }
});

test("account publication invalidates a response even before reactive reset", async () => {
  let publication = { account: "a" };
  const pending = Promise.withResolvers<ForgeBoardsResponse>();
  const reader = new BoardReader(() => pending.promise, () => publication); reader.reset(selection);
  const read = reader.read("items", { action: "discover", after: null });
  publication = { account: "a" }; pending.resolve(response()); expect(await read).toBeNull();
});

test("current inaccessible response is a diagnostic, not a manufactured empty board", async () => {
  const reader = new BoardReader(async () => { throw new Error("This account cannot access the selected project"); }, () => null);
  reader.reset(selection);
  await expect(reader.read("definition", { action: "definition", board: { provider: "github", project_id: "PVT_1" } })).rejects.toThrow("cannot access");
});

test("current account and repository mismatches are refused", async () => {
  for (const change of [
    (value: ForgeBoardsResponse) => { value.context.account = "other"; },
    (value: ForgeBoardsResponse) => { value.context.repository = { origin: "https://other.invalid", id: { provider: "gitlab", project_id: "17" } }; },
    (value: ForgeBoardsResponse) => { value.context.authorization_generation = 2; },
  ]) {
    const value = structuredClone(response()); change(value);
    const reader = new BoardReader(async () => value, () => null); reader.reset(selection);
    await expect(reader.read("choices", { action: "discover", after: null })).rejects.toThrow();
  }
});

test("project edit values retain native types and distinguish clear from empty text", () => {
  const field: ForgeProjectField = { id: "field", name: "Text", kind: { type: "text" } };
  expect(projectFieldValue(field, "", false)).toEqual({ type: "text", value: "" });
  expect(projectFieldValue(field, "anything", true)).toBeNull();
  expect(projectFieldValue({ ...field, kind: { type: "number" } }, "-1.25e2", false)).toEqual({ type: "number", value: "-1.25e2" });
  for (const value of ["", "NaN", "Infinity", "0x10", " 2", "1e999"]) expect(() => projectFieldValue({ ...field, kind: { type: "number" } }, value, false)).toThrow();
  for (const value of ["2026-02-29", "2024-02-30", "0000-01-01", "2026-13-01"]) expect(() => projectFieldValue({ ...field, kind: { type: "date" } }, value, false)).toThrow();
  expect(projectFieldValue({ ...field, kind: { type: "date" } }, "2024-02-29", false)).toEqual({ type: "date", value: "2024-02-29" });
  const select: ForgeProjectField = { ...field, kind: { type: "single_select", options: [{ id: "native-id", name: "<script>" }] } };
  expect(projectFieldValue(select, "native-id", false)).toEqual({ type: "single_select", value: "native-id" });
  expect(fieldValueLabel(select, { type: "single_select", value: "native-id" })).toBe("<script>");
  expect(() => projectFieldValue(select, "invented-status", false)).toThrow();
  expect(() => projectFieldValue({ ...field, kind: { type: "iteration", iterations: [] } }, "paid-feature", false)).toThrow();
});

test("grouping uses only observed fields and preserves items with no value", () => {
  const field: ForgeProjectField = { id: "field", name: "Status", kind: { type: "single_select", options: [{ id: "ready", name: "Ready" }] } };
  const base: ForgeBoardItem = { handle: { origin: "https://forge.fixture.invalid", account: "actor", repository: { provider: "github", repository_id: "17", node_id: "R_17" }, kind: "project_item", resource: { type: "github_node", node_id: "P_1" }, web_url: "https://forge.fixture.invalid/team/repo/issues/1" }, issue: { origin: "https://forge.fixture.invalid", account: "actor", repository: { provider: "github", repository_id: "17", node_id: "R_17" }, kind: "issue", resource: { type: "github", id: "1", node_id: "I_1", number: "1" }, web_url: "https://forge.fixture.invalid/team/repo/issues/1" }, title: "Issue", updated_at: "2026-10-12T10:00:00Z", fields: [] };
  const item = { ...base, fields: [{ field_id: "field", value: { type: "single_select" as const, value: "ready" } }] };
  const groups = groupBoardItems([base, item], field);
  expect(groups.map(value => value.label)).toEqual(["No value", "Ready"]);
  expect(groupBoardItems([base, item])[0]?.items).toEqual([base, item]);
  const issue: ForgeIssue = { handle: base.issue, title: base.title, body: null, state: "open", author: null, assignees: [], labels: ["bug", "security"], milestone: null, created_ms: 1, updated_ms: 2, confidential: false, issue_type: null };
  expect(groupIssuePage([issue], "labels").map(value => value.key)).toEqual(["bug", "security"]);
  expect(groupIssuePage([issue], "milestone")[0]?.key).toBe("No milestone");
});
