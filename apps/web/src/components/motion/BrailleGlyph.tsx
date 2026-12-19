import type * as React from "react";

import "~/brand/motion.css";
import {
  BRAILLE_CELL,
  BRAILLE_DOTS,
  ICON_DOT_RADIUS,
  brailleDots,
} from "@noli/shared/brand/braille";
import { IDLE_PAIR } from "@noli/shared/brand/glyphs";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";

type SvgProps = Omit<React.ComponentPropsWithoutRef<"svg">, "children">;

/**
 * One braille pattern drawn as dots in the text colour, never from a font. `unlit` draws the
 * cell's other dots faintly (decoration only), `halo` adds the static glow for unread or held
 * states, and `held` pulses on the attention clock while on screen.
 */
export function BrailleGlyph({
  pattern,
  dotRadius = ICON_DOT_RADIUS,
  unlit = false,
  halo = false,
  held = false,
  ...props
}: SvgProps & {
  pattern: string;
  dotRadius?: number;
  unlit?: boolean;
  halo?: boolean;
  held?: boolean;
}) {
  const lit = brailleDots(pattern);
  const litDots = new Set(lit.map(({ dot }) => dot));
  return (
    <svg
      viewBox={BRAILLE_CELL.viewBox}
      width={BRAILLE_CELL.width}
      height={BRAILLE_CELL.height}
      fill="currentColor"
      overflow="visible"
      aria-hidden
      ref={held ? observeVisibleAnimation : undefined}
      data-braille-glyph={held ? "held" : ""}
      {...props}
    >
      {unlit
        ? BRAILLE_DOTS.filter(({ dot }) => !litDots.has(dot)).map(({ dot, cx, cy }) => (
            <circle key={`u${dot}`} cx={cx} cy={cy} r={dotRadius} fill="var(--instrument-unlit)" />
          ))
        : null}
      {halo
        ? lit.map(({ dot, cx, cy }) => (
            <circle key={`h${dot}`} cx={cx} cy={cy} r={dotRadius * 1.9} data-braille-halo="" />
          ))
        : null}
      {lit.map(({ dot, cx, cy }) => (
        <circle key={dot} cx={cx} cy={cy} r={dotRadius} />
      ))}
    </svg>
  );
}

/** Idle: the wordmark's two trail dots at rest, the far one smaller and dimmer. */
export function IdlePair({
  dotRadius = ICON_DOT_RADIUS,
  ...props
}: SvgProps & { dotRadius?: number }) {
  return (
    <svg
      viewBox={BRAILLE_CELL.viewBox}
      width={BRAILLE_CELL.width}
      height={BRAILLE_CELL.height}
      fill="currentColor"
      aria-hidden
      data-idle-pair=""
      {...props}
    >
      {IDLE_PAIR.map(({ dot, opacity, scale }) => {
        const { cx, cy } = BRAILLE_DOTS.find((entry) => entry.dot === dot)!;
        return <circle key={dot} cx={cx} cy={cy} r={dotRadius * scale} opacity={opacity} />;
      })}
    </svg>
  );
}
