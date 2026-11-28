/** Only the timeline sweep and the three outcome/attention glows use this clock.
 * Their CSS contains 2.8 seconds of motion followed by five stationary seconds.
 * Native transitions, progress glyphs and unrelated infinite animations keep
 * their own timing. Discovery happens on host lifecycle changes, not each frame.
 */
export const ANIMATION_FPS = 24;
/** The moving part of each cycle; the rest of the cycle holds the last frame. */
export const MOTION_MS = 2800;
export const CYCLE_MS = 7800;

export type Motion = "timeline-sweep" | "attention-glow" | "status-glow";
export const MOTIONS: readonly Motion[] = ["timeline-sweep", "attention-glow", "status-glow"];

/** The Web Animations `Animation` members the clock drives. */
export interface ClockAnimation {
  readonly playState: "idle" | "running" | "paused" | "finished";
  /** Milliseconds; Web Animations may also report a CSS numeric value object. */
  currentTime: number | object | null;
  readonly playbackRate: number;
  play(): void;
  pause(): void;
}

export interface AnimationClockHost<A extends ClockAnimation = ClockAnimation> {
  /** The animations to drive: only infinite `CYCLE_MS` loops of a `Motion`, as the host judges them. */
  getAnimations(): A[];
  /** The effect's start delay in milliseconds (may be negative). */
  delay(animation: A): number;
  isVisible(animation: A): boolean;
  isEnabled(): boolean;
  subscribe(changed: () => void): () => void;
  now(): number;
  setTimeout(run: () => void, ms: number): unknown;
  clearTimeout(id: unknown): void;
}

interface DrivenAnimation<A extends ClockAnimation> {
  animation: A;
  time: number;
  updatedAt: number;
  paintedAt: number;
  paintedTime: number;
  active: boolean;
  delay: number;
}

/** Drive the host's explicitly selected animations; useful with a fake host
 * for deterministic lifecycle tests as well as a document adapter. */
export function startAnimationClock<A extends ClockAnimation>(host: AnimationClockHost<A>): () => void {
  const frameMs = 1000 / ANIMATION_FPS;
  const driven = new Map<A, DrivenAnimation<A>>();
  let timer: unknown = null;
  let stopped = false;
  let lastPaintAt = -Infinity;

  const advance = (entry: DrivenAnimation<A>, now: number) => {
    if (entry.active) entry.time += Math.max(0, now - entry.updatedAt) * entry.animation.playbackRate;
    entry.updatedAt = now;
  };
  const restore = (entry: DrivenAnimation<A>) => {
    // Never resurrect a cancelled/finished animation or resume one we did not own.
    if (entry.animation.playState !== "paused") return;
    entry.animation.currentTime = entry.time;
    entry.animation.play();
  };
  const clearTimer = () => {
    if (timer !== null) host.clearTimeout(timer);
    timer = null;
  };
  const phase = (time: number, delay: number) => ((time - delay) % CYCLE_MS + CYCLE_MS) % CYCLE_MS;

  const tick = () => {
    clearTimer();
    if (stopped) return;
    const now = host.now();
    let next = Infinity;
    let painted = false;
    for (const entry of driven.values()) {
      const animation = entry.animation;
      if (animation.playState === "idle" || animation.playState === "finished") {
        driven.delete(animation);
        continue;
      }
      advance(entry, now);
      if (!entry.active) continue;
      const allowedAt = Math.max(entry.paintedAt + frameMs, lastPaintAt + frameMs);
      const currentPhase = phase(entry.time, entry.delay);
      const beforeStart = entry.time < entry.delay;
      const moving = !beforeStart && currentPhase < MOTION_MS;
      const wasMoving = entry.paintedTime >= entry.delay && phase(entry.paintedTime, entry.delay) < MOTION_MS;
      if (now >= allowedAt && (moving || wasMoving)) {
        // Hold the final moving frame throughout the quiet portion. Do not keep
        // assigning currentTime (and invalidating styles) during the five-second hold.
        const time = moving ? entry.time : entry.time - currentPhase + MOTION_MS;
        animation.currentTime = time;
        entry.paintedTime = time;
        entry.paintedAt = now;
        painted = true;
      }
      const rate = animation.playbackRate;
      if (rate <= 0) continue;
      let due: number;
      if (beforeStart) due = now + (entry.delay - entry.time) / rate;
      else if (moving) due = Math.max(entry.paintedAt + frameMs, allowedAt);
      else if (wasMoving && now < allowedAt) due = allowedAt;
      else due = now + (CYCLE_MS - currentPhase) / rate;
      next = Math.min(next, Math.max(due, entry.paintedAt + frameMs));
    }
    if (painted) {
      lastPaintAt = now;
      next = Math.max(next, now + frameMs);
    }
    if (next !== Infinity) timer = host.setTimeout(tick, Math.max(1, Math.ceil(next - now)));
  };

  const refresh = () => {
    if (stopped) return;
    const now = host.now();
    const present = new Set(host.getAnimations());
    const enabled = host.isEnabled();
    for (const [animation, entry] of driven) {
      advance(entry, now);
      if (!present.has(animation)) {
        restore(entry);
        driven.delete(animation);
      } else entry.active = enabled && host.isVisible(animation);
    }
    for (const animation of present) {
      if (driven.has(animation) || animation.playState !== "running") continue;
      const time = Number(animation.currentTime ?? 0);
      animation.pause();
      driven.set(animation, {
        animation, time, paintedTime: time, updatedAt: now, paintedAt: now,
        active: enabled && host.isVisible(animation),
        delay: host.delay(animation),
      });
    }
    tick();
  };
  const unsubscribe = host.subscribe(refresh);
  refresh();
  return () => {
    if (stopped) return;
    stopped = true;
    unsubscribe();
    clearTimer();
    const now = host.now();
    for (const entry of driven.values()) {
      advance(entry, now);
      restore(entry);
    }
    driven.clear();
  };
}
