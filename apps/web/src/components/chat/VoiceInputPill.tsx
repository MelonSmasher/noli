import { memo, type ReactNode } from "react";
import { cn } from "~/lib/utils";

import { VoiceLevelLine } from "./VoiceLevelLine";

/**
 * The level line for surfaces fed one level at a time (the read-aloud bar, the microphone test),
 * drawn with the same dots as the dictation row.
 */
export const VoiceWaveform = memo(function VoiceWaveform(props: { level: number }) {
  return (
    <div className="flex h-4 min-w-0 flex-1 items-center">
      <VoiceLevelLine
        level={props.level}
        fadeEdges
        className="h-4 w-full text-(--instrument-lit-ink)"
      />
    </div>
  );
});

/**
 * The voice level capsule's surface, shared by the meter above the composer and the window-wide
 * indicator: an opaque tint of the text color over the background, a hairline edge and a soft
 * shadow, so it reads the same in every theme.
 */
export const VOICE_LEVEL_PILL_SURFACE =
  "bg-[color-mix(in_srgb,var(--foreground)_4.6%,var(--background))] text-foreground shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--foreground)_10%,transparent),0_2px_8px_#0001]";

/**
 * The capsule's level row: bars that taper toward its round ends and fade out just before them,
 * growing in once when it appears. Pair with `fadeEdges="symmetric"` and a width.
 */
export const VOICE_LEVEL_PILL_METER =
  "h-[22px] shrink-0 [mask-image:linear-gradient(90deg,transparent,#000_15%,#000_85%,transparent)] motion-safe:animate-voice-level-in";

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
