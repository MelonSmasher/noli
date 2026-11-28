import { getContext, setContext } from "svelte";

const key = Symbol("entry-reveal");

/**
 * The work-log entry conversation find is taking the reader to (noli#338): the work log
 * holding it opens its group and mounts its part, so the timeline can scroll to it.
 */
export class EntryReveal {
  target = $state<string | null>(null);
}

export function provideEntryReveal(): EntryReveal {
  const reveal = new EntryReveal();
  setContext(key, reveal);
  return reveal;
}

/** The conversation's entry reveal; null outside a timeline. */
export function entryReveal(): EntryReveal | null {
  return getContext<EntryReveal | undefined>(key) ?? null;
}
