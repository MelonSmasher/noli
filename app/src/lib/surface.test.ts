/// <reference types="bun" />
import { expect, test } from "bun:test";
import { heldWhileHidden, pollWhileVisible } from "./surface";
import { equalValue } from "./thread-summary";

test("hidden presentation does no work and catches up once from current state", () => {
  let visible = true;
  let source = "a";
  let renders = 0;
  const present = heldWhileHidden<string>(() => visible);
  const render = () => present(() => { renders++; return source.toUpperCase(); }, "thread-1");

  expect(render()).toBe("A");
  visible = false;
  for (const delta of ["b", "c", "d"]) {
    source += delta;
    expect(render()).toBe("A");
  }
  expect(renders).toBe(1);

  visible = true;
  expect(render()).toBe("ABCD");
  expect(renders).toBe(2);
});

test("content first presented while hidden is computed rather than left blank", () => {
  const present = heldWhileHidden<string>(() => false);
  expect(present(() => "body", "thread-1")).toBe("body");
});

test("selecting another thread while hidden never shows the previous thread's content", () => {
  let visible = true;
  let renders = 0;
  const present = heldWhileHidden<string[]>(() => visible);
  expect(present(() => { renders++; return ["thread 1 row"]; }, "thread-1", () => [])).toEqual(["thread 1 row"]);

  visible = false;
  expect(present(() => { renders++; return ["thread 2 row"]; }, "thread-2", () => [])).toEqual([]);
  expect(renders).toBe(1);

  visible = true;
  expect(present(() => { renders++; return ["thread 2 row"]; }, "thread-2", () => [])).toEqual(["thread 2 row"]);
});

test("detached sidebar records hold mutable summaries while hidden and catch up on show", () => {
  let visible = true;
  const summary = { title: "Before", workspace: { branch: "main" } };
  let reads = 0;
  const present = heldWhileHidden<typeof summary>(() => visible);
  const row = () => present(() => {
    reads++;
    return { ...summary, workspace: { ...summary.workspace } };
  });
  const shown = row();
  visible = false;
  summary.title = "After";
  summary.workspace.branch = "feature";
  expect(row()).toBe(shown);
  expect(row()).toEqual({ title: "Before", workspace: { branch: "main" } });
  expect(reads).toBe(1);
  visible = true;
  expect(row()).toEqual(summary);
  expect(reads).toBe(2);
});

test("equal detached sidebar snapshots survive reveal without hiding changes or crossing keys", () => {
  let visible = true;
  let comparisons = 0;
  const source = { title: "Before", workspace: { branch: "main" }, changes: [{ state: "open" }] };
  const present = heldWhileHidden<typeof source>(() => visible, (a, b) => { comparisons++; return equalValue(a, b); });
  const row = (key = "thread-1") => present(() => structuredClone(source), key, () => structuredClone(source));
  const first = row();
  visible = false;
  expect(row()).toBe(first);
  expect(comparisons).toBe(0);
  visible = true;
  expect(row()).toBe(first);
  visible = false;
  source.workspace.branch = "feature";
  source.changes[0]!.state = "merged";
  expect(row()).toBe(first);
  expect(first.workspace.branch).toBe("main");
  visible = true;
  const changed = row();
  expect(changed).not.toBe(first);
  expect(changed).toEqual(source);
  expect(row()).toBe(changed);
  expect(row("thread-2")).not.toBe(changed);
});

test("hidden AgentHub starts neither output nor roster polls", () => {
  let calls = 0;
  const stops = [2000, 5000].map(interval => pollWhileVisible(() => false, async () => { calls++; }, interval));
  expect(calls).toBe(0);
  stops.forEach(stop => stop());
});

test("hiding AgentHub rejects an outstanding poll even after reveal", async () => {
  let visible = true;
  let calls = 0;
  let accepted = 0;
  const response = Promise.withResolvers<void>();
  const finished = Promise.withResolvers<void>();
  const stop = pollWhileVisible(() => visible, async current => {
    calls++;
    await response.promise;
    if (current()) accepted++;
    finished.resolve();
  }, 1);
  visible = false;
  stop();
  visible = true;
  response.resolve();
  await finished.promise;
  expect(calls).toBe(1);
  expect(accepted).toBe(0);
});
