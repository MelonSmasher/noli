import { createLucideIcon } from "lucide-react";

// Noli's waiting clock: its 16×16 clock (1.3 stroke) with a dashed ring, scaled ×1.5 onto
// lucide's 24×24 grid like GhostIcon, so the dashes stay 2 units apart at Noli's size.
export const WaitingIcon = createLucideIcon("waiting", [
  ["circle", { cx: "12", cy: "12", r: "8.625", strokeDasharray: "3 3", key: "ring" }],
  ["path", { d: "M12 6.75V12l3.75 2.25", key: "hand" }],
]);
