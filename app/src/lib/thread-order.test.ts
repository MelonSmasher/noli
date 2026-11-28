/// <reference types="bun" />
import { expect, test } from "bun:test";
import { ThreadOrder } from "./thread-order";
import type { ThreadSummary } from "@melonsmasher/noli-contracts";

type TestThread = { key: string; thread: Pick<ThreadSummary, "activity" | "last_activity_ms"> };
const row = (key: string, activity: ThreadSummary["activity"], last_activity_ms: number): TestThread => ({ key, thread: { activity, last_activity_ms } });
const keys = (rows: TestThread[]) => rows.map(row => row.key);

test("initial snapshots group inactive before working with deterministic recency", () => {
  const order = new ThreadOrder();
  const rows = [row("running", "running", 100), row("starting", "starting", 90), row("idle", "idle", 10), row("input", "needs_input", 20), row("waiting", "waiting", 25), row("failed", "failed", 30)];
  for (const item of rows) order.observe(item, true);
  expect(keys(order.sort(rows))).toEqual(["failed", "waiting", "input", "idle", "running", "starting"]);
});

test("new work leads its group and completion leads inactive even without intermediate renders", () => {
  const order = new ThreadOrder();
  const rows = [row("idle", "idle", 50), row("older", "running", 10)];
  for (const item of rows) order.observe(item, true);
  const added = row("new", "idle", 60);
  rows.push(added);
  order.observe(added);
  expect(keys(order.sort(rows))).toEqual(["new", "idle", "older"]);
  added.thread.activity = "starting";
  order.observe(added);
  expect(keys(order.sort(rows))).toEqual(["idle", "new", "older"]);
  added.thread.activity = "running";
  order.observe(added);
  rows[1]!.thread.activity = "idle";
  order.observe(rows[1]!);
  expect(keys(order.sort(rows))).toEqual(["older", "idle", "new"]);
  // No sort between starting and finishing: both events must still be recorded.
  rows[0]!.thread.activity = "running";
  order.observe(rows[0]!);
  rows[0]!.thread.activity = "idle";
  order.observe(rows[0]!);
  expect(keys(order.sort(rows))).toEqual(["idle", "older", "new"]);
  expect(keys(order.sort(rows))).toEqual(["idle", "older", "new"]);
});

test("input waits surface; starting-to-running and unchanged snapshots do not reorder", () => {
  const order = new ThreadOrder();
  const rows = [row("a", "starting", 10), row("b", "running", 20), row("idle", "idle", 30)];
  for (const item of rows) order.observe(item, true);
  rows[0]!.thread.activity = "running";
  order.observe(rows[0]!);
  expect(keys(order.sort(rows))).toEqual(["idle", "b", "a"]);
  rows[1]!.thread.activity = "needs_input";
  order.observe(rows[1]!);
  for (const item of rows) order.observe(item, true);
  expect(keys(order.sort(rows))).toEqual(["b", "idle", "a"]);
  rows[1]!.thread.activity = "running";
  order.observe(rows[1]!);
  expect(keys(order.sort(rows))).toEqual(["idle", "b", "a"]);
});

test("machine snapshots do not treat old threads as new; submissions and restored threads lead their group", () => {
  const order = new ThreadOrder();
  const rows = [row("remote/same", "idle", 20), row("local/same", "idle", 20), row("work", "running", 50)];
  order.observe(rows[1]!, true);
  order.observe(rows[2]!, true);
  order.observe(rows[0]!, true);
  expect(keys(order.sort(rows))).toEqual(["local/same", "remote/same", "work"]);
  rows[0]!.thread.last_activity_ms = 60;
  order.observe(rows[0]!);
  expect(keys(order.sort(rows))).toEqual(["remote/same", "local/same", "work"]);
  order.remove(rows[0]!.key);
  order.observe(rows[0]!);
  expect(keys(order.sort(rows))).toEqual(["remote/same", "local/same", "work"]);
});
