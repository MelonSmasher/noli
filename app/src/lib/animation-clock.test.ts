/// <reference types="bun" />
import { expect, test } from "bun:test";
import { clockEligible, startDocumentAnimationClock } from "./animation-clock";

class FakeAnimation {
  animationName = "svelte-fixture-status-glow";
  playState: AnimationPlayState = "running";
  playbackRate = 1;
  pauses = 0;
  resumes = 0;
  writes: { at: number; time: number }[] = [];
  timing: EffectTiming = { iterations: Infinity, duration: 7800, delay: 0, direction: "normal", iterationStart: 0, easing: "linear" };
  frames: Keyframe[] = [];
  target: unknown = null;
  pseudoElement: string | null = null;
  private time: number;
  now = () => 0;
  constructor(time = 0) { this.time = time; }
  get currentTime() { return this.time; }
  set currentTime(time: number) { this.time = time; this.writes.push({ at: this.now(), time }); }
  get effect() { return { getTiming: () => this.timing, getKeyframes: () => this.frames, target: this.target, pseudoElement: this.pseudoElement }; }
  pause() { this.pauses++; this.playState = "paused"; }
  play() { this.resumes++; this.playState = "running"; }
}

test("only infinite, forward, unstepped 7.8 s loops of a clock motion are eligible; finite, stepped and unrelated effects stay native", () => {
  const glow = new FakeAnimation(10);
  const sweep = new FakeAnimation(10);
  sweep.animationName = "timeline-sweep";
  const finite = new FakeAnimation(10);
  finite.timing.iterations = 1;
  const spinner = new FakeAnimation(10);
  spinner.timing.easing = "steps(10)";
  const stepFrame = new FakeAnimation(10);
  stepFrame.frames = [{ easing: "step-end" }];
  const unrelated = new FakeAnimation(10);
  unrelated.animationName = "sparkles";
  const suffixOnly = new FakeAnimation(10);
  suffixOnly.animationName = "nostatus-glow";
  const wrongDuration = new FakeAnimation(10);
  wrongDuration.timing.duration = 800;
  const reverse = new FakeAnimation(10);
  reverse.playbackRate = -1;
  const alternate = new FakeAnimation(10);
  alternate.timing.direction = "alternate";
  const eligible = (animation: FakeAnimation) => clockEligible(animation as unknown as Animation);
  expect(eligible(glow)).toBe(true);
  expect(eligible(sweep)).toBe(true);
  for (const animation of [finite, spinner, stepFrame, unrelated, suffixOnly, wrongDuration, reverse, alternate]) expect(eligible(animation)).toBe(false);
});

test("the document adapter selects only real targets, observes new/removed elements, and tears down its observers", () => {
  const saved = new Map<string, PropertyDescriptor | undefined>();
  const install = (name: string, value: unknown) => {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, value, writable: true });
  };
  const events = new EventTarget();
  const media = Object.assign(new EventTarget(), { matches: false });
  let mutationChanged: (records: MutationRecord[]) => void = () => {};
  let intersectionChanged: (records: IntersectionObserverEntry[]) => void = () => {};
  let mutationDisconnected = false;
  let intersectionDisconnected = false;
  const observed = new Set<Element>();
  let now = 1000;
  let timer: (() => void) | null = null;
  let frames: (() => void)[] = [];
  const flushFrame = () => { const due = frames; frames = []; for (const run of due) run(); };
  let discoveries = 0;
  // Elements expose no per-element animation query: discovery never walks them.
  class ElementFixture {
    isConnected = true;
    inViewport = true;
    hidden = false;
    marker: string | null = null;
    animations: FakeAnimation[] = [];
    getAttribute() { return this.marker; }
    getClientRects() { return this.hidden ? [] : [{}]; }
    getBoundingClientRect() { return { top: this.inViewport ? 1 : 2000, left: 1, bottom: this.inViewport ? 20 : 2020, right: 20 }; }
  }
  const own = (element: ElementFixture, ...animations: FakeAnimation[]) => { for (const animation of animations) { animation.target = element; element.animations.push(animation); } };
  const status = new ElementFixture();
  status.marker = "status";
  const glow = new FakeAnimation(700);
  const unrelated = new FakeAnimation();
  unrelated.animationName = "native-loop";
  const wrongTarget = new FakeAnimation();
  wrongTarget.animationName = "attention-glow";
  const finite = new FakeAnimation();
  finite.timing.iterations = 1;
  own(status, glow, unrelated, wrongTarget, finite);
  const plain = new ElementFixture();
  own(plain, new FakeAnimation());
  // Hundreds of still rows, as in a long conversation (#326).
  const still = Array.from({ length: 500 }, () => new ElementFixture());
  // An attention glow mounted later, as a row that starts needing the reader.
  const sweep = new ElementFixture();
  sweep.marker = "attention";
  const pseudo = new FakeAnimation();
  pseudo.animationName = "attention-glow";
  own(sweep, pseudo);
  const elements = [status, plain, ...still];
  const documentFixture = {
    hidden: false,
    documentElement: {},
    getAnimations: () => { discoveries++; return elements.flatMap(element => element.animations); },
    addEventListener: events.addEventListener.bind(events),
    removeEventListener: events.removeEventListener.bind(events),
  };
  const windowFixture = {
    innerWidth: 1000, innerHeight: 1000,
    matchMedia: () => media,
    setTimeout: (run: () => void) => { timer = run; return 1; },
    clearTimeout: () => { timer = null; },
    requestAnimationFrame: (run: () => void) => { frames.push(run); return frames.length; },
    cancelAnimationFrame: () => { frames = []; },
  };
  try {
    install("Element", ElementFixture);
    install("document", documentFixture);
    install("window", windowFixture);
    install("performance", { now: () => now });
    install("getComputedStyle", () => ({ visibility: "visible" }));
    install("MutationObserver", class {
      constructor(callback: (records: MutationRecord[]) => void) { mutationChanged = callback; }
      observe() {}
      disconnect() { mutationDisconnected = true; }
    });
    install("IntersectionObserver", class {
      constructor(callback: (records: IntersectionObserverEntry[]) => void) { intersectionChanged = callback; }
      observe(element: Element) { observed.add(element); }
      unobserve(element: Element) { observed.delete(element); }
      disconnect() { observed.clear(); intersectionDisconnected = true; }
    });
    const stop = startDocumentAnimationClock();
    expect(glow.pauses).toBe(1);
    expect(unrelated.pauses).toBe(0);
    expect(wrongTarget.pauses).toBe(0);
    expect(finite.pauses).toBe(0);
    expect(plain.animations[0]!.pauses).toBe(0);
    elements.push(sweep);
    // Every mutation of a frame (typing, live rows) costs one discovery, in that frame.
    const before = discoveries;
    for (let index = 0; index < 50; index++) mutationChanged([{ type: "childList", addedNodes: [sweep] }] as unknown as MutationRecord[]);
    expect(pseudo.pauses).toBe(0);
    expect(discoveries).toBe(before);
    flushFrame();
    expect(discoveries).toBe(before + 1);
    expect(pseudo.pauses).toBe(1);
    // Only the owners of driven effects are observed, never the still rows.
    expect(observed.size).toBe(2);
    status.inViewport = false;
    sweep.inViewport = false;
    intersectionChanged([status, sweep].map(target => ({ target, isIntersecting: false, intersectionRect: { width: 0, height: 0 } })) as unknown as IntersectionObserverEntry[]);
    expect(timer).toBeNull();
    now += 50000;
    status.inViewport = true;
    intersectionChanged([{ target: status, isIntersecting: true, intersectionRect: { width: 19, height: 19 } }] as unknown as IntersectionObserverEntry[]);
    expect(glow.currentTime).toBe(700);
    expect(timer).not.toBeNull();
    documentFixture.hidden = true;
    events.dispatchEvent(new Event("visibilitychange"));
    expect(timer).toBeNull();
    documentFixture.hidden = false;
    events.dispatchEvent(new Event("visibilitychange"));
    expect(timer).not.toBeNull();
    media.matches = true;
    media.dispatchEvent(new Event("change"));
    expect(timer).toBeNull();
    media.matches = false;
    media.dispatchEvent(new Event("change"));
    expect(timer).not.toBeNull();
    status.marker = null;
    mutationChanged([{ type: "attributes", target: status, addedNodes: [] }] as unknown as MutationRecord[]);
    flushFrame();
    expect(glow.playState).toBe("running");
    expect(observed.size).toBe(1);
    stop();
    expect(pseudo.playState).toBe("running");
    expect(mutationDisconnected).toBe(true);
    expect(intersectionDisconnected).toBe(true);
    expect(timer).toBeNull();
  } finally {
    for (const [name, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
