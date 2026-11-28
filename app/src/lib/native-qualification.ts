// Vite removes every call site from ordinary builds. This module exports no
// controller and records no transcript text; the native opt-in controller owns it.
declare global {
  interface Window {
    __noliQualification?: { markdown: Record<string, number>; highlights: number; highlightMs: number };
  }
}
export function qualificationMarkdown(source: string): void {
  const state = window.__noliQualification;
  if (!state) return;
  let hash = 2166136261;
  for (let i = 0; i < source.length; i++) hash = Math.imul(hash ^ source.charCodeAt(i), 16777619);
  const key = `${source.length}:${hash >>> 0}`;
  state.markdown[key] = (state.markdown[key] ?? 0) + 1;
}
