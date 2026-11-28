/// <reference types="bun" />
import { expect, test } from "bun:test";
import type { Project, UsageProject, UsageRow, UsageTotals } from "@melonsmasher/noli-contracts";
import { collapseProjectRows, UsageProjectReader, type UsageCheckout } from "./usage-projects";

function checkout(machineId: string, serverId: string, id: string, name: string, repository: string | null): UsageCheckout {
  const project = { id, name, repository: repository === null ? null : { key: repository } } as Project;
  return { machineId, key: `${machineId}/${id}`, project, serverId, machineLabel: `${machineId} machine` };
}

function row(server: string | null, project: string, requests: number, label = "Project"): UsageRow {
  const tok = { value: requests * 10, quality: "reported", completeness: "complete" } as const;
  const usd = { usd: requests, quality: "reported", completeness: "complete" } as const;
  const totals: UsageTotals = { interval: null, requests, attempts: requests, failures: 0, input: tok, output: tok, cache_read: tok, cache_write: tok, reasoning: tok,
    api_charges_usd: usd, subscription_value_usd: usd, ttft_p50_ms: 1, latency_p50_ms: 2 };
  return { key: server === null ? project : JSON.stringify([server, project]), label, totals };
}

test("one repository's checkouts on several machines collapse into one row named like the project picker", () => {
  const checkouts = [checkout("local", "s-local", "a", "noli", "github.com/team/noli"), checkout("remote", "s-remote", "b", "noli-remote", "github.com/team/noli")];
  const rows = collapseProjectRows([row("s-local", "a", 3, "noli"), row("s-remote", "b", 4, "Project · remote")], checkouts);
  expect(rows).toHaveLength(1);
  expect(rows[0]!.label).toBe("noli");
  expect(rows[0]!.totals).toMatchObject({ requests: 7, input: { value: 70 }, api_charges_usd: { usd: 7 } });
});

test("checkouts without a remote, other repositories and unknown projects keep their own rows", () => {
  const checkouts = [checkout("local", "s-local", "a", "scratch", null), checkout("remote", "s-remote", "b", "scratch", null), checkout("remote", "s-remote", "c", "api", "github.com/team/api")];
  const removed = row("s-remote", "gone", 1, "Project · remote");
  const unassigned = row(null, "unassigned", 2, "No project");
  const rows = collapseProjectRows([row("s-local", "a", 3), row("s-remote", "b", 4), row("s-remote", "c", 5), removed, unassigned], checkouts);
  expect(rows.map(value => [value.label, value.totals.requests])).toEqual([["scratch · local machine", 3], ["scratch · remote machine", 4], ["api", 5], ["Project · remote", 1], ["No project", 2]]);
  expect(rows[3]).toBe(removed);
  expect(rows[4]).toBe(unassigned);
});

test("distinct repositories with the same name are told apart by repository", () => {
  const checkouts = [checkout("local", "s-local", "a", "tools", "github.com/alpha/tools"), checkout("remote", "s-remote", "b", "tools", "github.com/beta/tools")];
  expect(collapseProjectRows([row("s-local", "a", 1), row("s-remote", "b", 2)], checkouts).map(value => value.label))
    .toEqual(["tools · github.com/alpha/tools", "tools · github.com/beta/tools"]);
});

const icon = { source_hash: "a".repeat(64), data_url: "data:image/png;base64,aA==" };
const metadata = (key: string, name: string, repository_key: string | null, image = icon): UsageProject => ({ key, name, repository_key, icon: image });

test("a remote-only catalog row joins the checkout repository and supplies its icon without changing totals", () => {
  const local = row("s-local", "a", 3);
  const remote = row("unpaired", "b", 4);
  const rows = collapseProjectRows([local, remote], [checkout("local", "s-local", "a", "noli", "git/team/noli")], [metadata(remote.key, "remote noli", "git/team/noli")]);
  expect(rows.map(value => [value.label, value.icon, value.totals.requests])).toEqual([["noli", icon.data_url, 7]]);
  expect(rows[0]!.totals.api_charges_usd.usd).toBe(7);
});

test("unpaired repositories group by catalog identity, not name; removed icons do not survive a refresh", () => {
  const a = row("s1", "a", 2), b = row("s2", "b", 3), c = row("s2", "c", 4);
  const details = [metadata(a.key, "tools", "git/a/tools"), metadata(b.key, "tools", "git/a/tools"), metadata(c.key, "tools", "git/b/tools")];
  expect(collapseProjectRows([a, b, c], [], details).map(value => [value.label, value.totals.requests, value.icon]))
    .toEqual([["tools · git/a/tools", 5, icon.data_url], ["tools · git/b/tools", 4, icon.data_url]]);
  expect(collapseProjectRows([a], [], [{ ...details[0]!, icon: null }])[0]!.icon).toBeUndefined();
  expect(collapseProjectRows([a], [], [{ ...details[0]!, icon: { ...icon, data_url: "https://private/icon.png" } }])[0]!.icon).toBeUndefined();
});

test("metadata reads batch 64 unique project keys, skip unassigned and serialize overlapping selections", async () => {
  const reader = new UsageProjectReader();
  const gate = Promise.withResolvers<UsageProject[]>();
  const keys = Array.from({ length: 65 }, (_, i) => JSON.stringify(["server", `project-${i}`]));
  const calls: string[][] = [];
  const first = reader.read([...keys, keys[0]!, "unassigned"], batch => { calls.push(batch); return calls.length === 1 ? gate.promise : Promise.resolve([metadata(batch[0]!, "Last", null)]); }, () => true);
  const second = reader.read([keys[0]!], async batch => { calls.push(batch); return [metadata(batch[0]!, "Next", null)]; }, () => true);
  await Promise.resolve();
  expect(calls).toEqual([keys.slice(0, 64)]);
  gate.resolve([metadata(keys[0]!, "First", null)]);
  expect((await first)?.map(value => value.name)).toEqual(["First", "Last"]);
  expect((await second)?.map(value => value.name)).toEqual(["Next"]);
  expect(calls).toEqual([keys.slice(0, 64), keys.slice(64), [keys[0]!]]);
});

test("superseded reads discard their reply and never dispatch their remaining batches or queued work", async () => {
  const reader = new UsageProjectReader();
  const gate = Promise.withResolvers<UsageProject[]>();
  const keys = Array.from({ length: 65 }, (_, i) => JSON.stringify(["server", String(i)]));
  let live = true, calls = 0;
  const first = reader.read(keys, () => { calls++; return gate.promise; }, () => live);
  const queued = reader.read(keys, async () => { calls++; return []; }, () => live);
  await Promise.resolve();
  live = false;
  gate.resolve([metadata(keys[0]!, "Stale", null)]);
  expect(await first).toBeNull();
  expect(await queued).toBeNull();
  expect(calls).toBe(1);
  expect(await reader.read(["unassigned"], async () => { calls++; return []; }, () => true)).toEqual([]);
  expect(calls).toBe(1);
});

test("a failed metadata read does not poison the next selection", async () => {
  const reader = new UsageProjectReader();
  const key = JSON.stringify(["server", "project"]);
  await expect(reader.read([key], async () => { throw new Error("offline"); }, () => true)).rejects.toThrow("offline");
  expect(await reader.read([key], async () => [metadata(key, "Recovered", null)], () => true)).toEqual([metadata(key, "Recovered", null)]);
});
