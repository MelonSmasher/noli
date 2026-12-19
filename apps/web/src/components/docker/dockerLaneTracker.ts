import type { DockerLaneId } from "@noli/contracts";

/** Lanes on screen settle this long after scrolling stops before stats follow them. */
export const DOCKER_VISIBLE_LANES_DEBOUNCE_MS = 300;

export interface DockerLaneTracker {
  /** A ref for the element that shows `laneId`; the same function for the same lane. */
  readonly observe: (laneId: DockerLaneId) => (node: Element | null) => (() => void) | undefined;
  /** Watches again after `dispose`, for the elements still attached. */
  readonly start: () => void;
  readonly dispose: () => void;
}

/**
 * Which lanes are on screen, by an IntersectionObserver per window. `onChange` gets them sorted,
 * once scrolling settles; an element that leaves the page leaves the list.
 */
export function createDockerLaneTracker(
  onChange: (lanes: ReadonlyArray<DockerLaneId>) => void,
): DockerLaneTracker {
  const lanesOf = new Map<Element, DockerLaneId>();
  const showing = new Set<Element>();
  const refs = new Map<DockerLaneId, (node: Element | null) => (() => void) | undefined>();
  let observer: IntersectionObserver | null = null;
  let view: Window | null = null;
  let timer: number | null = null;
  let sent = "";

  const publish = () => {
    timer = null;
    const lanes = [...new Set([...showing].map((element) => lanesOf.get(element)!))].toSorted();
    const key = lanes.join("\n");
    if (key === sent) return;
    sent = key;
    onChange(lanes);
  };
  const schedule = () => {
    if (view === null) return;
    if (timer !== null) view.clearTimeout(timer);
    timer = view.setTimeout(publish, DOCKER_VISIBLE_LANES_DEBOUNCE_MS);
  };

  const observerFor = (node: Element) => {
    const owner = node.ownerDocument.defaultView;
    if (owner === null) return null;
    view ??= owner;
    if (typeof owner.IntersectionObserver === "undefined") return null;
    if (observer === null || view !== owner) {
      observer?.disconnect();
      view = owner;
      observer = new owner.IntersectionObserver((entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) showing.add(entry.target);
          else showing.delete(entry.target);
        }
        schedule();
      });
      for (const element of lanesOf.keys()) observer.observe(element);
    }
    return observer;
  };

  const observe = (laneId: DockerLaneId) => {
    const known = refs.get(laneId);
    if (known !== undefined) return known;
    const ref = (node: Element | null) => {
      if (node === null) return undefined;
      lanesOf.set(node, laneId);
      const watching = observerFor(node);
      if (watching === null) {
        // Without an observer, a lane counts as on screen.
        showing.add(node);
        schedule();
      } else {
        watching.observe(node);
      }
      return () => {
        lanesOf.delete(node);
        showing.delete(node);
        observer?.unobserve(node);
        schedule();
      };
    };
    refs.set(laneId, ref);
    return ref;
  };

  return {
    observe,
    start: () => {
      const first = lanesOf.keys().next();
      if (observer === null && !first.done) observerFor(first.value);
    },
    dispose: () => {
      if (timer !== null) view?.clearTimeout(timer);
      observer?.disconnect();
      observer = null;
    },
  };
}
