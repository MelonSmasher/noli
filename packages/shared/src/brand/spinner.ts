import type { LitDot } from "./braille.ts";

/**
 * Noli's trail spinner: a head dot walks the cell's eight dots clockwise from the top left, two
 * fading dots behind it, the way the wordmark's trail follows the mark.
 */
export const TRAIL_PATH = [1, 4, 5, 6, 8, 7, 3, 2] as const;

/** Opacity of the head, then of each dot trailing it. */
export const TRAIL_OPACITY = [1, 0.55, 0.22] as const;

/** One frame per step of the head: the lit dots in path order, head first. */
export const SPINNER_FRAMES: readonly (readonly LitDot[])[] = TRAIL_PATH.map((_, head) =>
  TRAIL_OPACITY.map((opacity, behind) => ({
    dot: TRAIL_PATH[(head - behind + TRAIL_PATH.length) % TRAIL_PATH.length]!,
    opacity,
  })),
);

/** Each frame shows for 100ms with discrete swaps (no tweening); one cycle is 800ms. */
export const SPINNER_FRAME_MS = 100;

/** A running thread's spinner takes 125ms per frame, one cycle per second. */
export const RUNNING_SPINNER_CYCLE_MS = 1000;
