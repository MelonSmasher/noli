import { WandIcon, ZapIcon } from "lucide-react";

import type { EffortRank } from "@noli/shared/brand/effort";
import { EffortMeter } from "../motion/EffortMeter";
import type { ComposerControlSize } from "./ComposerControl";

const GLYPH_SIZE_SM = 16;
const GLYPH_SIZE_XS = 14;

/** The effort meter at the current level's rank. */
export function EffortGlyph(props: { rank: EffortRank; size?: ComposerControlSize }) {
  return (
    <EffortMeter
      rank={props.rank}
      size={props.size === "xs" ? GLYPH_SIZE_XS : GLYPH_SIZE_SM}
      // The control mutes SVGs without a text colour; the meter follows its label on hover.
      className="text-current"
      // Opts out of the control's negative icon margins, so the row's gaps stay true.
      data-composer-control-icon
    />
  );
}

/** Auto effort's wand, in the same box as the meter. */
export function AutoEffortGlyph(props: { size?: ComposerControlSize }) {
  const size = props.size === "xs" ? GLYPH_SIZE_XS : GLYPH_SIZE_SM;
  return (
    <WandIcon
      aria-hidden="true"
      // Inline size: the composer control CSS resizes unsized SVGs.
      style={{ width: size, height: size }}
      className="shrink-0"
      data-composer-effort-glyph
      data-composer-control-icon
    />
  );
}

/** One bolt for Fast. Ultrafast adds an outlined echo behind it, cut away by the surface color. */
export function FastBolt(props: { ultra: boolean }) {
  if (!props.ultra) {
    return (
      <ZapIcon aria-hidden="true" data-composer-control-icon className="size-3 fill-current" />
    );
  }
  return (
    <span aria-hidden="true" className="relative h-3 w-3.75 shrink-0">
      <ZapIcon className="absolute top-0 left-0.75 size-3" />
      <ZapIcon
        strokeWidth={4}
        className="absolute top-0 left-0 size-3 fill-current stroke-(--chat-composer-glass-surface) [paint-order:stroke]"
      />
    </span>
  );
}
