import { expect, test } from "bun:test";
import { ReleaseReader, releaseActionLabel, releaseApprovalSubject, releaseRevision } from "./forge-releases";
import type { IssueReadSelection } from "./forge-issues";
import type { ForgeRelease, ForgeReleasesResponse } from "@melonsmasher/noli-contracts";

const selection: IssueReadSelection = { machineId: "release-fixture", owner: { type: "repository", repository: { origin: "https://git.fixture.invalid", id: { provider: "gitlab", project_id: "17" } }, account: "019a12a0-0000-7000-8000-000000000001" }, connectionGeneration: 1, authorizationGeneration: 3 };
function response(): ForgeReleasesResponse {
  if (selection.owner.type !== "repository") throw new Error("Expected repository selection");
  return { owner: structuredClone(selection.owner), context: { repository: structuredClone(selection.owner.repository), account: selection.owner.account, authorization_generation: 3, binding_generation: 1, origin_revision: 1, ca_policy: null }, snapshot: { data: { type: "list", value: { items: [], next_page: null, truncated: false } }, fetched_ms: 1000, freshness: { state: "fresh", checked_ms: 1000 }, validators: { etag: null, last_modified: null } } };
}
test("release preparation and the existing queue use the actual active owner", () => {
  if (selection.owner.type !== "repository") throw new Error("Expected repository selection");
  expect(releaseApprovalSubject(selection.owner)).toEqual({ kind: "repository_human", repository: selection.owner.repository });
  expect(releaseApprovalSubject({ type: "thread", thread_id: "actual-open-thread" })).toEqual({ kind: "thread", thread_id: "actual-open-thread" });
});
test("release reads discard late results after actor or connection replacement", async () => {
  for (const failed of [false, true]) {
    const pending = Promise.withResolvers<ForgeReleasesResponse>();
    const reader = new ReleaseReader(() => 1, () => pending.promise);
    reader.reset(selection);
    const read = reader.read("list", { action: "list", page: 1 });
    reader.reset({ ...selection, connectionGeneration: 2 });
    if (failed) pending.reject(new Error("old connection")); else pending.resolve(response());
    expect(await read).toBeNull();
  }
});
test("publication changes invalidate in-flight release responses", async () => {
  let publication = 1;
  const pending = Promise.withResolvers<ForgeReleasesResponse>();
  const reader = new ReleaseReader(() => publication, () => pending.promise);
  reader.reset(selection);
  const read = reader.read("list", { action: "list", page: 1 });
  publication++;
  pending.resolve(response());
  expect(await read).toBeNull();
});
test("release responses cannot cross context account and repository boundaries", async () => {
  for (const mutate of [
    (value: ForgeReleasesResponse) => value.context.authorization_generation++,
    (value: ForgeReleasesResponse) => { value.context.account = "other-account"; },
    (value: ForgeReleasesResponse) => { value.context.repository.origin = "https://other.invalid"; },
    (value: ForgeReleasesResponse) => { value.owner = { type: "thread", thread_id: "other-thread" }; },
  ]) {
    const value = response(); mutate(value);
    const reader = new ReleaseReader(() => 1, async () => value); reader.reset(selection);
    await expect(reader.read("list", { action: "list", page: 1 })).rejects.toThrow();
  }
});
test("newer asset page wins without cancelling the release list", async () => {
  const pending = [Promise.withResolvers<ForgeReleasesResponse>(), Promise.withResolvers<ForgeReleasesResponse>()];
  let calls = 0;
  const reader = new ReleaseReader(() => 1, () => pending[calls++]!.promise); reader.reset(selection);
  const old = reader.read("assets", { action: "assets", tag: "v1", page: 1 });
  const latest = reader.read("assets", { action: "assets", tag: "v1", page: 2 });
  pending[1]!.resolve(response()); expect(await latest).not.toBeNull();
  pending[0]!.resolve(response()); expect(await old).toBeNull();
});
test("tag and publication labels never silently claim a signature", () => {
  expect(releaseActionLabel({ action: "server_unsigned_tag", name: "v1", target_sha: "1".repeat(40) })).toBe("Create unsigned server tag");
  expect(releaseActionLabel({ action: "local_tag", name: "v1", target_sha: "1".repeat(40), message: "Release", signed: true })).toBe("Create locally signed tag");
  expect(releaseActionLabel({ action: "create", tag: "v1", target_sha: "1".repeat(40), content: { name: "Release", body: "", draft: false, prerelease: false } })).toBe("Create and publish release");
});
test("release revision binds notes, target, draft state and complete asset metadata", async () => {
  const release: ForgeRelease = { id: "7", tag: "v1", target_sha: "1".repeat(40), name: "Release", body: "<script>untrusted</script>", draft: true, prerelease: false, web_url: "https://forge.invalid/team/repo/releases/tag/v1", author_id: "19", created_at: "2026-10-12T00:00:00Z", assets: [], assets_complete: true, handle: { origin: "https://forge.invalid", account: "019a12a0-0000-7000-8000-000000000001", repository: { provider: "github", repository_id: "17", node_id: "R_17" }, kind: "release", resource: { type: "github", id: "7", node_id: null, number: null }, web_url: "https://forge.invalid/team/repo/releases/tag/v1" } };
  const original = await releaseRevision(release);
  expect(original).toMatch(/^[a-f0-9]{64}$/);
  for (const mutate of [
    (value: ForgeRelease) => { value.body = "changed"; },
    (value: ForgeRelease) => { value.target_sha = "2".repeat(40); },
    (value: ForgeRelease) => { value.draft = false; },
    (value: ForgeRelease) => { value.assets_complete = false; },
  ]) { const changed = structuredClone(release); mutate(changed); expect(await releaseRevision(changed)).not.toBe(original); }
});
