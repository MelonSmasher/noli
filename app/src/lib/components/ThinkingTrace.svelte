<script lang="ts">
  import { tick } from "svelte";
  import { surfaceVisibility } from "$lib/surface";
  import Markdown from "./Markdown.svelte";
  let { source, active = false }: { source: string; active?: boolean } = $props();
  let scroller: HTMLDivElement;
  let atBottom = true;
  const visible = surfaceVisibility();
  // Only streamed changes wake this effect. Closed traces are unmounted and
  // hidden conversations retain their Markdown without a timer or observer.
  $effect(() => {
    source;
    if (!active || !visible()) return;
    let cancelled = false;
    void tick().then(() => {
      if (!cancelled && atBottom) scroller.scrollTop = scroller.scrollHeight;
    });
    return () => { cancelled = true; };
  });
</script>

<!-- Keyboard readers must be able to focus and independently scroll long reasoning. -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="thinking-scroll" bind:this={scroller} role="region" aria-label="Thinking trace" tabindex="0"
  onscroll={() => { atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= 4; }}>
  <Markdown {source} />
</div>

<style>
  .thinking-scroll { max-height: 24rem; overflow: auto; overflow-anchor: none; scrollbar-gutter: stable; padding: 4px 6px 4px 0; }
  .thinking-scroll:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; border-radius: var(--radius-sm); }
</style>
