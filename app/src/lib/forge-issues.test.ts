import { expect, test } from "bun:test";
import { IssueReader, issueFetchLabel, relationVisible, type IssueReadSelection } from "./forge-issues";
import type { ForgeIssueRead, ForgeIssuesResponse, ForgeFeatureSupport, ForgeAccountPermission } from "@melonsmasher/noli-contracts";

const selection: IssueReadSelection = { machineId: "private-fixture", owner: { type: "repository", repository: { origin: "https://git.fixture.invalid", id: { provider: "gitlab", project_id: "17" } }, account: "019a12a0-0000-7000-8000-000000000001" }, connectionGeneration: 1, authorizationGeneration: 3 };
const query: ForgeIssueRead = { action: "list", page: 1, query: { provider: "gitlab", search: "", state: "opened", labels: [], milestone: null, assignee_id: null, author_id: null, confidential: null, order_by: "updated_at", sort: "desc" } };
function response(nextPage: number | null = 2): ForgeIssuesResponse {
  if (selection.owner.type !== "repository") throw new Error("Fixture requires repository ownership");
  return { owner: structuredClone(selection.owner), context: { repository: structuredClone(selection.owner.repository), account: selection.owner.account, authorization_generation: 3, binding_generation: 1, origin_revision: 1, ca_policy: null }, snapshot: { data: { type: "list", value: { items: [], next_page: nextPage, truncated: false } }, fetched_ms: 1000, freshness: { state: "fresh", checked_ms: 1000 }, validators: { etag: null, last_modified: null } } };
}

test("latest page wins without a stale page replacing the visible collection", async () => {
  const calls = [Promise.withResolvers<ForgeIssuesResponse>(), Promise.withResolvers<ForgeIssuesResponse>()];
  let index = 0;
  const reader = new IssueReader(() => calls[index++]!.promise);
  reader.reset(selection);
  const oldPage = reader.read("list", query);
  const newPage = reader.read("list", { ...query, page: 2 });
  calls[1]!.resolve(response(null));
  expect((await newPage)?.snapshot.data).toEqual(response(null).snapshot.data);
  calls[0]!.resolve(response());
  expect(await oldPage).toBeNull();
});

test("actor, origin, machine and connection transitions discard successful and failed old responses", async () => {
  for (const change of [
    { ...selection, machineId: "other-machine" },
    { ...selection, connectionGeneration: 2 },
    { ...selection, authorizationGeneration: 4 },
    { ...selection, owner: { ...selection.owner, account: "019a12a0-0000-7000-8000-000000000002" } },
    null,
  ] as Array<IssueReadSelection | null>) {
    for (const failure of [false, true]) {
      const deferred = Promise.withResolvers<ForgeIssuesResponse>();
      const reader = new IssueReader(() => deferred.promise);
      reader.reset(selection);
      const pending = reader.read("list", query);
      reader.reset(change);
      if (failure) deferred.reject(new Error("old actor error")); else deferred.resolve(response());
      expect(await pending).toBeNull();
    }
  }
});

test("a current response cannot cross the repository, account or generation boundary", async () => {
  for (const mutate of [
    (value: ForgeIssuesResponse) => { value.context.account = "019a12a0-0000-7000-8000-000000000002"; },
    (value: ForgeIssuesResponse) => { value.context.authorization_generation = 2; },
    (value: ForgeIssuesResponse) => { value.context.repository.origin = "https://other.fixture.invalid"; },
    (value: ForgeIssuesResponse) => { value.context.repository.id = { provider: "gitlab", project_id: "18" }; },
    (value: ForgeIssuesResponse) => { value.owner = { type: "thread", thread_id: "borrowed-thread" }; },
  ]) {
    const value = response(); mutate(value);
    const reader = new IssueReader(async () => value); reader.reset(selection);
    await expect(reader.read("list", query)).rejects.toThrow();
  }
});

test("unsupported or unconfirmed provider tiers have no relation controls", () => {
  const supports: ForgeFeatureSupport[] = [{ state: "supported" }, { state: "unsupported", reason: "tier" }, { state: "unknown", reason: "not probed" }];
  const permissions: ForgeAccountPermission[] = [{ state: "allowed" }, { state: "denied", reason: "private" }, { state: "unknown", reason: "not authorized" }];
  for (const support of supports) for (const permission of permissions) expect(relationVisible({ support, permission })).toBe(support.state === "supported" && permission.state === "allowed");
});

test("offline issue observations retain their fetch time and stale label", () => {
  const value = response();
  value.snapshot.freshness = { state: "stale", checked_ms: 2000, reason: "offline" };
  const label = issueFetchLabel(value.snapshot);
  expect(label).toContain("Stale"); expect(label).toContain("offline");
  expect(label).toContain(new Date(1000).toLocaleString());
  expect(label).not.toContain(new Date(2000).toLocaleString());
});

test("independent timeline and metadata requests do not invalidate the current issue list", async () => {
  const pending = Promise.withResolvers<ForgeIssuesResponse>();
  const reader = new IssueReader(async (_machine, _owner, request) => request.read.action === "list" ? pending.promise : response(null));
  reader.reset(selection);
  const list = reader.read("list", query);
  await reader.read("metadata:labels", { action: "metadata", kind: "labels", page: 1 });
  pending.resolve(response());
  expect(await list).not.toBeNull();
});

test("equal-value account publications discard delayed replies before reactive reset", async () => {
  for (const failure of [false, true]) {
    let publication = [{ accounts: ["actor-a", "actor-b"] }];
    const pending = Promise.withResolvers<ForgeIssuesResponse>();
    const reader = new IssueReader(() => pending.promise, () => publication);
    reader.reset(selection);
    const delayed = reader.read("list", query);
    publication = structuredClone(publication);
    if (failure) pending.reject(new Error("old actor error")); else pending.resolve(response());
    expect(await delayed).toBeNull();
    const current = new IssueReader(async () => response(), () => publication);
    current.reset(selection);
    expect(await current.read("list", query)).not.toBeNull();
  }
});

test("later selection intent invalidates delayed navigation without discarding unrelated reads", async () => {
  for (const failure of [false, true]) {
    const pending = Promise.withResolvers<ForgeIssuesResponse>();
    const reader = new IssueReader(async (_machine, _owner, request) => request.read.action === "list" ? pending.promise : response());
    reader.reset(selection);
    const navigation = reader.read("navigation", query);
    reader.invalidate("navigation");
    const metadata = await reader.read("metadata:labels", {action:"metadata",kind:"labels",page:1});
    if (failure) pending.reject(new Error("superseded navigation")); else pending.resolve(response());
    expect(await navigation).toBeNull();
    expect(metadata).not.toBeNull();
  }
});
