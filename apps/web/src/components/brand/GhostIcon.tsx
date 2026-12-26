import { GHOST_BODY_PATH, GHOST_EYES } from "@noli/shared/brand/ghost";
import { createLucideIcon, type IconNode } from "lucide-react";

// Noli's sub-agent ghost (`@noli/shared/brand/ghost`) on lucide's 24×24 grid, so the default
// stroke (2) keeps its weight and callers can pass `strokeWidth`.
export const GhostIcon = createLucideIcon("ghost", [
  ["path", { d: GHOST_BODY_PATH, key: "body" }],
  ...GHOST_EYES.map((eye, index): IconNode[number] => [
    "circle",
    {
      cx: String(eye.cx),
      cy: String(eye.cy),
      r: String(eye.r),
      fill: "currentColor",
      stroke: "none",
      key: index === 0 ? "left-eye" : "right-eye",
    },
  ]),
]);
