import { useEffect, useRef } from "react";

import { VOICE_DOT_PITCH_X, VOICE_DOT_PITCH_Y, VOICE_DOT_RADIUS } from "~/brand/meter";
import { useMediaQuery } from "~/hooks/useMediaQuery";
import { cn } from "~/lib/utils";

const LEVEL_GAIN = 2.5;
const LEVEL_CURVE = 0.75;
// Below this lifted level a column is silence: only its middle dot shows, dimmed.
const SILENCE = 0.04;
const QUIET_ALPHA = 0.32;
// Fractions of the row over which dots fade in from the oldest end and out at the newest.
const OLD_EDGE_FADE = 0.28;
const NEW_EDGE_FADE = 0.06;

/**
 * One row of braille dot columns that scrolls the microphone level across its full width, in the
 * text color it inherits. Each level lights a run of dots out from the middle row; silence leaves
 * the middle row alone, a quiet dotted line. It draws `history` (newest last) when `revision` changes, never on a
 * timer; the history lives with the recording, so a remounted row shows the same dots.
 */
export function VoiceLevelLine(props: {
  /** Changes whenever `history`, which is mutated in place, gains a level. */
  revision: number;
  history: Float32Array;
  /** Dots dissolve toward both ends, the older end more slowly, so a full-width row has no hard edge. */
  fadeEdges?: boolean;
  className?: string;
}) {
  const { revision, history, fadeEdges = false } = props;
  const prefersReducedMotion = useMediaQuery("(prefers-reduced-motion: reduce)");
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- draws each microphone level on the canvas as it arrives
  useEffect(() => {
    const canvas = canvasRef.current;
    const context = canvas?.getContext("2d");
    // A pop-out window has its own pixel ratio and styles.
    const view = canvas?.ownerDocument.defaultView;
    // Reading the revision is what ties this draw to each new level.
    if (!canvas || !context || !view || revision < 0) return;
    const width = canvas.clientWidth;
    const height = canvas.clientHeight;
    const scale = view.devicePixelRatio || 1;
    if (
      canvas.width !== Math.round(width * scale) ||
      canvas.height !== Math.round(height * scale)
    ) {
      canvas.width = Math.round(width * scale);
      canvas.height = Math.round(height * scale);
    }
    // Drawn in device pixels on a whole-pixel grid, so every dot is the same crisp size at any
    // pixel ratio instead of blurring into a band at 1x.
    context.setTransform(1, 0, 0, 1, 0, 0);
    context.clearRect(0, 0, canvas.width, canvas.height);
    context.fillStyle = view.getComputedStyle(canvas).color;
    const pitchX = Math.max(2, Math.round(VOICE_DOT_PITCH_X * scale));
    const pitchY = Math.max(2, Math.round(VOICE_DOT_PITCH_Y * scale));
    // At fractional ratios both round alike, so the dot stays a pixel smaller than its pitch.
    const dot = Math.max(
      1,
      Math.min(Math.round(VOICE_DOT_RADIUS * 2 * scale), pitchX - 1, pitchY - 1),
    );
    const columns = Math.max(1, Math.floor(canvas.width / pitchX));
    const middle = Math.floor((canvas.height - dot) / 2);
    const halfRows = Math.max(1, Math.floor(middle / pitchY));
    // Ordinary speech sits low on the meter's scale, so the gain and curve lift it to fill the row.
    const lift = (level: number) => Math.min(1, Math.max(0, level) * LEVEL_GAIN) ** LEVEL_CURVE;
    const current = lift(history[history.length - 1] ?? 0);
    for (let column = 0; column < columns; column++) {
      // Reduced motion holds a still dotted line and lets only its brightness follow the voice.
      const level = prefersReducedMotion
        ? 0
        : lift(history[history.length - columns + column] ?? 0);
      const position = columns > 1 ? column / (columns - 1) : 1;
      const edge = fadeEdges
        ? Math.min(1, position / OLD_EDGE_FADE, (1 - position) / NEW_EDGE_FADE)
        : 1;
      const reach = level < SILENCE ? 0 : Math.max(1, Math.round(level * halfRows));
      context.globalAlpha =
        (prefersReducedMotion ? 0.3 + current * 0.6 : reach === 0 ? QUIET_ALPHA : 1) * edge;
      const x = column * pitchX + Math.floor((pitchX - dot) / 2);
      context.beginPath();
      for (let row = -reach; row <= reach; row++) {
        const y = middle + row * pitchY;
        // Three device pixels and up are round; smaller ones are already dots as squares.
        if (dot > 2) {
          context.moveTo(x + dot, y + dot / 2);
          context.arc(x + dot / 2, y + dot / 2, dot / 2, 0, Math.PI * 2);
        } else context.rect(x, y, dot, dot);
      }
      context.fill();
    }
  }, [prefersReducedMotion, history, revision, fadeEdges]);

  return <canvas ref={canvasRef} aria-hidden className={cn("block min-w-0", props.className)} />;
}
