import { expect, test } from "bun:test";
import type { TimelineRow } from "@melonsmasher/noli-presentation/timeline";
import { minimapStops, turnTarget, unloadedTurns } from "./turn-navigation";

const user = { id: "user-1", kind: "message", item: { id: "user-1", binding_id: "binding", on_path: true, entry_id: null, created_ms: 0, turn_id: "turn", body: { kind: "prompt", state: "sent", delivery: "prompt", text: "A user\nsubmission" } } } satisfies Extract<TimelineRow, { kind: "message" }>;
test("navigation includes direct user submissions but not coordination or work", () => {
  expect(turnTarget(user)).toEqual({ id: "user-1", preview: "A user submission" });
  expect(turnTarget(user)).toBe(turnTarget(user));
  expect(turnTarget({ ...user, annotation: { kind: "communication", label: "Message from parent" } } as TimelineRow)).toBeNull();
  expect(turnTarget({ id: "work", kind: "worklog", parts: [] })).toBeNull();
  expect(turnTarget({ ...user, item: { ...user.item, body: { kind: "user_message", text: "Steer" } }, annotation: { kind: "origin", label: "You", userSubmission: 0 } })?.preview).toBe("Steer");
});
test("unloaded marks precede loaded turns and drop out once their page loads", () => {
  const marks = [{ item_id: "a", preview: " First\n prompt " }, { item_id: "b", preview: "" }, { item_id: "c", preview: "Third" }];
  expect(unloadedTurns(marks, [])).toEqual([{ id: "a", preview: "First prompt" }, { id: "b", preview: "User message" }, { id: "c", preview: "Third" }]);
  expect(unloadedTurns(marks, [{ id: "b", preview: "" }, { id: "c", preview: "Third" }])).toEqual([{ id: "a", preview: "First prompt" }]);
});
test("minimap sampling is bounded, ordered, and retains both endpoints", () => {
  for (const count of [0, 1, 8, 80, 81, 1000, 100000]) {
    const stops = minimapStops(count);
    expect(stops.length).toBe(Math.min(count, 80));
    expect(new Set(stops).size).toBe(stops.length);
    if (!count) continue;
    expect(stops[0]).toBe(0);
    expect(stops.at(-1)).toBe(count - 1);
    expect(stops).toEqual([...stops].sort((a, b) => a - b));
  }
});
