/** OMP's ten braille activity frames, drawn with `BRAILLE_CELL` dots. */
export const SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"] as const;

/** Each frame shows for 80ms with discrete swaps (no tweening); one cycle is 800ms. */
export const SPINNER_FRAME_MS = 80;
