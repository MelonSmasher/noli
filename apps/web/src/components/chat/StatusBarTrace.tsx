import { scopedThreadKey } from "@noli/client-runtime/environment";
import type { ScopedThreadRef } from "@noli/contracts";
import { useRef } from "react";

import { BRAILLE_CELL } from "@noli/shared/brand/braille";
import { TRACE_CELLS, TRACE_WINDOW_MS } from "@noli/shared/brand/meter";
import { appAtomRegistry, subscribeAtomChanges } from "~/rpc/atomRegistry";
import { environmentThreadDetails } from "~/state/threads";
import {
  TRACE_COLUMNS,
  countNewText,
  emptyTrace,
  shiftTrace,
  tracePath,
} from "./StatusBarTrace.logic";

interface TraceState {
  readonly key: string;
  levels: number[];
  readonly lengths: Map<string, number>;
}

const UNLIT_PATH = tracePath(Array.from({ length: TRACE_COLUMNS }, () => BRAILLE_CELL.rows.length));
const isFlat = (levels: readonly number[]) => levels.every((level) => level === 0);

/**
 * Counts the thread's streamed assistant text per window from the store that applies its deltas,
 * outside React. The window timer runs only while text arrives or the trace is still decaying,
 * and never while the page is hidden; new text while hidden only moves the baseline.
 */
function runTrace(path: SVGPathElement, threadRef: ScopedThreadRef, state: TraceState) {
  const atom = environmentThreadDetails.threadAtom(threadRef);
  // Shown means on screen and not hidden by the status bar's narrow layout (display: none).
  let shown = false;
  // The trace may live in a pop-out window, so it follows that window's document.
  const doc = path.ownerDocument;
  // Reduced motion holds the trace still (empty): it is pure motion, and the clock carries time.
  const reducedMotion = doc.defaultView?.matchMedia("(prefers-reduced-motion: reduce)") ?? null;
  const visible = () =>
    shown && doc.visibilityState === "visible" && !(reducedMotion?.matches ?? false);
  let pending = 0;
  let timer: ReturnType<typeof setInterval> | null = null;
  const stop = () => {
    if (timer === null) return;
    clearInterval(timer);
    timer = null;
  };
  const tick = () => {
    state.levels = shiftTrace(state.levels, pending);
    pending = 0;
    path.setAttribute("d", tracePath(state.levels));
    if (isFlat(state.levels)) stop();
  };
  const start = () => {
    if (timer === null && visible()) timer = setInterval(tick, TRACE_WINDOW_MS);
  };
  // A thread that hydrates after mount seeds from its first snapshot, so history is not counted
  // as fresh output.
  let seeded = false;
  const read = (seed: boolean) => {
    const thread = appAtomRegistry.get(atom);
    if (thread == null) return 0;
    const added = countNewText(state.lengths, thread.projection.messages, seed || !seeded);
    seeded = true;
    return added;
  };

  read(true);
  const unsubscribe = subscribeAtomChanges(atom, () => {
    // Hidden, nothing is counted; showing again reseeds from the current text.
    if (!visible()) return;
    const added = read(false);
    if (added === 0) return;
    pending += added;
    start();
  });
  const onVisibility = () => {
    if (!visible()) {
      stop();
      // A half-counted window must not inflate the first window after showing again.
      pending = 0;
      if (reducedMotion?.matches) {
        state.levels = emptyTrace();
        path.setAttribute("d", tracePath(state.levels));
      }
      return;
    }
    read(true);
    if (!isFlat(state.levels)) start();
  };
  doc.addEventListener("visibilitychange", onVisibility);
  reducedMotion?.addEventListener("change", onVisibility);
  const observer =
    typeof IntersectionObserver === "undefined"
      ? null
      : new IntersectionObserver((entries) => {
          shown = entries.at(-1)?.isIntersecting ?? false;
          onVisibility();
        });
  if (observer && path.ownerSVGElement) observer.observe(path.ownerSVGElement);
  else shown = true;
  if (!isFlat(state.levels)) start();
  return () => {
    stop();
    unsubscribe();
    observer?.disconnect();
    doc.removeEventListener("visibilitychange", onVisibility);
    reducedMotion?.removeEventListener("change", onVisibility);
  };
}

/**
 * The status bar trace: eight cells of the open thread's output rate beside the turn clock,
 * newest at the right. Decorative; it writes its dots through the DOM, never React state, and
 * holds still while `live` is false.
 */
export function StatusBarTrace({
  threadRef,
  live,
}: {
  readonly threadRef: ScopedThreadRef;
  readonly live: boolean;
}) {
  const state = useRef<TraceState | null>(null);
  const key = scopedThreadKey(threadRef);
  const attach = (path: SVGPathElement | null) => {
    if (!path) return;
    if (state.current?.key !== key)
      state.current = { key, levels: emptyTrace(), lengths: new Map() };
    const current = state.current;
    path.setAttribute("d", tracePath(current.levels));
    return live ? runTrace(path, threadRef, current) : undefined;
  };
  const width = TRACE_CELLS * BRAILLE_CELL.width;
  return (
    <svg
      aria-hidden
      data-status-bar-trace=""
      viewBox={`0 0 ${width} ${BRAILLE_CELL.height}`}
      width={`${width / BRAILLE_CELL.height}em`}
      height="1em"
      className="shrink-0 @max-[30rem]:hidden"
    >
      <path d={UNLIT_PATH} fill="var(--instrument-unlit)" />
      <path ref={attach} fill="var(--instrument-lit)" data-lit="" />
    </svg>
  );
}
