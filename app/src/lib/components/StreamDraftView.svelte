<script lang="ts">
  import type { StreamDraft } from "@melonsmasher/noli-presentation/timeline";
  import Markdown from "./Markdown.svelte";
  let { draft }: { draft: StreamDraft } = $props();
</script>

<div class="draft" class:ended={draft.ended}>
  {#each draft.blocks as block, i (i)}
    {#if block?.kind === "text"}<Markdown source={block.text} message />{/if}
  {/each}
  {#if !draft.ended}<span class="cursor spinner dot-matrix-cursor" aria-hidden="true"></span>{/if}
</div>

<style>
  .draft { position: relative; width: 100%; }
  .draft.ended { opacity: 0.85; }
  .cursor { margin-top: 4px; }
</style>
