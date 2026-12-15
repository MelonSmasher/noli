import { memo, useEffect, useRef, type ReactNode } from "react";
import { useMediaQuery } from "~/hooks/useMediaQuery";
import { cn } from "~/lib/utils";

const WAVEFORM_COLUMNS = 24;
const WAVEFORM_COLUMN_IDS = Array.from({ length: WAVEFORM_COLUMNS }, (_, index) => index);
// Five dot rows on the braille pitch: a lit run grows out from the middle row, which alone is the
// quiet line. 16px tall, so each column is 4px wide and 24 columns span the old 96px of bars.
const WAVEFORM_ROWS = [-2, -1, 0, 1, 2] as const;
const WAVEFORM_PITCH_Y = 3.2;
const WAVEFORM_PITCH_X = 4;
const WAVEFORM_DOT_RADIUS = 1.2;
const WAVEFORM_HEIGHT = 16;
const WAVEFORM_WIDTH = WAVEFORM_COLUMNS * WAVEFORM_PITCH_X;

/** 0 is silence (the dotted line), 3 lights the whole column. */
export function waveformStep(level: number): 0 | 1 | 2 | 3 {
  if (!(level > 0.05)) return 0;
  if (level < 0.35) return 1;
  return level < 0.7 ? 2 : 3;
}

export const VoiceWaveform = memo(function VoiceWaveform(props: { level: number }) {
  const prefersReducedMotion = useMediaQuery("(prefers-reduced-motion: reduce)");
  const columnsRef = useRef<Array<SVGGElement | null>>([]);
  const stepsRef = useRef(Array<number>(WAVEFORM_COLUMNS).fill(0));
  const svgRef = useRef<SVGSVGElement | null>(null);

  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- lights waveform dots as microphone levels arrive, without a render per level
  useEffect(() => {
    if (prefersReducedMotion) {
      // A still frame: nothing scrolls; the line brightens with the level, as upstream's did.
      columnsRef.current.forEach((column) => column?.setAttribute("data-level", "1"));
      svgRef.current?.style.setProperty("opacity", String(0.3 + props.level * 0.55));
      return;
    }
    svgRef.current?.style.removeProperty("opacity");
    const steps = stepsRef.current;
    steps.copyWithin(0, 1);
    steps[steps.length - 1] = waveformStep(props.level);
    columnsRef.current.forEach((column, index) => {
      column?.setAttribute("data-level", String(steps[index] ?? 0));
    });
  }, [prefersReducedMotion, props.level]);

  return (
    <div
      aria-hidden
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
                cx={index * WAVEFORM_PITCH_X + WAVEFORM_PITCH_X / 2}
                cy={WAVEFORM_HEIGHT / 2 + row * WAVEFORM_PITCH_Y}
                r={WAVEFORM_DOT_RADIUS}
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
