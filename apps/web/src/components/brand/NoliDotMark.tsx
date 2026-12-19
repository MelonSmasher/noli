import type { SVGProps } from "react";

import { DOT_MARK } from "@noli/shared/brand/dotMark";

/** Noli's mark as a dot matrix: the body in the text colour, the trail dots lit. */
export function NoliDotMark(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox={DOT_MARK.viewBox} aria-hidden {...props}>
      <path fill="var(--instrument-lit)" fillOpacity={0.55} d={DOT_MARK.far} />
      <path fill="var(--instrument-lit)" d={DOT_MARK.near} />
      <path fill="currentColor" d={DOT_MARK.body} />
    </svg>
  );
}
