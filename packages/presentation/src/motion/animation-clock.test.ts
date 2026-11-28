/// <reference types="bun" />
import { expect, test } from "bun:test";
import { ANIMATION_FPS, startAnimationClock, type AnimationClockHost, type ClockAnimation } from "./animation-clock";

class FakeAnimation implements ClockAnimation {
  playState: ClockAnimation["playState"] = "running";
  playbackRate = 1;
  /** The effect's CSS delay. */
  delay = 0;
  pauses = 0;
  resumes = 0;
  writes: { at: number; time: number }[] = [];
  private time: number;
  now = () => 0;
  constructor(time = 0) { this.time = time; }
  get currentTime() { return this.time; }
  set currentTime(time: number) { this.time = time; this.writes.push({ at: this.now(), time }); }
  pause() { this.pauses++; this.playState = "paused"; }
  play() { this.resumes++; this.playState = "running"; }
}

class FakeHost implements AnimationClockHost<FakeAnimation> {
  animations: FakeAnimation[];
  visible = new Set<FakeAnimation>();
  enabled = true;
  time = 1000;
  scans = 0;
  callbacks = 0;
  unsubscribed = false;
  private changed: (() => void) | null = null;
  private timer: { run: () => void; at: number } | null = null;
  constructor(...animations: FakeAnimation[]) {
    this.animations = animations;
    for (const animation of animations) {
      animation.now = () => this.time;
      this.visible.add(animation);
    }
  }
  add(animation: FakeAnimation) {
    animation.now = () => this.time;
    this.animations.push(animation);
    this.visible.add(animation);
    this.notify();
  }
  getAnimations() { this.scans++; return this.animations; }
  delay(animation: FakeAnimation) { return animation.delay; }
  isVisible(animation: FakeAnimation) { return this.visible.has(animation); }
  isEnabled() { return this.enabled; }
  now() { return this.time; }
  subscribe(changed: () => void) {
    this.changed = changed;
    return () => { this.changed = null; this.unsubscribed = true; };
  }
  setTimeout(run: () => void, ms: number) {
    this.timer = { run, at: this.time + ms };
    return this.timer;
  }
  clearTimeout(id: unknown) { if (id === this.timer) this.timer = null; }
  notify() { this.changed?.(); }
  get scheduledIn() { return this.timer ? this.timer.at - this.time : null; }
  advance(ms: number) {
    const end = this.time + ms;
    while (this.timer && this.timer.at <= end) {
      const timer = this.timer;
      this.time = timer.at;
      this.timer = null;
      this.callbacks++;
      timer.run();
    }
    this.time = end;
  }
  stall(ms: number) {
    this.time += ms;
    const timer = this.timer;
    this.timer = null;
    if (timer) { this.callbacks++; timer.run(); }
  }
}

test("targeted motion preserves its phase and never paints faster than 24FPS even on repeated lifecycle events", () => {
  const glow = new FakeAnimation(700);
  const host = new FakeHost(glow);
  const stop = startAnimationClock(host);
  expect(glow.pauses).toBe(1);
  for (let i = 0; i < 100; i++) { host.advance(5); host.notify(); }
  expect(glow.currentTime).toBeGreaterThan(1150);
  expect(glow.currentTime).toBeLessThanOrEqual(1200);
  expect(glow.writes.length).toBeLessThanOrEqual(13);
  for (let i = 1; i < glow.writes.length; i++) expect(glow.writes[i]!.at - glow.writes[i - 1]!.at).toBeGreaterThanOrEqual(1000 / ANIMATION_FPS);
  stop();
});

test("ticks use the cached animation list and sleep for the actual five-second quiet portion", () => {
  const sweep = new FakeAnimation();
  const host = new FakeHost(sweep);
  const stop = startAnimationClock(host);
  host.advance(3000);
  expect(sweep.currentTime).toBe(2800);
  const writes = sweep.writes.length;
  const callbacks = host.callbacks;
  expect(host.scheduledIn).toBe(4800);
  host.advance(4799);
  expect(sweep.writes.length).toBe(writes);
  expect(host.callbacks).toBe(callbacks);
  host.advance(1);
  expect(sweep.currentTime).toBe(7800);
  host.advance(100);
  expect(sweep.currentTime).toBeGreaterThan(7800);
  expect(host.scans).toBe(1);
  stop();
});

test("an animation first discovered during its quiet portion is not repainted until its next loop", () => {
  const glow = new FakeAnimation(4500);
  const host = new FakeHost(glow);
  const stop = startAnimationClock(host);
  const initialWrites = glow.writes.length;
  expect(host.scheduledIn).toBe(3300);
  host.advance(3299);
  expect(glow.writes.length).toBe(initialWrites);
  host.advance(1);
  expect(glow.currentTime).toBe(7800);
  stop();
});

test("an externally paused effect stays native and is never resumed", () => {
  const paused = new FakeAnimation(10);
  paused.playState = "paused";
  const host = new FakeHost(paused);
  const stop = startAnimationClock(host);
  host.advance(10000);
  expect(host.scheduledIn).toBeNull();
  for (const animation of host.animations) {
    expect(animation.pauses).toBe(0);
    expect(animation.writes.length).toBe(0);
    expect(animation.currentTime).toBe(10);
  }
  stop();
  expect(paused.playState).toBe("paused");
  expect(paused.resumes).toBe(0);
});

test("an empty clock schedules nothing, restarts for insertion and stops immediately on cancellation/removal", () => {
  const host = new FakeHost();
  const stop = startAnimationClock(host);
  expect(host.scheduledIn).toBeNull();
  const glow = new FakeAnimation();
  host.add(glow);
  expect(host.scheduledIn).not.toBeNull();
  host.advance(100);
  glow.playState = "idle";
  host.animations.length = 0;
  host.notify();
  expect(host.scheduledIn).toBeNull();
  expect(glow.resumes).toBe(0);
  stop();
  host.add(new FakeAnimation());
  expect(host.scheduledIn).toBeNull();
  expect(host.unsubscribed).toBe(true);
});

test("hidden/background and reduced-motion suspension stop timers and preserve phase on re-entry", () => {
  const glow = new FakeAnimation(700);
  const host = new FakeHost(glow);
  const stop = startAnimationClock(host);
  host.advance(100);
  host.enabled = false;
  host.notify();
  const held = glow.currentTime;
  const writes = glow.writes.length;
  expect(host.scheduledIn).toBeNull();
  host.advance(50000);
  expect(glow.currentTime).toBe(held);
  expect(glow.writes.length).toBe(writes);
  host.enabled = true;
  host.notify();
  expect(glow.currentTime).toBe(800);
  host.advance(42);
  expect(glow.currentTime).toBe(842);
  stop();
});

test("one offscreen element freezes independently while visible peers continue; all-offscreen has no timer", () => {
  const hidden = new FakeAnimation(1000);
  const visible = new FakeAnimation(1000);
  const host = new FakeHost(hidden, visible);
  const stop = startAnimationClock(host);
  host.visible.delete(hidden);
  host.notify();
  host.advance(100);
  expect(hidden.currentTime).toBe(1000);
  expect(visible.currentTime).toBeGreaterThan(1000);
  host.visible.delete(visible);
  host.notify();
  expect(host.scheduledIn).toBeNull();
  host.advance(50000);
  host.visible.add(hidden);
  host.notify();
  host.advance(42);
  expect(hidden.currentTime).toBe(1042);
  stop();
});

test("cleanup restores only owned native animation time/rate and is idempotent even in a quiet portion", () => {
  const glow = new FakeAnimation(4500);
  glow.playbackRate = 2;
  const alreadyPaused = new FakeAnimation(20);
  alreadyPaused.playState = "paused";
  const host = new FakeHost(glow, alreadyPaused);
  const stop = startAnimationClock(host);
  host.advance(1000);
  expect(glow.currentTime).toBe(4500);
  stop();
  expect(glow.currentTime).toBe(6500);
  expect(glow.playbackRate).toBe(2);
  expect(glow.playState).toBe("running");
  expect(glow.resumes).toBe(1);
  expect(alreadyPaused.resumes).toBe(0);
  expect(host.scheduledIn).toBeNull();
  stop();
  expect(glow.resumes).toBe(1);
});

test("dropping targeting restores a still-live owned effect without waiting for another frame", () => {
  const glow = new FakeAnimation(700);
  const host = new FakeHost(glow);
  const stop = startAnimationClock(host);
  host.advance(100);
  host.animations.length = 0;
  host.notify();
  expect(glow.currentTime).toBe(800);
  expect(glow.playState).toBe("running");
  expect(host.scheduledIn).toBeNull();
  stop();
});

test("a stalled callback skips missed frames rather than replaying them or slowing the animation", () => {
  const glow = new FakeAnimation(700);
  const host = new FakeHost(glow);
  const stop = startAnimationClock(host);
  const writes = glow.writes.length;
  host.stall(500);
  expect(glow.currentTime).toBe(1200);
  expect(glow.writes.length).toBe(writes + 1);
  expect(host.scheduledIn).toBeGreaterThanOrEqual(1000 / ANIMATION_FPS);
  stop();
});

test("positive CSS delays and playback rates retain native phase while the delay itself is idle", () => {
  const glow = new FakeAnimation(0);
  glow.delay = 1000;
  glow.playbackRate = 2;
  const host = new FakeHost(glow);
  const stop = startAnimationClock(host);
  expect(host.scheduledIn).toBe(500);
  host.advance(499);
  expect(glow.currentTime).toBe(0);
  host.advance(1);
  expect(glow.currentTime).toBe(1000);
  host.advance(42);
  expect(glow.currentTime).toBe(1084);
  stop();
});

test("late-starting targets join one shared paint cadence instead of creating staggered window repaints", () => {
  const first = new FakeAnimation();
  const host = new FakeHost(first);
  const stop = startAnimationClock(host);
  host.advance(20);
  const second = new FakeAnimation(500);
  host.add(second);
  host.advance(500);
  const paintedAt = [...new Set([...first.writes, ...second.writes].map(write => write.at))].sort((a, b) => a - b);
  for (let i = 1; i < paintedAt.length; i++) expect(paintedAt[i]! - paintedAt[i - 1]!).toBeGreaterThanOrEqual(1000 / ANIMATION_FPS);
  expect(first.currentTime).toBeGreaterThan(450);
  expect(second.currentTime).toBeGreaterThan(950);
  expect(host.scans).toBe(2);
  stop();
});

test("motion discovered already offscreen waits to run and keeps its initial phase", () => {
  const glow = new FakeAnimation(700);
  const host = new FakeHost(glow);
  host.visible.clear();
  const stop = startAnimationClock(host);
  expect(host.scheduledIn).toBeNull();
  host.advance(10000);
  expect(glow.currentTime).toBe(700);
  host.visible.add(glow);
  host.notify();
  host.advance(42);
  expect(glow.currentTime).toBe(742);
  stop();
});

test("a negative CSS delay preserves the already elapsed motion rather than restarting the loop", () => {
  const sweep = new FakeAnimation();
  sweep.delay = -1000;
  const host = new FakeHost(sweep);
  const stop = startAnimationClock(host);
  host.advance(1900);
  expect(sweep.currentTime).toBe(1800);
  expect(host.scheduledIn).toBe(4900);
  host.advance(4900);
  expect(sweep.currentTime).toBe(6800);
  stop();
});
