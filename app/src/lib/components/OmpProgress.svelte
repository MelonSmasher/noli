<script lang="ts">
  import { surfaceVisibility } from "$lib/surface";
  const visible = surfaceVisibility();
  let { active = false, color }: { active?: boolean; color?: string } = $props();
</script>
<!-- Active frames reuse the shared `.spinner` round-dot mask animation, so no
     platform braille font is involved and no timer or state write runs per row.
     It pauses while its surface is hidden; browsers suspend it in hidden
     windows, and reduced motion shows the first frame. -->
<span class="glyph" class:active aria-hidden="true" style:color>
  {#if active}<span class="spinner omp" class:paused={!visible()}></span>{:else}π{/if}
</span>
<style>
  .glyph { display: inline-block; width: 1em; font-family: var(--mono); font-size: 16px; font-weight: 700; line-height: 1; color: var(--accent); text-align: center; }
  .glyph.active { display: inline-flex; height: 1em; font-size: 18px; vertical-align: middle; }
  .glyph .omp { width: 1em; height: 1em; font-size: inherit; }
  .glyph .omp::before { animation-duration: 1s; }
  .glyph .omp.paused::before { animation-play-state: paused; }
</style>
