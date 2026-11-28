/// <reference types="bun" />
import { expect, test } from "bun:test";
import { RowLayout } from "./timeline-window";

const ids = (count: number, from = 0) => Array.from({ length: count }, (_, index) => `row-${from + index}`);
const options = { overscan: 800, maxOutside: 8 };

test("lazy estimates are bounded by mounted ranges and preserve row anchors", () => {
  const layout = new RowLayout();
  let estimates = 0;
  const estimate = () => { estimates++; return 280; };
  layout.setRows(ids(50_000), estimate, undefined, 120);
  expect(estimates).toBe(0);
  const anchor = "row-25000";
  const delta = 17;
  const ranges = layout.segments(layout.offset(layout.indexOf(anchor)) + delta, 900, options, [{ start: 3, end: 4 }]);
  layout.estimateRanges(ranges, estimate);
  expect(estimates).toBeLessThanOrEqual(26);
  const correctedTop = layout.offset(layout.indexOf(anchor)) + delta;
  expect(layout.id(layout.indexAt(correctedTop))).toBe(anchor);
  expect(correctedTop - layout.offset(layout.indexOf(anchor))).toBe(delta);
  const once = estimates;
  layout.estimateRanges(ranges, estimate);
  expect(estimates).toBe(once);
  layout.setRows([...ids(20, -20), ...ids(50_000)], estimate, undefined, 120);
  expect(estimates).toBe(once);
  expect(layout.id(layout.indexAt(layout.offset(layout.indexOf(anchor)) + delta))).toBe(anchor);
});

test("mounted rows depend on the viewport, not on how much history is loaded", () => {
  const counts = [500, 5_000, 50_000].map((total) => {
    const layout = new RowLayout();
    layout.setRows(ids(total), () => 280);
    const middle = layout.total / 2;
    return layout.segments(middle, 900, options).reduce((sum, segment) => sum + segment.end - segment.start, 0);
  });
  expect(new Set(counts).size).toBe(1);
  // Visible rows plus at most `maxOutside` rows beyond each edge.
  expect(counts[0]).toBeLessThanOrEqual(Math.ceil(900 / 280) + 1 + 2 * options.maxOutside);
});

test("overscan is bounded in rows even when rows are tiny", () => {
  const layout = new RowLayout();
  layout.setRows(ids(10_000), () => 1);
  const [segment] = layout.segments(layout.total / 2, 900, options);
  const visible = Math.ceil(900 / 1) + 1;
  expect(segment!.end - segment!.start).toBeLessThanOrEqual(visible + 2 * options.maxOutside);
});

test("prepending rows leaves existing rows' measured heights and relative offsets intact", () => {
  const layout = new RowLayout();
  layout.setRows(ids(100, 100), () => 100);
  layout.measure("row-150", 640);
  const before = layout.offset(layout.indexOf("row-160")) - layout.offset(layout.indexOf("row-150"));
  layout.setRows([...ids(100, 0), ...ids(100, 100)], () => 100);
  expect(layout.offset(layout.indexOf("row-151")) - layout.offset(layout.indexOf("row-150"))).toBe(640);
  expect(layout.offset(layout.indexOf("row-160")) - layout.offset(layout.indexOf("row-150"))).toBe(before);
});

test("a streaming row is estimated again as it grows; settled rows keep their first estimate", () => {
  const layout = new RowLayout();
  let size = 100;
  const volatile = (id: string) => id.startsWith("draft:");
  layout.setRows(["a", "draft:1"], () => size, volatile);
  size = 400;
  layout.setRows(["a", "draft:1"], () => size, volatile);
  expect(layout.offset(1)).toBe(100);
  expect(layout.total - layout.offset(1)).toBe(400);
});

test("pinned ranges far from the viewport stay mounted, with gaps sized to the rows between", () => {
  const layout = new RowLayout();
  layout.setRows(ids(1_000), () => 80);
  const segments = layout.segments(layout.total - 900, 900, options, [{ start: 3, end: 4 }]);
  expect(segments[0]).toEqual({ start: 3, end: 4 });
  const slots = layout.slots(ids(1_000).map((id) => ({ id })), segments);
  const gaps = slots.filter((slot) => slot.kind === "gap");
  const height = slots.reduce((sum, slot) => sum + (slot.kind === "gap" ? slot.height : layout.offset(slot.index + 1) - layout.offset(slot.index)), 0);
  expect(height).toBe(layout.total);
  expect(gaps.map((gap) => gap.kind === "gap" && [gap.start, gap.end])).toEqual([[0, 3], [4, segments[1]!.start]]);
});

test("a width change drops offscreen measurements but keeps mounted rows until they report", () => {
  const layout = new RowLayout();
  layout.setRows(["a", "b", "c"], () => 50);
  layout.measure("a", 300);
  layout.measure("c", 300);
  layout.resetWidth(new Set(["c"]), () => 90);
  expect(layout.offset(1)).toBe(90);
  expect(layout.total - layout.offset(2)).toBe(300);
});

test("indexAt finds the row containing an offset and clamps outside the content", () => {
  const layout = new RowLayout();
  layout.setRows(["a", "b", "c"], () => 100);
  expect([layout.indexAt(-50), layout.indexAt(0), layout.indexAt(99.9), layout.indexAt(100), layout.indexAt(10_000)]).toEqual([0, 0, 0, 1, 2]);
  expect(new RowLayout().indexAt(0)).toBe(-1);
});
