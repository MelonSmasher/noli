import { expect, test } from "bun:test";
import { childLifecycleChecks, childOpeningChecks, childPersistenceChecks, childStatsDelta, childWindowChecks, type ChildStats, type ChildWindow } from "./checks";

const stats = (): ChildStats => ({ outputCalls: 0, outputBytes: 0, rosterReads: 2, rosterTicks: 11, events: 36, appendedSpans: 36, appendedBytes: 21600, seededHistories: 377, seededBytes: 210 << 20, lifecycleEvents: 0, lifecycleStarted: 0, lifecycleFinished: 0, lifecycleChildren: 0, outputByAgent: {} });
const hidden = (): ChildWindow => ({ stats: stats(), counters: {}, selectedEvents: 0 });
const fixture = { agents: 377, childHistoryKb: 475 };
const passes = (window: ChildWindow) => childWindowChecks(window, true).every(check => check.pass);

test("child qualification rejects missing producers, hidden work and progress-only writes", () => {
  expect(childOpeningChecks(stats(), fixture).every(check => check.pass)).toBe(true);
  expect(passes(hidden())).toBe(true);
  for (const change of [{ outputCalls: 3 }, { outputBytes: (1 << 20) + 1 }, { seededHistories: 0 }, { seededBytes: 1 }]) expect(childOpeningChecks({ ...stats(), ...change }, fixture).every(check => check.pass)).toBe(false);
  for (const change of [{ rosterReads: 0 }, { rosterTicks: 0 }, { events: 0 }, { appendedSpans: 0 }, { outputCalls: 1 }]) expect(passes({ ...hidden(), stats: { ...stats(), ...change } })).toBe(false);
  for (const counter of ["children.saveMetadata", "children.loadHistory", "children.readHistory", "children.saveHistory", "history.project", "history.update"]) expect(passes({ ...hidden(), counters: { [counter]: 1 } })).toBe(false);
});

test("selected child byte budget requires reads and rejects a full-history reread control", () => {
  const window: ChildWindow = { ...hidden(), selectedId: "child-0001", selectedEvents: 3, counters: { "children.readHistory": 3, "history.project": 3 }, stats: { ...stats(), outputCalls: 3, outputBytes: 360000, outputByAgent: { "child-0001": { calls: 3, bytes: 360000 } } } };
  expect(passes(window)).toBe(true);
  expect(passes({ ...window, selectedEvents: 0 })).toBe(false);
  expect(passes({ ...window, stats: stats() })).toBe(false);
  expect(passes({ ...window, stats: { ...window.stats, outputBytes: 1500000, outputCalls: 15, outputByAgent: { "child-0001": { calls: 15, bytes: 1500000 } } } })).toBe(false);
  expect(passes({ ...window, stats: { ...window.stats, outputByAgent: { ...window.stats.outputByAgent, sibling: { calls: 1, bytes: 100 } } } })).toBe(false);
});

test("child counter windows exclude opening traffic and preserve per-child attribution", () => {
  const before = { ...stats(), outputCalls: 5, outputBytes: 500000, outputByAgent: { child: { calls: 5, bytes: 500000 } } };
  const after = { ...before, outputCalls: 8, outputBytes: 860000, outputByAgent: { child: { calls: 8, bytes: 860000 } } };
  expect(childStatsDelta(after, before)).toEqual({ outputCalls: 3, outputBytes: 360000, rosterReads: 0, rosterTicks: 0, events: 0, appendedSpans: 0, appendedBytes: 0, seededHistories: 0, seededBytes: 0, lifecycleEvents: 0, lifecycleStarted: 0, lifecycleFinished: 0, lifecycleChildren: 0, outputByAgent: { child: { calls: 3, bytes: 360000 } } });
  expect(before.outputByAgent.child.bytes).toBe(500000);
});

test("persistence burst budget rejects per-event writes and insufficient stimulus", () => {
  const burst = { ...hidden(), selectedId: "child-0001", selectedEvents: 11 };
  expect(childPersistenceChecks(burst, 11000).every(check => check.pass)).toBe(true);
  expect(childPersistenceChecks({ ...burst, counters: { "children.saveHistory": 4 } }, 11000).every(check => check.pass)).toBe(true);
  expect(childPersistenceChecks({ ...burst, counters: { "children.saveHistory": 11 } }, 11000).every(check => check.pass)).toBe(false);
  expect(childPersistenceChecks({ ...burst, selectedEvents: 3 }, 11000).every(check => check.pass)).toBe(false);
});

test("lifecycle budget rejects full-history projection, per-transition writes and missing work", () => {
  const window = { ...hidden(), counters: { "history.update": 11, "children.saveMetadata": 4 }, stats: { ...stats(), lifecycleEvents: 11, lifecycleStarted: 440, lifecycleFinished: 400, lifecycleChildren: 365 } };
  const accepted = (sample: ChildWindow) => childLifecycleChecks(sample, 11000).every(check => check.pass);
  expect(accepted(window)).toBe(true);
  expect(accepted({ ...window, counters: { ...window.counters, "children.saveMetadata": 11 } })).toBe(false);
  expect(accepted({ ...window, counters: { ...window.counters, "history.project": 1 } })).toBe(false);
  expect(accepted({ ...window, counters: { "history.update": 0 } })).toBe(false);
  for (const change of [{ lifecycleEvents: 0 }, { lifecycleStarted: 0 }, { lifecycleFinished: 0 }, { lifecycleChildren: 40 }, { rosterReads: 0 }, { outputCalls: 1 }]) expect(accepted({ ...window, stats: { ...window.stats, ...change } })).toBe(false);
});
