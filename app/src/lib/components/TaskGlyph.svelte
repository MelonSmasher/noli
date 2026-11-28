<script lang="ts">
  import type { TodoStatus } from "@melonsmasher/noli-contracts";
  import { BRAILLE_CELL, BRAILLE_DOTS, TASK_GLYPH_FRAMES, brailleDots } from "@melonsmasher/noli-presentation/brand";
  /** Braille dot patterns with fixed geometry, independent of platform fonts. */
  let { status, label }: { status: TodoStatus; label?: string } = $props();
</script>
<span class="glyph {status}" role={label ? "img" : undefined} aria-label={label} aria-hidden={label ? undefined : "true"}>
  <svg viewBox={BRAILLE_CELL.viewBox} width={BRAILLE_CELL.width} height={BRAILLE_CELL.height} aria-hidden="true">
    {#if status === "in_progress"}
      <g class="frames">
        {#each TASK_GLYPH_FRAMES as pattern, frame}
          <g transform={`translate(0 ${frame * BRAILLE_CELL.height})`}>
            {#each brailleDots(pattern) as dot}
              <circle cx={dot.cx} cy={dot.cy} r={dot.r} />
            {/each}
          </g>
        {/each}
      </g>
    {:else}
      {#each BRAILLE_DOTS as dot}<circle class="d{dot.dot}" cx={dot.cx} cy={dot.cy} r={dot.r} />{/each}
    {/if}
  </svg>
</span>
<style>
  .glyph { display: inline-flex; align-items: center; justify-content: center; flex: 0 0 auto; width: 1em; height: 1em; font-size: 18px; line-height: 1; color: var(--faint); }
  svg { display: block; flex: 0 0 auto; fill: currentColor; }
  circle { opacity: 0; }
  /* Same full cell as done, unlit: the strip reads as a meter filling up. */
  .pending { opacity: .4; }
  .pending circle, .completed circle { opacity: 1; }
  .completed { color: var(--ok); }
  /* Warn and accent can be near-identical; motion and shape separate blocked. */
  .blocked { color: var(--warn); animation: task-held 1.6s ease-in-out infinite; }
  .blocked .d2, .blocked .d3, .blocked .d5, .blocked .d6 { opacity: 1; }
  .abandoned { opacity: .55; }
  .abandoned .d2, .abandoned .d5 { opacity: 1; }
  .in_progress { color: var(--accent); }
  .in_progress svg { filter: drop-shadow(0 0 3px color-mix(in srgb, var(--accent) 45%, transparent)); }
  /* Move complete frames together so the two dotted bars share one clock. */
  .in_progress circle { opacity: 1; }
  .in_progress svg { overflow: hidden; }
  .frames { animation: task-eq 720ms steps(6, end) infinite; }
  @keyframes task-eq { to { transform: translateY(-108px); } }
  @keyframes task-held { 50% { opacity: .35; } }
  @media (prefers-reduced-motion: reduce) { .frames, .blocked { animation: none; } }
</style>
