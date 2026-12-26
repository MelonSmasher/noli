import type { LitDot } from "./braille.ts";

/**
 * Noli's status vocabulary, drawn with `BRAILLE_CELL` dots. Every shape is distinct and none
 * repeats a tool letter, so a glance tells the states apart before the colour does.
 */
export const STATUS_GLYPHS = {
  /** Held for an approval: the middle four, pulsing on the attention clock. */
  approval: "⠶",
  /** Asking a question: braille "?". */
  input: "⠦",
  /** A request from a guest: braille "u". */
  request: "⠥",
  /** Failed: braille "x". */
  failed: "⠭",
  /** Paused at a usage limit: a full left bar. */
  limited: "⡇",
  /** Done: the full cell. */
  done: "⣿",
  /** Woken by a schedule: braille "z", lit. */
  woke: "⠵",
  /** Snoozed: braille "z", dim. */
  snoozed: "⠵",
  /** A plan ready to review: braille "p". */
  plan: "⠏",
  /** Offline or reconnecting: the idle pair knocked apart. */
  offline: "⠡",
} as const;

export type StatusGlyphName = keyof typeof STATUS_GLYPHS;

/** Tool letters for the commonest timeline tool kinds, in braille. Thinking keeps the effort meter. */
export const TOOL_GLYPHS = {
  read: "⠗",
  edit: "⠑",
  search: "⠎",
  command: "⠉",
} as const;

/**
 * At rest, the wordmark's two trail dots: dots 2 and 5 across the cell, the far (left) one smaller
 * and dimmer, as on the mark.
 */
export const IDLE_PAIR: readonly (LitDot & { readonly scale: number })[] = [
  { dot: 2, opacity: 0.5, scale: 0.78 },
  { dot: 5, opacity: 1, scale: 1 },
];

/**
 * The attention clock (0.1.x's): held glyphs move for the first 2.8s of every 7.8s, then rest, so
 * a sidebar full of waiting threads is not a wall of motion.
 */
export const ATTENTION_CYCLE_MS = 7800;
export const ATTENTION_MOTION_MS = 2800;

/** The streaming cursor (⠇, as 0.1.x drew it) blinks once a second. */
export const STREAM_CURSOR = { pattern: "⠇", blinkMs: 1000 } as const;

/** A live tool row scans a lit band along a dotted rule: 30 steps over 2.2s. */
export const LIVE_TOOL_SCAN = { durationMs: 2200, steps: 30 } as const;
