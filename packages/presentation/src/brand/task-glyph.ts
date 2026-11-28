/**
 * The in-progress task glyph: the original ⣰ ⣼ ⣶ ⣧ ⣆ ⣤ equalizer, drawn with
 * `BRAILLE_CELL` dots. Frames stack vertically one cell height apart and the
 * strip moves up a whole cell per step, so both dotted bars share one clock.
 * Other task states draw the full cell (`BRAILLE_DOTS`) with some dots unlit.
 */
export const TASK_GLYPH_FRAMES = ["⣰", "⣼", "⣶", "⣧", "⣆", "⣤"] as const;

/** Each frame shows for 120ms with discrete steps; one cycle is 720ms. */
export const TASK_GLYPH_FRAME_MS = 120;
