import { memo, type ReactNode } from "react";
import { cn } from "~/lib/utils";

import { VoiceLevelLine } from "./VoiceLevelLine";

/**
 * The level line for surfaces fed one level at a time (the read-aloud bar, the microphone test),
 * drawn with the same dots as the dictation row.
 */
export const VoiceWaveform = memo(function VoiceWaveform(props: { level: number }) {
  return (
    // Time runs left to right in every language, so the newest column stays in view.
    <div dir="ltr" className="flex h-4 min-w-0 flex-1 items-center">
      <VoiceLevelLine
        level={props.level}
        fadeEdges
        className="h-4 w-full text-(--instrument-lit-ink)"
      />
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
