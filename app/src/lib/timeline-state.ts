import { getContext, setContext } from "svelte";
import { SvelteSet } from "svelte/reactivity";
import { holdRowId, type TimelineSets } from "@melonsmasher/noli-presentation/timeline";

/** The conversation's open/held sets, reactive so rows rerender as they change. */
export type TimelineState = TimelineSets<SvelteSet<string>>;

const key = Symbol("timeline-state");

export function provideTimelineState(): TimelineState {
  const state = { open: new SvelteSet<string>(), held: new SvelteSet<string>() };
  setContext(key, state);
  return state;
}

/** The conversation's state; a component outside a timeline keeps its own. */
export function timelineState(): TimelineState {
  return getContext<TimelineState | undefined>(key) ?? { open: new SvelteSet<string>(), held: new SvelteSet<string>() };
}

/** Keeps the windowed row containing `node` mounted while `held` is true. */
export function holdRow(state: TimelineState, node: Element | null | undefined, held: boolean): void {
  holdRowId(state, node?.closest<HTMLElement>("[data-row-id]")?.dataset.rowId, held);
}
