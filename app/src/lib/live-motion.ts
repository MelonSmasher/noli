import type { SurfaceVisibility } from "./surface";

/**
 * Pauses a `.shimmer` label while it is off screen or its conversation is hidden
 * (T3 `observeVisibleAnimation`), by setting `data-offscreen`. One observer per
 * live label; the timeline shows at most a few at once (noli#338).
 */
export function liveMotion(node: HTMLElement, visible: SurfaceVisibility) {
  let inView = true;
  let shown = visible;
  const apply = () => node.toggleAttribute("data-offscreen", !inView || !shown());
  const observer = new IntersectionObserver(entries => {
    for (const entry of entries) inView = entry.isIntersecting;
    apply();
  });
  observer.observe(node);
  apply();
  return {
    update(next: SurfaceVisibility) { shown = next; apply(); },
    destroy() { observer.disconnect(); },
  };
}
