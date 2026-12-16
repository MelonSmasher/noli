import { createLucideIcon } from "lucide-react";

// Noli's sub-agent ghost, drawn on a 16×16 grid with a 1.3 stroke; scaled ×1.5 onto
// lucide's 24×24 grid so the default stroke (2) keeps its weight and callers can pass `strokeWidth`.
export const GhostIcon = createLucideIcon("ghost", [
  [
    "path",
    {
      d: "M4.5 20.25V10.5a7.5 7.5 0 0 1 15 0v9.75l-3-2.25-2.25 2.25L12 18l-2.25 2.25L7.5 18z",
      key: "body",
    },
  ],
  [
    "circle",
    { cx: "9", cy: "10.5", r: "1.05", fill: "currentColor", stroke: "none", key: "left-eye" },
  ],
  [
    "circle",
    { cx: "15", cy: "10.5", r: "1.05", fill: "currentColor", stroke: "none", key: "right-eye" },
  ],
]);
