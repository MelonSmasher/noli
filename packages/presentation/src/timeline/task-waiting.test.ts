import { expect, test } from "bun:test";
import { isTaskWait } from "./task-waiting";
import { activityCategory } from "./activity-category";
import type { ActivityEntry } from "./activity";

const tool = (id: string, name: string, command?: string, done = false): ActivityEntry => ({
  id, kind: "tool",
  block: { type: "tool_call", call_id: id, name, arguments: command ? { command } : {}, result: done ? { text: "finished", is_error: false } : null },
  running: done ? null : { call_id: id, name, arguments: command ? { command } : {}, output: "" },
});

test("explicit waits and CI watchers are passive, not arbitrary slow tools", () => {
  for (const [name, command] of [["functions.wait", ""], ["wait_for_completion", ""], ["bash", "gh run watch 123 --exit-status"], ["functions.bash", "glab ci status --live"], ["shell", "sleep 0.5m"]]) {
    expect(isTaskWait(name!, { command })).toBe(true);
  }
  for (const command of ["cargo test", "echo waiting", "sleep 1 && cargo test", "gh run watch 123; build", "glab ci status", "gh run list", "sleep -1", "sleep 1 2", "sleep .5", "gh run watch $ID", "gh run watch '123'"]) {
    expect(isTaskWait("bash", { command })).toBe(false);
  }
  expect(isTaskWait("read", { path: "waiting.md" })).toBe(false);
  expect(isTaskWait("waiter", {})).toBe(false);
  expect(isTaskWait("bash", null)).toBe(false);
});

test("task waits keep their own category beside concurrent active work", () => {
  expect([tool("wait", "functions.wait"), tool("ci", "bash", "glab ci status --live"), tool("build", "bash", "cargo test")].map(activityCategory))
    .toEqual(["waiting", "waiting", "tools"]);
  expect(activityCategory(tool("ci", "bash", "glab ci status --live", true))).toBe("waiting");
});
