import { memo, useEffect, useRef, type ReactNode } from "react";
import { VOICE_DOT_PITCH_X, VOICE_DOT_PITCH_Y, VOICE_DOT_RADIUS } from "~/brand/meter";
import { useMediaQuery } from "~/hooks/useMediaQuery";
import { cn } from "~/lib/utils";

const WAVEFORM_HEIGHT = 16;
const WAVEFORM_HALF_ROWS = Math.floor((WAVEFORM_HEIGHT / 2 - VOICE_DOT_RADIUS) / VOICE_DOT_PITCH_Y);
const WAVEFORM_ROWS = Array.from(
  { length: WAVEFORM_HALF_ROWS * 2 + 1 },
  (_, index) => index - WAVEFORM_HALF_ROWS,
);
// As many columns as fill the 96px footprint of upstream's bars.
const WAVEFORM_COLUMNS = Math.floor(96 / VOICE_DOT_PITCH_X);
const WAVEFORM_COLUMN_IDS = Array.from({ length: WAVEFORM_COLUMNS }, (_, index) => index);
const WAVEFORM_WIDTH = WAVEFORM_COLUMNS * VOICE_DOT_PITCH_X;

/** 0 is silence (the dotted line); each step lights one more row above and below the middle. */
export function waveformStep(level: number): number {
  if (!(level > 0.04)) return 0;
  return Math.min(WAVEFORM_HALF_ROWS + 1, 1 + Math.floor(level * (WAVEFORM_HALF_ROWS + 1)));
}

export const VoiceWaveform = memo(function VoiceWaveform(props: { level: number }) {
  const prefersReducedMotion = useMediaQuery("(prefers-reduced-motion: reduce)");
  const columnsRef = useRef<Array<SVGGElement | null>>([]);
  const stepsRef = useRef(Array<number>(WAVEFORM_COLUMNS).fill(0));
  // What each column shows now, so a level only touches the columns that change.
  const drawnRef = useRef(Array<number>(WAVEFORM_COLUMNS).fill(0));
  const svgRef = useRef<SVGSVGElement | null>(null);

  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- lights waveform dots as microphone levels arrive, without a render per level
  useEffect(() => {
    const steps = stepsRef.current;
    if (prefersReducedMotion) {
      // A still frame: nothing scrolls; the line brightens with the level, as upstream's did.
      steps.fill(1);
      svgRef.current?.style.setProperty("opacity", String(0.3 + props.level * 0.55));
    } else {
      svgRef.current?.style.removeProperty("opacity");
      steps.copyWithin(0, 1);
      steps[steps.length - 1] = waveformStep(props.level);
    }
    const drawn = drawnRef.current;
    columnsRef.current.forEach((column, index) => {
      const step = steps[index] ?? 0;
      if (!column || drawn[index] === step) return;
      drawn[index] = step;
      column.setAttribute("data-level", String(step));
    });
  }, [prefersReducedMotion, props.level]);

  return (
    <div
      aria-hidden
      // Time runs left to right in every language, so the newest column stays in view.
      dir="ltr"
      data-voice-wave-frame=""
      className="flex h-4 min-w-0 flex-1 items-center justify-end overflow-hidden"
    >
      <svg
        ref={svgRef}
        data-voice-wave=""
        width={WAVEFORM_WIDTH}
        height={WAVEFORM_HEIGHT}
        viewBox={`0 0 ${WAVEFORM_WIDTH} ${WAVEFORM_HEIGHT}`}
        className="shrink-0"
      >
        {WAVEFORM_COLUMN_IDS.map((index) => (
          <g
            key={index}
            data-level="0"
            ref={(column) => {
              columnsRef.current[index] = column;
            }}
          >
            {WAVEFORM_ROWS.map((row) => (
              <circle
                key={row}
                data-d={Math.abs(row)}
                cx={index * VOICE_DOT_PITCH_X + VOICE_DOT_PITCH_X / 2}
                cy={WAVEFORM_HEIGHT / 2 + row * VOICE_DOT_PITCH_Y}
                r={VOICE_DOT_RADIUS}
              />
            ))}
          </g>
        ))}
      </svg>
    </div>
  );
});

/**
 * The capsule every dictation state renders in. Its height matches the composer's send button
 * or the `xs` buttons in text-field action rows.
 */
export function VoiceInputPill({
  children,
  tone = "default",
  size = "default",
}: {
  children: ReactNode;
  tone?: "default" | "error";
  size?: "default" | "compact" | undefined;
}) {
  return (
    <div
      data-slot="voice-input-pill"
      className={cn(
        "flex min-w-0 items-center gap-1.5 rounded-full p-0.5 ring-1 ring-inset",
        size === "compact"
          ? // Phones give the capsule its own row so the field's buttons stay together below it.
            "h-7 max-sm:order-first max-sm:basis-full sm:h-6"
          : "h-9 max-w-fit grow-[1.5] basis-0 sm:h-8",
        tone === "error"
          ? "bg-destructive/6 text-destructive ring-destructive/24"
          : "bg-muted/48 ring-border",
      )}
    >
      {children}
    </div>
  );
}
