import { expect, test } from "bun:test";
import { disclosure, holdRowId, type TimelineSets } from "./timeline-state";

const sets = (): TimelineSets<Set<string>> => ({ open: new Set(), held: new Set() });

test("a disclosure reopens as left and leaves other disclosures and held rows alone", () => {
  const state = sets();
  state.open.add("tool:other");
  const [isOpen, setOpen] = disclosure(state, "tool:a");
  expect(isOpen()).toBe(false);
  setOpen(true);
  // A remounted row reads the same id back.
  expect(disclosure(state, "tool:a")[0]()).toBe(true);
  setOpen(true);
  expect([...state.open].sort()).toEqual(["tool:a", "tool:other"]);
  setOpen(false);
  expect(isOpen()).toBe(false);
  expect([...state.open]).toEqual(["tool:other"]);
  expect(state.held.size).toBe(0);
});

test("held rows follow the latest hold and a missing row id changes nothing", () => {
  const state = sets();
  holdRowId(state, "row:1", true);
  holdRowId(state, "row:2", true);
  holdRowId(state, "row:1", false);
  expect([...state.held]).toEqual(["row:2"]);
  holdRowId(state, undefined, true);
  holdRowId(state, undefined, false);
  expect([...state.held]).toEqual(["row:2"]);
  expect(state.open.size).toBe(0);
});
