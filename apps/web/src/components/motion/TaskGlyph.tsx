import type { OrchestrationV2PlanStep } from "@noli/contracts";

import "~/brand/motion.css";
import { BRAILLE_CELL, BRAILLE_DOTS, brailleDots } from "@noli/shared/brand/braille";
import { TASK_GLYPH_FRAMES } from "@noli/shared/brand/taskGlyph";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";

/** A running step is the equalizer; pending and completed steps draw the full cell. */
export function TaskGlyph({ status }: { status: OrchestrationV2PlanStep["status"] }) {
  if (status !== "running") {
    return (
      <svg
        viewBox={BRAILLE_CELL.viewBox}
        width={BRAILLE_CELL.width}
        height={BRAILLE_CELL.height}
        fill="currentColor"
        aria-hidden
      >
        {BRAILLE_DOTS.map((dot) => (
          <circle key={dot.dot} cx={dot.cx} cy={dot.cy} r={dot.r} />
        ))}
      </svg>
    );
  }
  return (
    <svg
      ref={observeVisibleAnimation}
      viewBox={BRAILLE_CELL.viewBox}
      width={BRAILLE_CELL.width}
      height={BRAILLE_CELL.height}
      fill="currentColor"
      data-task-glyph="running"
      aria-hidden
    >
      <g data-task-glyph-frames>
        {TASK_GLYPH_FRAMES.map((pattern, frame) => (
          <g key={pattern} transform={`translate(0 ${frame * BRAILLE_CELL.height})`}>
            {brailleDots(pattern).map((dot) => (
              <circle key={dot.dot} cx={dot.cx} cy={dot.cy} r={dot.r} />
            ))}
          </g>
        ))}
      </g>
    </svg>
  );
}
