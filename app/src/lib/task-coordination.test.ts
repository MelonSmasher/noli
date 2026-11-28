import { expect, test } from "bun:test";
import { canTakeOver, concurrentDomains, domainState, repositoryKey } from "./task-coordination";
import type { TaskCoordinationObservation, TaskCoordinationSnapshot } from "@melonsmasher/noli-contracts";

const repository = { origin: "https://forge.example", id: { provider: "gitlab" as const, project_id: "42" } };
function observation(id: string, reachable = true, stopped = false): TaskCoordinationObservation {
  return { status: { domain: { repository, selection: { domain_id: id, coordinator_id: "a".repeat(64), name: id }, predecessor: null,
    transition: "initial", revision: 1, created_ms: 1, stopped_ms: stopped ? 2 : null }, writer: null }, observed_ms: 2, reachable };
}
function snapshot(domains: TaskCoordinationObservation[]): TaskCoordinationSnapshot {
  return { repository, selected: domains.at(-1)?.status.domain.selection ?? null, source: "fleet", conflict: false, domains, unavailable_domains: [] };
}

test("default and one domain do not claim cross-domain concurrency", () => {
  expect(concurrentDomains(snapshot([]))).toBe(false);
  expect(concurrentDomains(snapshot([observation("only")]))).toBe(false);
  expect(domainState(observation("only"))).toBe("Ready for one default writer");
});

test("separate domains remain visibly concurrent even when one is unreachable", () => {
  const old = observation("old", false);
  const next = observation("new");
  next.status.domain.predecessor = old.status.domain.selection;
  next.status.domain.transition = "separate";
  expect(concurrentDomains(snapshot([old, next]))).toBe(true);
  expect(canTakeOver(old)).toBe(false);
  expect(domainState(old)).toContain("not admission authority");
  const unavailable = snapshot([next]);
  unavailable.unavailable_domains.push(old.status.domain.selection);
  expect(concurrentDomains(unavailable)).toBe(true);
});

test("takeover requires reachable stopped admissions and no outstanding writer", () => {
  const stopped = observation("stopped", true, true);
  expect(canTakeOver(stopped)).toBe(true);
  expect(canTakeOver(observation("offline", false, true))).toBe(false);
  expect(canTakeOver(observation("running"))).toBe(false);
  expect(canTakeOver(undefined)).toBe(false);
  const issue = { origin: repository.origin, account: "01900000-0000-7000-8000-000000000001", repository: repository.id, kind: "issue" as const,
    resource: { type: "gitlab" as const, id: "100", number: "1" }, web_url: "https://forge.example/team/repo/-/issues/1" };
  stopped.status.writer = { domain_id: "stopped", coordinator_id: "a".repeat(64), controller_id: "b".repeat(64),
    association: { attempt_id: "attempt", issue, machine_id: "server", project_id: "project", thread_id: "thread", workspace: null,
      provenance: { issue, context: { repository, account: issue.account, authorization_generation: 1, binding_generation: 1, origin_revision: 1, ca_policy: null }, snapshot_revision: "revision", fetched_ms: 1 } },
    admission: { attempt_id: "attempt", role: "writer", state: "recovery_required", revision: 3, created_ms: 1, updated_ms: 2 } };
  expect(canTakeOver(stopped)).toBe(false);
  expect(domainState(stopped)).toContain("still needs a verified stop");
  expect(concurrentDomains(snapshot([stopped, observation("new")]))).toBe(true);
});

test("verified predecessor stop cannot hide another live domain", () => {
  const old = observation("old", true, true);
  const next = observation("new");
  next.status.domain.transition = "verified_stop";
  next.status.domain.predecessor = old.status.domain.selection;
  expect(concurrentDomains(snapshot([old, next]))).toBe(false);
  expect(concurrentDomains(snapshot([old, next, observation("other-partition", false)]))).toBe(true);
});

test("unreachable stopped domain stays concurrent because its stop is unverified", () => {
  const old = observation("old", false, true);
  const next = observation("new");
  next.status.domain.transition = "verified_stop";
  next.status.domain.predecessor = old.status.domain.selection;
  expect(concurrentDomains(snapshot([old, next]))).toBe(true);
  expect(domainState(old)).toContain("not admission authority");
});

test("repository keys retain deployment and numeric identity without node aliases", () => {
  const github = { origin: "https://github.example:8443", id: { provider: "github" as const, repository_id: "42", node_id: "R_42" } };
  expect(repositoryKey(github)).toBe(repositoryKey({ ...github, id: { ...github.id, node_id: "R_alias" } }));
  expect(repositoryKey(github)).not.toBe(repositoryKey({ ...github, origin: "https://github.example" }));
  expect(repositoryKey(github)).not.toBe(repositoryKey({ ...github, id: { ...github.id, repository_id: "43" } }));
});

test("repository keys separate providers that share a numeric identity", () => {
  const github = { origin: repository.origin, id: { provider: "github" as const, repository_id: "42", node_id: "R_42" } };
  expect(repositoryKey(github)).not.toBe(repositoryKey(repository));
});

test("GitLab repository keys use deployment and project identity", () => {
  expect(repositoryKey(repository)).toBe(repositoryKey({ origin: repository.origin, id: { provider: "gitlab", project_id: "42" } }));
  expect(repositoryKey(repository)).not.toBe(repositoryKey({ ...repository, id: { ...repository.id, project_id: "43" } }));
  expect(repositoryKey(repository)).not.toBe(repositoryKey({ ...repository, origin: "https://other.example" }));
});
