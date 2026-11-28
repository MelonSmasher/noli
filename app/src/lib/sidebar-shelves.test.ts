import { expect, test } from "bun:test";
import type { ThreadActivity } from "@melonsmasher/noli-contracts";
import { shelfOf, type ShelfOptions } from "./sidebar-shelves";

const NOW = 1_000;
const BOTH: ShelfOptions = { working: true, waiting: true };
const NONE: ShelfOptions = { working: false, waiting: false };
const thread = (activity: ThreadActivity, extra: { agents?: number; asking?: number; settled?: boolean; snoozed?: boolean } = {}) => ({
  activity,
  active_agent_count: extra.agents ?? 0,
  waiting_agent_count: extra.asking ?? 0,
  snoozed_until_ms: extra.snoozed ? NOW + 1 : null,
  settlement: { settled: extra.settled ?? false, kept_active: false, reason: null, settled_ms: null, auto_settle_disabled: false },
});

test("working and waiting shelves follow the row's glyph", () => {
  expect(shelfOf(thread("running"), BOTH, NOW)).toBe("working");
  expect(shelfOf(thread("starting"), BOTH, NOW)).toBe("working");
  expect(shelfOf(thread("idle", { agents: 2 }), BOTH, NOW)).toBe("working");
  expect(shelfOf(thread("settling", { agents: 1 }), BOTH, NOW)).toBe("working");
  expect(shelfOf(thread("waiting"), BOTH, NOW)).toBe("waiting");
  expect(shelfOf(thread("waiting", { agents: 1 }), BOTH, NOW)).toBe("waiting");
  expect(shelfOf(thread("settling"), BOTH, NOW)).toBe("waiting");
  for (const activity of ["idle", "failed"] as const) expect(shelfOf(thread(activity), BOTH, NOW)).toBe("active");
});

test("a shelf that is off leaves its rows in the main list", () => {
  for (const activity of ["running", "starting", "waiting", "settling", "idle"] as const) {
    expect(shelfOf(thread(activity), NONE, NOW)).toBe("active");
    expect(shelfOf(thread(activity, { agents: 1 }), NONE, NOW)).toBe("active");
  }
  expect(shelfOf(thread("waiting", { agents: 1 }), { working: true, waiting: false }, NOW)).toBe("active");
  expect(shelfOf(thread("settling", { agents: 1 }), { working: true, waiting: false }, NOW)).toBe("working");
  expect(shelfOf(thread("waiting"), { working: true, waiting: false }, NOW)).toBe("active");
  expect(shelfOf(thread("running"), { working: false, waiting: true }, NOW)).toBe("active");
});

test("snooze and settlement outrank working and waiting", () => {
  expect(shelfOf(thread("running", { snoozed: true, settled: true }), BOTH, NOW)).toBe("snoozed");
  expect(shelfOf(thread("waiting", { settled: true }), BOTH, NOW)).toBe("settled");
  expect(shelfOf(thread("running", { agents: 1, settled: true }), BOTH, NOW)).toBe("settled");
});

test("a thread needing input leaves every shelf, whichever are on", () => {
  for (const options of [BOTH, NONE]) {
    expect(shelfOf(thread("needs_input", { agents: 1 }), options, NOW)).toBe("active");
    expect(shelfOf(thread("needs_input", { snoozed: true }), options, NOW)).toBe("active");
    expect(shelfOf(thread("needs_input", { settled: true }), options, NOW)).toBe("active");
    // A subagent's question counts too, while the main agent waits or runs.
    expect(shelfOf(thread("waiting", { agents: 1, asking: 1 }), options, NOW)).toBe("active");
    expect(shelfOf(thread("running", { agents: 1, asking: 1, snoozed: true }), options, NOW)).toBe("active");
  }
});
