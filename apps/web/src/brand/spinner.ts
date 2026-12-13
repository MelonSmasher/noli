/** Ten braille activity frames, drawn with `BRAILLE_CELL` dots. */
export const SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"] as const;

/** Each frame shows for 80ms with discrete swaps (no tweening); one cycle is 800ms. */
export const SPINNER_FRAME_MS = 80;

/** A running thread's spinner takes 100ms per frame, one cycle per second. */
export const RUNNING_SPINNER_CYCLE_MS = 1000;
