<script lang="ts">
  import {
    EFFORT_BRAIN_OFFSET, EFFORT_FILL, EFFORT_FILL_BOX, EFFORT_FOLDS_PATH, EFFORT_OUTLINE_PATH, EFFORT_RAINBOW_RANK, EFFORT_RAINBOW_STOPS,
    EFFORT_SPARKLE_MIN_RANK, EFFORT_SPARKLES, EFFORT_VIEWBOX, effortRank,
  } from "@melonsmasher/noli-presentation/brand";

  let { level, compact = false }: { level: string; compact?: boolean } = $props();
  const id = $props.id();
  const normalized = $derived(level.toLowerCase());
  const rank = $derived(effortRank(level));
  const rainbow = $derived(rank === EFFORT_RAINBOW_RANK);
  const label = $derived(rank === 5 ? "extra" : normalized);
  const fill = $derived(EFFORT_FILL[rank]);
</script>

<span class="effort" class:compact data-rank={rank} aria-label={`Thinking effort: ${label}`}>
  <svg viewBox={EFFORT_VIEWBOX} width="28" height="24" aria-hidden="true">
    <defs>
      <clipPath id={`${id}-brain`}><path d={EFFORT_OUTLINE_PATH} /></clipPath>
      <linearGradient class:cycling={rainbow} id={`${id}-rainbow`} x1="0" y1="1" x2="1" y2="0">
        {#each EFFORT_RAINBOW_STOPS as stop}<stop offset={stop.offset} stop-color={stop.color} />{/each}
      </linearGradient>
    </defs>
    <g transform={`translate(${EFFORT_BRAIN_OFFSET.x} ${EFFORT_BRAIN_OFFSET.y})`}>
      <path d={EFFORT_OUTLINE_PATH} fill="var(--panel-raised)" />
      <g clip-path={`url(#${id}-brain)`}>
        <rect x={EFFORT_FILL_BOX.x} y={EFFORT_FILL_BOX.bottom - EFFORT_FILL_BOX.height * fill} width={EFFORT_FILL_BOX.width} height={EFFORT_FILL_BOX.height * fill} fill={rainbow ? `url(#${id}-rainbow)` : "var(--accent)"} opacity={rainbow ? EFFORT_FILL_BOX.rainbowOpacity : 1} />
      </g>
      <path d={EFFORT_OUTLINE_PATH} class="outline" />
      <path d={EFFORT_FOLDS_PATH} class="outline folds" />
    </g>
    {#if rank >= EFFORT_SPARKLE_MIN_RANK}
      <g class="sparkles" class:rainbow>
        {#each EFFORT_SPARKLES as sparkle}<path class="spark {sparkle.name}" d={sparkle.d} />{/each}
      </g>
    {/if}
  </svg>
  {#if !compact}<span class="label">{label}</span>{/if}
</span>

<style>
  .effort { display: inline-flex; align-items: center; gap: 7px; padding: 7px 12px; font-size: var(--fs-sm); color: var(--muted); }
  .effort.compact { padding: 0; gap: 0; }
  .compact svg { width: 24px; height: 20px; }
  svg { flex-shrink: 0; overflow: visible; }
  .outline { fill: none; stroke: var(--text); stroke-width: 1.1; stroke-linecap: round; stroke-linejoin: round; }
  .folds { stroke-width: .9; }
  .label { line-height: 1; }
  .spark { fill: var(--accent); transform-box: fill-box; transform-origin: center; animation: twinkle 2.4s ease-in-out infinite; }
  .second { animation-delay: -.8s; }
  .third { animation-delay: -1.6s; }
  .rainbow .spark { animation: twinkle 2.4s ease-in-out infinite, rainbow 6s linear infinite; }
  .rainbow .second { animation-delay: -.8s, -2s; }
  .rainbow .third { animation-delay: -1.6s, -4s; }
  .cycling stop { animation: rainbow-gradient 6s linear infinite; }
  .cycling stop:nth-child(2) { animation-delay: -1.5s; }
  .cycling stop:nth-child(3) { animation-delay: -3s; }
  .cycling stop:nth-child(4) { animation-delay: -4.5s; }
  @keyframes twinkle { 0%, 100% { opacity: .4; transform: scale(.7); } 50% { opacity: 1; transform: scale(1); } }
  @keyframes rainbow { 0%, 100% { fill: #ef81aa; } 25% { fill: #edb85e; } 50% { fill: #65d5c1; } 75% { fill: #af99ff; } }
  @keyframes rainbow-gradient { 0%, 100% { stop-color: #ef81aa; } 25% { stop-color: #edb85e; } 50% { stop-color: #65d5c1; } 75% { stop-color: #af99ff; } }
  @media (prefers-reduced-motion: reduce) {
    .spark, .rainbow .spark { animation: none; opacity: 1; transform: none; }
    .cycling stop { animation: none; }
    .rainbow .first { fill: #ef81aa; }
    .rainbow .second { fill: #65d5c1; }
    .rainbow .third { fill: #af99ff; }
  }
</style>
