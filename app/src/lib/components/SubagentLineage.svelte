<script lang="ts">
  import { tick } from "svelte";
  import type { SubagentInfo } from "@melonsmasher/noli-contracts";
  import { subagents } from "$lib/subagents.svelte";
  import { agentStatus, agentTree, isActive } from "@melonsmasher/noli-presentation/timeline";
  import Icon from "./Icon.svelte";
  import SubagentCard from "./SubagentCard.svelte";

  // Anchored above the dock's Agents button in the top layer, so neither the
  // composer nor the conversation can clip it. Rows are the only tab stops in
  // the scroll region; arrows walk them, Enter opens and closes.
  const INITIAL = 6;
  const PAGE = 12;
  let { id, anchor, onclose, onoverview }: { id: string; anchor: HTMLElement; onclose: () => void; onoverview: () => void } = $props();
  let panel = $state<HTMLDivElement | null>(null);
  let region = $state<HTMLDivElement | null>(null);
  let previousOpen = $state(false);
  let activeShown = $state(INITIAL);
  let previousShown = $state(INITIAL);

  const all = $derived(subagents.all);
  const roots = $derived.by(() => {
    const byId = new Map(all.map(agent => [agent.id, agent]));
    return all.filter(agent => agent.kind !== "main" && (!agent.parent_id || !byId.has(agent.parent_id) || byId.get(agent.parent_id)?.kind === "main"));
  });
  const descendantsActive = $derived.by(() => {
    const live = new Set<string>();
    for (const root of roots) {
      if (agentTree(all, [root.id]).some(row => isActive(agentStatus(row.agent, subagents.rootLive)))) live.add(root.id);
    }
    return live;
  });
  const activeRows = $derived(agentTree(all, roots.filter(root => descendantsActive.has(root.id)).map(root => root.id)));
  const previousRows = $derived(agentTree(all, roots.filter(root => !descendantsActive.has(root.id)).map(root => root.id)));
  const runningCount = $derived(subagents.agents.filter(agent => isActive(agentStatus(agent, subagents.rootLive))).length);
  const failedPrevious = $derived(previousRows.filter(row => agentStatus(row.agent, subagents.rootLive) === "failed").length);
  const activeVisible = $derived(activeRows.slice(0, activeShown));
  const previousVisible = $derived(previousRows.slice(0, previousShown));

  function place() {
    const el = panel;
    if (!el || !anchor.isConnected) return;
    const rect = anchor.getBoundingClientRect();
    const width = el.offsetWidth;
    const bottom = rect.top - 8;
    const left = Math.max(8, Math.min(rect.left + rect.width / 2 - width / 2, window.innerWidth - width - 8));
    el.style.left = `${left}px`;
    el.style.bottom = `${Math.max(8, window.innerHeight - bottom)}px`;
    el.style.maxHeight = `${Math.max(80, bottom - 8)}px`;
  }
  function close(restore = true) {
    onclose();
    if (restore) anchor.focus({ preventScroll: true });
  }
  function open(agentId: string) {
    onclose();
    subagents.open(agentId);
  }
  function stops(): HTMLElement[] {
    return region ? [...region.querySelectorAll<HTMLElement>("a[href], button:not(:disabled)")] : [];
  }
  function onkeydown(event: KeyboardEvent) {
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); close(); return; }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    const items = stops();
    if (!items.length) return;
    event.preventDefault();
    const index = items.indexOf(document.activeElement as HTMLElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1
      : event.key === "ArrowDown" ? (index < 0 ? 0 : Math.min(items.length - 1, index + 1)) : (index < 0 ? items.length - 1 : Math.max(0, index - 1));
    items[next]?.focus();
  }

  $effect(() => {
    const el = panel;
    if (!el) return;
    el.showPopover();
    place();
    void tick().then(() => { (stops()[0] ?? el.querySelector<HTMLElement>(".footer button"))?.focus({ preventScroll: true }); });
    const outside = (event: PointerEvent) => {
      if (!(event.target instanceof Node) || el.contains(event.target) || anchor.contains(event.target)) return;
      close(false);
    };
    const resize = () => place();
    document.addEventListener("pointerdown", outside, true);
    window.addEventListener("resize", resize);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      window.removeEventListener("resize", resize);
      if (el.isConnected && el.matches(":popover-open")) el.hidePopover();
    };
  });
  $effect(() => { void activeVisible.length; void previousVisible.length; void previousOpen; requestAnimationFrame(place); });
</script>

<div bind:this={panel} {id} class="lineage menu-surface" popover="manual" role="dialog" tabindex="-1" aria-label="Agent lineage" {onkeydown}>
  <header>
    <span class="heading">{runningCount ? `Agents · ${runningCount} running` : "Agents"}</span>
    <button type="button" class="close" aria-label="Close lineage" onclick={() => close()}><Icon name="x" size={13} /></button>
  </header>
  <div class="region" bind:this={region}>
    {#if !activeRows.length && !previousRows.length}
      <p class="empty">No agents have been observed in this thread.</p>
    {/if}
    {#if activeRows.length}
      <ul class="rows" aria-label="Active agents">
        {#each activeVisible as row (row.agent.id)}
          <li class:nested={row.depth > 0} style:--depth={row.depth}><SubagentCard agent={row.agent} compact hoverSide="left" onopen={open} /></li>
        {/each}
      </ul>
      {#if activeRows.length > activeShown}<button type="button" class="more" onclick={() => { activeShown += PAGE; }}><Icon name="plus" size={12} />Show {Math.min(PAGE, activeRows.length - activeShown)} more</button>{/if}
    {/if}
    {#if previousRows.length}
      <button type="button" class="section" aria-expanded={previousOpen} onclick={() => { previousOpen = !previousOpen; }}>
        <span class="section-caret" class:open={previousOpen}><Icon name="chevron" size={11} /></span>
        {previousOpen ? "Previous agents" : `Previous agents · ${previousRows.length}`}
        {#if failedPrevious}<span class="failed">{failedPrevious} failed</span>{/if}
      </button>
      {#if previousOpen}
        <ul class="rows" aria-label="Previous agents">
          {#each previousVisible as row (row.agent.id)}
            <li class:nested={row.depth > 0} style:--depth={row.depth}><SubagentCard agent={row.agent} compact hoverSide="left" onopen={open} /></li>
          {/each}
        </ul>
        {#if previousRows.length > previousShown}<button type="button" class="more" onclick={() => { previousShown += PAGE; }}><Icon name="plus" size={12} />Show {Math.min(PAGE, previousRows.length - previousShown)} more</button>{/if}
      {/if}
    {/if}
  </div>
  <div class="footer">
    <button type="button" class="btn ghost sm" onclick={() => { onclose(); onoverview(); }}><Icon name="ghost" size={13} />Open overview<span class="kbd">⌥A</span></button>
  </div>
</div>

<style>
  .lineage { position: fixed; inset: auto; margin: 0; width: 440px; max-width: calc(100vw - 16px); padding: 0; display: none; flex-direction: column; overflow: hidden; color: var(--text); font-size: var(--fs-sm); }
  .lineage:popover-open { display: flex; background: var(--menu-bg); box-shadow: var(--shadow); opacity: 1; }
  header { display: flex; flex-shrink: 0; align-items: center; justify-content: space-between; gap: 8px; padding: 10px 8px 6px 14px; }
  .heading { color: var(--text-2); font-size: var(--fs-sm); font-weight: 600; }
  .close { display: grid; place-items: center; width: 24px; height: 24px; border: 0; border-radius: 6px; background: transparent; color: var(--muted); cursor: pointer; }
  .close:hover { background: var(--panel-hover); color: var(--text); }
  .close:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .region { min-height: 0; max-height: min(320px, 50dvh); overflow-y: auto; overscroll-behavior: contain; padding: 0 6px 6px; }
  .rows { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 1px; }
  .rows li { min-width: 0; padding-left: calc(var(--depth) * 18px); }
  .rows li.nested { position: relative; }
  .rows li.nested::before { content: ""; position: absolute; left: calc(var(--depth) * 18px - 7px); top: 0; bottom: 0; border-left: 1px solid var(--border-strong); }
  .more, .section { display: flex; align-items: center; gap: 6px; width: 100%; min-height: 28px; padding: 3px 8px; border: 0; border-radius: 7px; background: transparent; color: var(--muted); font-size: var(--fs-xs); font-weight: 500; text-align: left; cursor: pointer; }
  .more:hover, .section:hover { background: var(--panel-hover); color: var(--text); }
  .more:focus-visible, .section:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .section { margin-top: 4px; }
  .section-caret { display: inline-flex; transform: rotate(-90deg); transition: transform 150ms ease; }
  .section-caret.open { transform: none; }
  .failed { margin-left: auto; color: var(--bad); font-weight: 400; }
  .empty { margin: 0; padding: 14px 8px 10px; color: var(--faint); font-size: var(--fs-xs); }
  .footer { display: flex; flex-shrink: 0; justify-content: flex-end; padding: 6px; border-top: 1px solid var(--border); }
  .kbd { margin-left: 4px; color: var(--faint); font: var(--fs-xs) var(--mono); }
  @media (prefers-reduced-motion: reduce) { .section-caret { transition: none; } }
</style>
