import { getContext, setContext } from "svelte";

/**
 * Whether the conversation surface containing a component is on screen.
 *
 * A selected conversation stays mounted behind Settings, Usage, Changes and the agent
 * overview so drafts, scroll position and child state survive. While hidden, its
 * state keeps accumulating in the store, but presentation (row building,
 * Markdown, highlighting, follow-scrolling) is suspended at the last shown
 * render and catches up once, from current state, when it is shown again.
 */
export type SurfaceVisibility = () => boolean;

const key = Symbol("surface-visibility");
const alwaysVisible: SurfaceVisibility = () => true;

export function provideSurfaceVisibility(visible: SurfaceVisibility): void {
  setContext(key, visible);
}

/** Outside a conversation surface, content is always presented. */
export function surfaceVisibility(): SurfaceVisibility {
  return getContext<SurfaceVisibility | undefined>(key) ?? alwaysVisible;
}

/**
 * Presentation that holds its last shown value while its surface is hidden.
 * `present(compute)` runs `compute` while visible, or when nothing has been
 * shown yet, so a component mounted while hidden is not blank. While hidden
 * it returns the held value without calling `compute`, so live state read
 * inside `compute` causes no work. A `key` that differs from the held one
 * (for example another thread) returns `unseen()` instead of stale content.
 * Optional equality retains an unchanged detached snapshot when revealed, so
 * keyed sidebar rows do not all invalidate their children on Settings Back.
 */
export function heldWhileHidden<T>(visible: SurfaceVisibility, equal?: (previous: T, next: T) => boolean) {
  let held: { key: unknown; value: T } | null = null;
  return (compute: () => T, key?: unknown, unseen?: () => T): T => {
    if (!visible()) {
      if (held && held.key === key) return held.value;
      if (unseen) return unseen();
    }
    const value = compute();
    if (!held || held.key !== key || !equal?.(held.value, value)) held = { key, value };
    return held.value;
  };
}

/**
 * Start a surface-owned poll; cleanup invalidates even outstanding responses.
 * With `maxIntervalMs`, a poll that resolves `false` (nothing changed, or it
 * failed) doubles the next delay up to that bound; any other result returns
 * to `intervalMs`.
 */
export function pollWhileVisible(visible: SurfaceVisibility, poll: (current: () => boolean) => Promise<void | boolean>, intervalMs: number, maxIntervalMs = intervalMs): () => void {
  let stopped = !visible();
  let timer: number | NodeJS.Timeout | undefined;
  let delay = intervalMs;
  const current = () => !stopped && visible();
  const run = async () => {
    if (!current()) return;
    const changed = await poll(current);
    delay = changed === false ? Math.min(delay * 2, maxIntervalMs) : intervalMs;
    if (current()) timer = setTimeout(run, delay);
  };
  if (!stopped) void run();
  return () => {
    stopped = true;
    clearTimeout(timer);
  };
}
