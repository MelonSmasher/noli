<script lang="ts" module>
  import type { TimelineState } from "$lib/timeline-state";
  // Each open list's scroll position (or "end") by group id, per conversation, so a windowed remount reopens where the reader left it.
  const scrolls = new WeakMap<TimelineState, Map<string, number | "end">>();
</script>

<script lang="ts">
  import type { Snippet } from "svelte";
  import { SvelteMap, SvelteSet } from "svelte/reactivity";
  import { workEntryLabel, type ActivityEntry } from "@melonsmasher/noli-presentation/timeline";
  import WorkLogRow from "./WorkLogRow.svelte";
  import { timelineState } from "$lib/timeline-state";
  import { entryReveal } from "$lib/entry-reveal.svelte";
  import { copyGap } from "$lib/copy-gaps";

  // T3's work-toggle header and its open list (TimelineWorkGroupRows.tsx:121-280, noli#338
  // spec 3.4): one summary row, closed by default, whose list of entries is capped at
  // min(18rem, 50vh) with scroll fades and follows new entries while scrolled to the end.
  // A long list mounts only the bounded ≤24-entry parts near its viewport (#326), and any
  // part holding focus, a selection end or the entry find is taking the reader to.
  let { id, label, icon, failed = false, live = false, time = null, expanded, ontoggle, parts, entry }: {
    id: string;
    label: string;
    icon: Snippet;
    failed?: boolean;
    live?: boolean;
    /** When the group's first entry was recorded, shown on hover. */
    time?: number | null;
    expanded: boolean;
    ontoggle: () => void;
    parts: readonly (readonly ActivityEntry[])[];
    entry: Snippet<[ActivityEntry]>;
  } = $props();
  const timeline = timelineState();
  const revealing = entryReveal();
  let positions = scrolls.get(timeline)!;
  if (!positions) scrolls.set(timeline, positions = new Map());
  const chunks = $derived(expanded ? parts : []);
  // Parts mounted, parts near the list's viewport, and each unmounted part's last measured height.
  const near = new SvelteSet<number>([0]);
  const inView = new Set<number>();
  const heights = new SvelteMap<number, number>();
  let list = $state<HTMLElement | null>(null);
  let atEnd = true;
  // Kept at the end until the reader takes over: a restored or following list whose last
  // parts are still placeholders grows once they mount and are measured.
  let pinnedToEnd = false;
  let fadeTop = $state(false), fadeBottom = $state(false);
  const edges = () => {
    if (!list) return;
    atEnd = list.scrollHeight - list.scrollTop - list.clientHeight <= 4;
    fadeTop = list.scrollTop > 0;
    fadeBottom = !atEnd;
    positions.set(id, atEnd ? "end" : list.scrollTop);
  };
  const toEnd = () => { if (list) { list.scrollTop = list.scrollHeight; edges(); } };
  const partOf = (node: Node | null | undefined) => (node instanceof Element ? node : node?.parentElement)?.closest<HTMLElement>("[data-chunk]");
  /** A part that must stay mounted although it left the viewport: it holds focus or a selection end. */
  function held(index: number): boolean {
    const selection = document.getSelection();
    return [document.activeElement, selection?.anchorNode, selection?.focusNode].some(node => {
      const part = partOf(node);
      return !!part && list?.contains(part) && Number(part.dataset.chunk) === index;
    });
  }
  /** Unmounts parts out of view that nothing holds any more, keeping their measured height. */
  function release() {
    if (!list) return;
    for (const index of [...near]) {
      if (inView.has(index) || held(index)) continue;
      const part = list.querySelector<HTMLElement>(`:scope > [data-chunk="${index}"]`);
      if (part) heights.set(index, part.getBoundingClientRect().height);
      near.delete(index);
    }
  }
  let observer: IntersectionObserver | null = null;
  let resized: ResizeObserver | null = null;
  $effect(() => {
    if (!list) return;
    const root = list;
    // A list left at its end reopens at its new end, and stays there while its last parts
    // mount and are measured; otherwise it reopens where the reader left it.
    const saved = positions.get(id);
    if (saved === "end") { pinnedToEnd = true; near.add(chunks.length - 1); toEnd(); }
    else if (saved !== undefined) root.scrollTop = saved;
    observer = new IntersectionObserver(records => {
      for (const record of records) {
        const index = Number((record.target as HTMLElement).dataset.chunk);
        if (record.isIntersecting) { inView.add(index); near.add(index); }
        else inView.delete(index);
      }
      release();
    }, { root, rootMargin: "240px 0px" });
    resized = new ResizeObserver(() => { if (pinnedToEnd) toEnd(); });
    for (const chunk of root.querySelectorAll(":scope > [data-chunk]")) { observer.observe(chunk); resized.observe(chunk); }
    edges();
    // The reader takes over; focus and selection leaving a part let it unmount.
    const takeOver = () => { pinnedToEnd = false; };
    const events = ["wheel", "pointerdown", "keydown", "touchstart"] as const;
    for (const event of events) root.addEventListener(event, takeOver, { passive: true });
    const later = () => queueMicrotask(release);
    root.addEventListener("focusout", later);
    document.addEventListener("selectionchange", later);
    return () => {
      observer?.disconnect(); observer = null;
      resized?.disconnect(); resized = null;
      for (const event of events) root.removeEventListener(event, takeOver);
      root.removeEventListener("focusout", later);
      document.removeEventListener("selectionchange", later);
      inView.clear();
    };
  });
  function observed(node: HTMLElement) {
    observer?.observe(node);
    resized?.observe(node);
    return { destroy() { observer?.unobserve(node); resized?.unobserve(node); } };
  }
  // Appended entries keep a list that was at its end at its end, once they are measured too.
  // Opening a list is not an append: a fresh list starts at its top, as T3's does.
  let seen: (number | undefined)[] | null = null;
  $effect(() => {
    const now = [parts.length, parts.at(-1)?.length];
    const before = seen;
    seen = now;
    if (!before || (now[0] === before[0] && now[1] === before[1])) return;
    if (!list || !atEnd) return;
    pinnedToEnd = true;
    near.add(parts.length - 1);
    toEnd();
  });
  // Find taking the reader to an entry in this group mounts its part; ThreadView scrolls to it.
  $effect(() => {
    const target = revealing?.target;
    if (!target || !expanded) return;
    const index = parts.findIndex(part => part.some(item => item.id === target));
    if (index >= 0) { pinnedToEnd = false; near.add(index); }
  });
</script>

<div class="work-group" data-work-group={id}>
  <WorkLogRow {icon} {label} {time} status={failed ? "failed" : live ? "running" : null} statusLabel={failed ? "A tool call failed" : "In progress"} statusText={failed ? "a tool call failed" : live ? "in progress" : undefined} {expanded} {ontoggle} {live}>
    <div class="work-list" class:fade-top={fadeTop} class:fade-bottom={fadeBottom} role="list" aria-label={label} bind:this={list} onscroll={edges}>
      {#each chunks as chunk, index (index)}
        <div class="chunk" data-chunk={index} use:observed use:copyGap={{ active: !near.has(index), text: () => chunk.map(item => workEntryLabel(item)).join("\n") }} style:min-height={near.has(index) ? null : `${heights.get(index) ?? chunk.length * 26}px`}>
          {#if near.has(index)}
            {#each chunk as item (item.id)}<div role="listitem">{@render entry(item)}</div>{/each}
          {/if}
        </div>
      {/each}
    </div>
  </WorkLogRow>
</div>

<style>
  .work-group { min-width: 0; }
  /* The scrollbar is hidden, so it never pushes the rows' carets out of line; the fades show there is more. */
  .work-list { display: flex; flex-direction: column; max-height: min(18rem, 50vh); overflow-y: auto; overscroll-behavior: contain; min-width: 0; scrollbar-width: none; }
  .work-list::-webkit-scrollbar { display: none; }
  .work-list.fade-top { -webkit-mask-image: linear-gradient(to bottom, transparent, black 16px); mask-image: linear-gradient(to bottom, transparent, black 16px); }
  .work-list.fade-bottom { -webkit-mask-image: linear-gradient(to top, transparent, black 16px); mask-image: linear-gradient(to top, transparent, black 16px); }
  .work-list.fade-top.fade-bottom { -webkit-mask-image: linear-gradient(to bottom, transparent, black 16px, black calc(100% - 16px), transparent); mask-image: linear-gradient(to bottom, transparent, black 16px, black calc(100% - 16px), transparent); }
  .chunk { display: flex; flex-direction: column; min-width: 0; }
</style>
