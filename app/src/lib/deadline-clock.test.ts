import { expect, test } from "bun:test";
// Match the client runtime used by the rune-module test preload.
// @ts-ignore Svelte does not publish declarations for its client test runtime.
import { effect_root, flush, get, set, state } from "svelte/internal/client";
import { deadlineClock, type DeadlineClock, type DeadlineTimers } from "./deadline-clock.svelte";

const MAX = 2_147_483_647;

/** A fake clock: timers fire only when `advance` passes them. */
function fakeTimers(start = 0) {
  let time = start, next = 0;
  const pending = new Map<number, { at: number; callback: () => void; delay: number }>();
  const timers: DeadlineTimers = {
    now: () => time,
    setTimeout(callback, delay) { pending.set(++next, { at: time + delay, callback, delay }); return next; },
    clearTimeout(id) { pending.delete(id as number); },
  };
  return {
    timers,
    delays: () => [...pending.values()].map(timer => timer.delay),
    /** Moves the clock, firing due timers in order, flushing effects after each. */
    advance(to: number) {
      for (;;) {
        const due = [...pending.entries()].filter(([, timer]) => timer.at <= to).sort((a, b) => a[1].at - b[1].at)[0];
        if (!due) break;
        pending.delete(due[0]);
        time = due[1].at;
        due[1].callback();
        flush();
      }
      time = to;
    },
  };
}

function mount(deadlines: number[], clock: ReturnType<typeof fakeTimers>, visible = true) {
  const shown = state(visible);
  const list = state(deadlines);
  let value!: DeadlineClock;
  const dispose = effect_root(() => { value = deadlineClock(() => get(shown), () => get(list), clock.timers); });
  flush();
  return {
    now: () => value.now,
    show(next: boolean) { set(shown, next); flush(); },
    /** Replaces the pending entries, as a row update does. */
    entries(next: number[]) { set(list, next); flush(); },
    dispose,
  };
}

test("rearms for each pending deadline in turn without replacing entries", () => {
  const clock = fakeTimers(0);
  const mounted = mount([1_000, 2_500], clock);
  try {
    expect(clock.delays()).toEqual([1_000]);
    clock.advance(1_000);
    expect(mounted.now()).toBe(1_000);
    expect(clock.delays()).toEqual([1_500]);
    clock.advance(2_500);
    expect(mounted.now()).toBe(2_500);
    expect(clock.delays()).toEqual([]);
  } finally { mounted.dispose(); }
});

test("a deadline added after an idle period waits only for its remainder", () => {
  const clock = fakeTimers(0);
  const mounted = mount([], clock);
  try {
    expect(clock.delays()).toEqual([]);
    clock.advance(10_000);
    mounted.entries([12_000]);
    expect(mounted.now()).toBe(10_000);
    expect(clock.delays()).toEqual([2_000]);
    clock.advance(12_000);
    expect(mounted.now()).toBe(12_000);
    expect(clock.delays()).toEqual([]);
  } finally { mounted.dispose(); }
});

test("updating the entries before a deadline never postpones it", () => {
  const clock = fakeTimers(0);
  const mounted = mount([5_000], clock);
  try {
    expect(clock.delays()).toEqual([5_000]);
    clock.advance(3_000);
    mounted.entries([5_000, 9_000]);
    expect(clock.delays()).toEqual([2_000]);
    clock.advance(4_000);
    mounted.entries([5_000, 9_000, 20_000]);
    expect(clock.delays()).toEqual([1_000]);
    clock.advance(5_000);
    expect(mounted.now()).toBe(5_000);
    expect(clock.delays()).toEqual([4_000]);
  } finally { mounted.dispose(); }
});

test("an already-expired deadline added later reads as expired at once", () => {
  const clock = fakeTimers(0);
  const mounted = mount([], clock);
  try {
    clock.advance(10_000);
    mounted.entries([8_000]);
    // The clock already stands past the deadline: the row shows Expired with no timer.
    expect(mounted.now()).toBe(10_000);
    expect(mounted.now() >= 8_000).toBe(true);
    expect(clock.delays()).toEqual([]);
  } finally { mounted.dispose(); }
});

test("a deadline beyond the timeout cap rearms for the remainder", () => {
  const clock = fakeTimers(0);
  const far = MAX + 5_000;
  const mounted = mount([far], clock);
  try {
    expect(clock.delays()).toEqual([MAX]);
    clock.advance(MAX);
    expect(mounted.now()).toBe(MAX);
    expect(clock.delays()).toEqual([5_000]);
    clock.advance(far);
    expect(mounted.now()).toBe(far);
    expect(clock.delays()).toEqual([]);
  } finally { mounted.dispose(); }
});

test("settled rows schedule nothing; passed deadlines are ignored", () => {
  const clock = fakeTimers(10_000);
  const none = mount([], clock);
  const past = mount([5_000, 10_000], clock);
  try { expect(clock.delays()).toEqual([]); } finally { none.dispose(); past.dispose(); }
});

test("hiding cancels the pending timer and showing refreshes the time once", () => {
  const clock = fakeTimers(0);
  const mounted = mount([1_000, 3_000], clock);
  try {
    expect(clock.delays()).toEqual([1_000]);
    mounted.show(false);
    expect(clock.delays()).toEqual([]);
    clock.advance(2_000);
    expect(mounted.now()).toBe(0);
    mounted.show(true);
    expect(mounted.now()).toBe(2_000);
    expect(clock.delays()).toEqual([1_000]);
  } finally { mounted.dispose(); }
  const hidden = mount([1_000], clock, false);
  try { expect(clock.delays()).toEqual([]); } finally { hidden.dispose(); }
});

test("disposing the row cancels its timer", () => {
  const clock = fakeTimers(0);
  const mounted = mount([1_000], clock);
  mounted.dispose();
  expect(clock.delays()).toEqual([]);
});
