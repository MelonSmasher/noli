import { CYCLE_MS, MOTIONS, startAnimationClock, type Motion } from "@melonsmasher/noli-presentation/motion";

function motionName(animation: Animation): Motion | null {
  const name = (animation as CSSAnimation).animationName;
  // Svelte prefixes scoped keyframes with its style hash.
  for (const motion of MOTIONS) {
    if (name === motion || (name?.endsWith(motion) && name[name.length - motion.length - 1] === "-")) return motion;
  }
  return null;
}

/** Whether the clock may drive `animation`: an infinite, forward, unstepped `CYCLE_MS` loop of a `Motion`. */
export function clockEligible(animation: Animation): boolean {
  const effect = animation.effect as KeyframeEffect | null;
  if (!motionName(animation) || !effect?.getKeyframes || animation.playbackRate <= 0) return false;
  const timing = effect.getTiming();
  if (timing.iterations !== Infinity || timing.duration !== CYCLE_MS || timing.direction !== "normal" || timing.iterationStart !== 0) return false;
  if (String(timing.easing).startsWith("step")) return false;
  return !effect.getKeyframes().some(frame => String(frame.easing).startsWith("step"));
}

/** Drive just the intended effects: the marked attention and status glows.
 * An intersection observer freezes offscreen motion. Hidden documents and reduced
 * motion freeze all owned effects and have no timer; re-entry preserves phase.
 * (The live work log's shimmer pauses itself; see live-motion.ts.)
 *
 * Discovery reads the document's running animations once per frame with DOM
 * changes, never every timeline row: a long conversation mounts hundreds of
 * activity rows, nearly all of them still, and typing or a live event must not
 * query each of them (#326). */
export function startDocumentAnimationClock(): () => void {
  // Owners of the effects being driven, and whether each intersects the viewport.
  const owned = new Map<Element, boolean>();
  const owners = new WeakMap<Animation, Element>();
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
  let changed = () => {};
  let frame = 0;
  const visibleNow = (element: Element) => {
    if (!element.isConnected || !element.getClientRects().length || getComputedStyle(element).visibility === "hidden") return false;
    const rect = element.getBoundingClientRect();
    return rect.bottom > 0 && rect.right > 0 && rect.top < window.innerHeight && rect.left < window.innerWidth;
  };
  const intersection = new IntersectionObserver(entries => {
    for (const entry of entries) {
      if (owned.has(entry.target)) owned.set(entry.target, entry.isIntersecting && entry.intersectionRect.width > 0 && entry.intersectionRect.height > 0);
    }
    changed();
  });
  // Any number of mutations in a frame cost one discovery, in that frame.
  const mutations = new MutationObserver(() => {
    if (!frame) frame = window.requestAnimationFrame(() => { frame = 0; changed(); });
  });
  return startAnimationClock({
    getAnimations: () => {
      const animations: Animation[] = [];
      const present = new Set<Element>();
      for (const animation of document.getAnimations()) {
        const effect = animation.effect as KeyframeEffect | null;
        const element = effect?.target;
        if (!(element instanceof Element)) continue;
        const motion = motionName(animation);
        if (motion === "attention-glow" ? element.getAttribute("data-animation-cadence") === "attention" :
          motion === "status-glow" && element.getAttribute("data-animation-cadence") === "status") {
          if (!clockEligible(animation)) continue;
          owners.set(animation, element);
          present.add(element);
          animations.push(animation);
        }
      }
      for (const element of owned.keys()) if (!present.has(element)) {
        intersection.unobserve(element);
        owned.delete(element);
      }
      for (const element of present) if (!owned.has(element)) {
        owned.set(element, visibleNow(element));
        intersection.observe(element);
      }
      return animations;
    },
    delay: animation => (animation.effect as KeyframeEffect).getTiming().delay ?? 0,
    isVisible: animation => {
      const element = owners.get(animation);
      return !!element && !!owned.get(element) && visibleNow(element);
    },
    isEnabled: () => !document.hidden && !reducedMotion.matches,
    subscribe: listener => {
      changed = listener;
      mutations.observe(document.documentElement, { subtree: true, childList: true, attributes: true, attributeFilter: ["class", "style", "hidden", "data-animation-cadence"] });
      const events = ["animationstart", "animationend", "animationcancel", "visibilitychange"];
      for (const event of events) document.addEventListener(event, listener, true);
      reducedMotion.addEventListener("change", listener);
      return () => {
        changed = () => {};
        window.cancelAnimationFrame(frame);
        frame = 0;
        mutations.disconnect();
        intersection.disconnect();
        for (const event of events) document.removeEventListener(event, listener, true);
        reducedMotion.removeEventListener("change", listener);
        owned.clear();
      };
    },
    now: () => performance.now(),
    setTimeout: (run, ms) => window.setTimeout(run, ms),
    clearTimeout: id => window.clearTimeout(id as number),
  });
}
