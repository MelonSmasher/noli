/**
 * Noli's sub-agent ghost on a 24×24 grid: its 16×16 drawing scaled ×1.5. Web and the mobile app
 * stroke the body at 2 with round caps and joins (lucide's style) and fill the eyes.
 * @public
 */
export const GHOST_SIZE = 24;
export const GHOST_BODY_PATH =
  "M4.5 20.25V10.5a7.5 7.5 0 0 1 15 0v9.75l-3-2.25-2.25 2.25L12 18l-2.25 2.25L7.5 18z";
export const GHOST_EYES = [
  { cx: 9, cy: 10.5, r: 1.05 },
  { cx: 15, cy: 10.5, r: 1.05 },
] as const;

/** The running-subagents ghost bobs down and up once per cycle, eased at both ends. */
export const GHOST_BOB_CYCLE_MS = 4000;

/** How far it moves above and below rest, in percent of its own height: 2px on Noli's 18px ghost. */
export const GHOST_BOB_TRAVEL_PERCENT = 11;
