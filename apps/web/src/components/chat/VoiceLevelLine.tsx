import { useEffect, useRef } from "react";

import { VOICE_DOT_PITCH_X, VOICE_DOT_PITCH_Y, VOICE_DOT_RADIUS } from "@noli/shared/brand/meter";
import { useMediaQuery } from "~/hooks/useMediaQuery";
import { observeResize } from "~/lib/observeResize";
import { cn } from "~/lib/utils";

const LEVEL_GAIN = 2.5;
const LEVEL_CURVE = 0.75;
// Below this lifted level a column is silence: only its middle dot shows, dimmed.
const SILENCE = 0.04;
const QUIET_ALPHA = 0.32;
// Fractions of the row over which dots fade in from the oldest end and out at the newest.
const OLD_EDGE_FADE = 0.28;
const NEW_EDGE_FADE = 0.06;

interface DrawInput {
  readonly history: Float32Array;
  readonly fadeEdges: boolean | "symmetric";
  readonly still: boolean;
  /** Dictation's history gets upstream's gain and curve; a fed level is drawn as given. */
  readonly boost: boolean;
}

/**
 * Draws on whole device pixels: the backing store matches the canvas's device-pixel box, so the
 * browser never resamples it, and the dot stays a pixel under its pitch, so gaps survive any
 * pixel ratio. Dots of three device pixels and up are round; smaller ones are squares, which
 * read as dots at that size.
 */
function drawLevels(canvas: HTMLCanvasElement, scale: number, input: DrawInput) {
  const context = canvas.getContext("2d");
  if (!context || canvas.width === 0 || canvas.height === 0) return;
  const view = canvas.ownerDocument.defaultView;
  context.setTransform(1, 0, 0, 1, 0, 0);
  context.clearRect(0, 0, canvas.width, canvas.height);
  context.fillStyle = view?.getComputedStyle(canvas).color ?? "currentColor";
  // Whole-pixel pitches both ways, so columns and rows sit evenly at every pixel ratio.
  const pitchX = Math.max(2, Math.round(VOICE_DOT_PITCH_X * scale));
  const pitchY = Math.max(2, Math.round(VOICE_DOT_PITCH_Y * scale));
  const dot = Math.max(
    1,
    Math.min(Math.round(VOICE_DOT_RADIUS * 2 * scale), pitchX - 1, pitchY - 1),
  );
  const columns = Math.max(1, Math.floor(canvas.width / pitchX));
  const middle = Math.floor((canvas.height - dot) / 2);
  const halfRows = Math.max(1, Math.floor(middle / pitchY));
  const { history, fadeEdges, still, boost } = input;
  // Ordinary dictation sits low on the meter's scale, so the gain and curve lift it to fill the
  // row; level-fed callers scale their own level already.
  const lift = (level: number) =>
    boost
      ? Math.min(1, Math.max(0, level) * LEVEL_GAIN) ** LEVEL_CURVE
      : Math.min(1, Math.max(0, level));
  const current = lift(history[history.length - 1] ?? 0);
  for (let column = 0; column < columns; column++) {
    // Reduced motion holds a still dotted line and lets only its brightness follow the voice.
    const level = still ? 0 : lift(history[history.length - columns + column] ?? 0);
    const position = columns > 1 ? column / (columns - 1) : 1;
    const symmetric = fadeEdges === "symmetric";
    const edge =
      fadeEdges === true
        ? Math.min(1, position / OLD_EDGE_FADE, (1 - position) / NEW_EDGE_FADE)
        : 1;
    // 0 at either end, 1 at the center: the columns shorten toward the capsule's rounded ends.
    const center = Math.max(0, 1 - Math.abs(2 * position - 1));
    const taper = symmetric ? 0.33 + 0.67 * Math.sqrt(center) : 1;
    const reach = level < SILENCE ? 0 : Math.max(1, Math.round(level * taper * halfRows));
    context.globalAlpha = (still ? 0.3 + current * 0.6 : reach === 0 ? QUIET_ALPHA : 1) * edge;
    const x = column * pitchX + Math.floor((pitchX - dot) / 2);
    context.beginPath();
    for (let row = -reach; row <= reach; row++) {
      const y = middle + row * pitchY;
      if (dot > 2) {
        context.moveTo(x + dot, y + dot / 2);
        context.arc(x + dot / 2, y + dot / 2, dot / 2, 0, Math.PI * 2);
      } else context.rect(x, y, dot, dot);
    }
    context.fill();
  }
}

// Enough samples for a row about 1100px wide at the narrowest pitch; level-fed rows are 96px.
const OWN_HISTORY = 512;

/**
 * Braille dot columns that scroll the microphone level across the row, in the inherited text
 * color; silence leaves only a dim middle row. It draws `history` (newest last) when it mounts,
 * each time `subscribe` notifies and when the row resizes, outside React and never on a timer.
 * Fed a `level` at a time, it keeps its own history.
 */
export function VoiceLevelLine(
  props: (
    | {
        /** Notifies whenever `history`, which is mutated in place, gains a level. Absent, the dots hold still. */
        subscribe?: ((listener: () => void) => () => void) | undefined;
        history: Float32Array;
      }
    | { level: number }
  ) & {
    /**
     * Dots dissolve toward both ends, the older end more slowly, so a full-width row has no hard
     * edge. `symmetric` instead shortens the columns toward both ends, as a capsule does.
     */
    fadeEdges?: boolean | "symmetric";
    className?: string;
  },
) {
  const fadeEdges = props.fadeEdges ?? false;
  const level = "level" in props ? props.level : null;
  const subscribe = "history" in props ? props.subscribe : undefined;
  const history = "history" in props ? props.history : null;
  const still = useMediaQuery("(prefers-reduced-motion: reduce)");
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const ownHistoryRef = useRef<Float32Array | null>(null);
  const inputRef = useRef<DrawInput | null>(null);
  // The pixel ratio the backing store was last sized for.
  const sizedScaleRef = useRef(0);

  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- appends each fed level to this row's own history, once per level
  useEffect(() => {
    if (level === null) return;
    const own = ownHistoryRef.current ?? new Float32Array(OWN_HISTORY);
    ownHistoryRef.current = own;
    own.copyWithin(0, 1);
    own[own.length - 1] = level;
  }, [level]);

  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- draws each microphone level on the canvas as it arrives, without a React render
  useEffect(() => {
    const canvas = canvasRef.current;
    const drawn = history ?? ownHistoryRef.current;
    if (!canvas || !drawn) return;
    const draw = () => {
      // A fed level is already scaled for this meter; dictation history gets the boost.
      inputRef.current = { history: drawn, fadeEdges, still, boost: level === null };
      // A pop-out window has its own pixel ratio, and zoom or a move to another screen changes it
      // without resizing the element: only then, refit from the fractional box before drawing.
      const scale = canvas.ownerDocument.defaultView?.devicePixelRatio || 1;
      if (sizedScaleRef.current !== scale) {
        const box = canvas.getBoundingClientRect();
        canvas.width = Math.round(box.width * scale);
        canvas.height = Math.round(box.height * scale);
        sizedScaleRef.current = scale;
      }
      drawLevels(canvas, scale, inputRef.current);
    };
    draw();
    return subscribe?.(draw);
  }, [still, history, subscribe, level, fadeEdges]);

  // The backing store follows the device-pixel box, so a held frame stays sharp through a resize.
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- sizes the canvas backing store to the element's device pixels
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    return observeResize(canvas, (entries) => {
      const entry = entries.at(-1);
      if (!entry) return;
      const scale = canvas.ownerDocument.defaultView?.devicePixelRatio || 1;
      const cssWidth = entry.contentRect.width * scale;
      const cssHeight = entry.contentRect.height * scale;
      // The device-pixel box differs from the scaled CSS box by under a pixel of snapping; trust it
      // only then (emulated pixel ratios report the CSS size there).
      const box = entry.devicePixelContentBoxSize?.[0];
      const snapped =
        box && Math.abs(box.inlineSize - cssWidth) < 1 && Math.abs(box.blockSize - cssHeight) < 1;
      const width = snapped ? box.inlineSize : Math.round(cssWidth);
      const height = snapped ? box.blockSize : Math.round(cssHeight);
      sizedScaleRef.current = scale;
      if (canvas.width === width && canvas.height === height) return;
      canvas.width = width;
      canvas.height = height;
      if (inputRef.current) drawLevels(canvas, scale, inputRef.current);
    });
  }, []);

  return <canvas ref={canvasRef} aria-hidden className={cn("block min-w-0", props.className)} />;
}
