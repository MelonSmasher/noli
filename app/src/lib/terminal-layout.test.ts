/// <reference types="bun" />
import { expect, test } from "bun:test";
import { MIN_PANE_FRACTION, activeGroup, addGroup, closePane, cycleGroup, focusPane, initialLayout, minPaneFraction, paneCount, resizeSplit, setTitle, splitActive, type TerminalLayout } from "./terminal-layout";

const ids = (layout: TerminalLayout) => layout.groups.map((group) => group.panes.map((pane) => pane.id));

test("new tabs and splits get distinct shells and become active", () => {
  let layout = addGroup(initialLayout());
  layout = splitActive(layout);
  expect(ids(layout)).toEqual([[2], [4, 5]]);
  expect(layout.active).toBe(3);
  expect(activeGroup(layout)!.active).toBe(5);
  expect(activeGroup(layout)!.sizes).toEqual([0.5, 0.5]);
  expect(paneCount(layout)).toBe(3);
});

test("a split opens to the right of the active pane, not at the end", () => {
  let layout = splitActive(splitActive(initialLayout()));
  layout = focusPane(layout, 2);
  layout = splitActive(layout);
  expect(ids(layout)).toEqual([[2, 5, 3, 4]]);
});

test("closing a pane gives its width to the neighbour that takes its place", () => {
  let layout = splitActive(splitActive(initialLayout()));
  layout = resizeSplit(layout, 1, 0, 0.2);
  const [a, b, c] = activeGroup(layout)!.sizes;
  layout = closePane(layout, 3);
  const sizes = activeGroup(layout)!.sizes;
  expect(sizes[0]).toBeCloseTo(a!);
  expect(sizes[1]).toBeCloseTo(b! + c!);
  expect(activeGroup(layout)!.active).toBe(4);
});

test("closing a tab's last pane closes the tab and activates its neighbour", () => {
  let layout = addGroup(addGroup(initialLayout()));
  layout = { ...layout, active: 3 };
  layout = closePane(layout, 4);
  expect(ids(layout)).toEqual([[2], [6]]);
  expect(layout.active).toBe(5);
  layout = closePane(closePane(layout, 6), 2);
  expect(layout.groups).toEqual([]);
});

test("dragging a divider moves only its two panes and respects the minimum width", () => {
  let layout = splitActive(splitActive(initialLayout()));
  layout = resizeSplit(layout, 1, 1, -5);
  const sizes = activeGroup(layout)!.sizes;
  expect(sizes[0]).toBeCloseTo(1 / 3);
  expect(sizes[1]).toBeCloseTo(MIN_PANE_FRACTION);
  expect(sizes.reduce((sum, size) => sum + size)).toBeCloseTo(1);
  expect(resizeSplit(layout, 1, 2, 0.1)).toBe(layout);
});

test("with 9 to 16 panes a divider still moves smoothly and keeps every pane above its minimum", () => {
  for (let count = 9; count <= 16; count++) {
    let layout = initialLayout();
    for (let i = 1; i < count; i++) layout = splitActive(layout);
    // A zero-length drag must not move anything.
    expect(resizeSplit(layout, 1, 0, 0)).toBe(layout);
    const min = minPaneFraction(count);
    for (const delta of [0.01, -0.01, 1, -1]) {
      const sizes = activeGroup(resizeSplit(layout, 1, 3, delta))!.sizes;
      expect(Math.min(...sizes)).toBeGreaterThanOrEqual(min - 1e-9);
      expect(sizes.reduce((sum, size) => sum + size)).toBeCloseTo(1);
    }
    expect(activeGroup(resizeSplit(layout, 1, 3, 0.01))!.sizes[3]).toBeCloseTo(1 / count + 0.01);
  }
});

test("tab cycling wraps around and titles are trimmed", () => {
  let layout = addGroup(addGroup(initialLayout()));
  expect(cycleGroup(layout, 1).active).toBe(1);
  expect(cycleGroup(layout, -1).active).toBe(3);
  layout = setTitle(layout, 2, "  vim README.md ");
  expect(layout.groups[0]!.panes[0]!.title).toBe("vim README.md");
});
