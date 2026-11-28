<script lang="ts" module>
  /** `note` describes incomplete token or cost evidence without changing the amount. */
  export type RibbonSegment = { key: string; label: string; value: number | null; text: string; note: string | null; color: string };
</script>

<script lang="ts">
  // One measure split across machines. Widths stay proportional when a machine
  // is picked; the others dim so the fleet context never disappears.
  let { label, total, note = null, segments, picked, onpick }: {
    label: string;
    total: string;
    note?: string | null;
    segments: RibbonSegment[];
    picked: string | null;
    onpick: (segment: RibbonSegment) => void;
  } = $props();
  const known = $derived(segments.filter(segment => segment.value != null && segment.value > 0));
  const sum = $derived(known.reduce((total, segment) => total + segment.value!, 0));
  const unknown = $derived(segments.filter(segment => segment.value == null).length);
  const percent = new Intl.NumberFormat(undefined, { style: "percent", maximumFractionDigits: 0 });
</script>

<div class="ribbon-row">
  <div class="measure"><span>{label}</span><strong data-tooltip={note ?? undefined}>{total}{#if note}<span class="visually-hidden">. {note}</span>{/if}</strong></div>
  <div class="ribbon" role="group" aria-label={`${label} by machine`}>
    {#each known as segment (segment.key)}
      {@const share = segment.value! / sum}
      <button type="button" class="segment" class:dim={picked !== null && picked !== segment.key} class:picked={picked === segment.key}
        style:flex-grow={share} style:--machine={segment.color}
        aria-pressed={picked === segment.key} aria-label={`${segment.label}: ${segment.text}, ${percent.format(share)} of ${label.toLowerCase()}${segment.note ? `. ${segment.note}` : ""}`}
        data-tooltip={share < 0.14 ? `${segment.label}: ${segment.text} (${percent.format(share)})${segment.note ? `\n${segment.note}` : ""}` : segment.note ?? undefined}
        onclick={() => onpick(segment)}>
        {#if share >= 0.14}<span class="inside"><b>{segment.label}</b>{percent.format(share)}</span>{/if}
      </button>
    {:else}
      <span class="nothing">{unknown ? "Amounts unknown" : "Nothing recorded"}</span>
    {/each}
  </div>
</div>

<style>
  .ribbon-row { display: grid; grid-template-columns: 150px minmax(0, 1fr); align-items: center; gap: 20px; }
  .measure { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .measure span { color: var(--muted); font-size: var(--fs-xs); }
  .measure strong { color: var(--text); font-size: 20px; font-weight: 600; letter-spacing: -0.02em; font-variant-numeric: tabular-nums; overflow-wrap: anywhere; }
  .ribbon { display: flex; gap: 3px; height: 46px; min-width: 0; transform-origin: left center; animation: ribbon-grow 700ms cubic-bezier(.2, .7, .2, 1) both; }
  .segment { position: relative; flex-basis: 0; min-width: 6px; padding: 0; border: 0; border-radius: 3px; background: var(--machine); color: var(--bg); overflow: hidden; transition: opacity 160ms ease, filter 160ms ease; }
  .segment:first-child { border-top-left-radius: var(--radius-lg); border-bottom-left-radius: var(--radius-lg); }
  .segment:last-child { border-top-right-radius: var(--radius-lg); border-bottom-right-radius: var(--radius-lg); }
  .segment:hover { filter: brightness(1.08); }
  .segment.dim { opacity: 0.22; }
  .segment.picked { box-shadow: inset 0 0 0 2px color-mix(in srgb, var(--bg) 55%, transparent); }
  .segment:focus-visible { outline: 2px solid var(--text); outline-offset: 2px; }
  .inside { position: absolute; inset: 0 auto 0 0; display: flex; align-items: center; gap: 8px; max-width: 100%; padding: 0 12px; font-size: var(--fs-sm); font-variant-numeric: tabular-nums; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .inside b { font-weight: 600; overflow: hidden; text-overflow: ellipsis; }
  .nothing { display: flex; align-items: center; width: 100%; padding: 0 12px; border: 1px dashed var(--border-strong); border-radius: var(--radius-lg); color: var(--muted); font-size: var(--fs-xs); }
  @keyframes ribbon-grow { from { transform: scaleX(0.04); opacity: 0; } to { transform: none; opacity: 1; } }
  @media (max-width: 640px) { .ribbon-row { grid-template-columns: minmax(0, 1fr); gap: 8px; } .measure { flex-direction: row; align-items: baseline; justify-content: space-between; } .ribbon { height: 38px; } }
  @media (prefers-reduced-motion: reduce) { .ribbon { animation: none; } .segment { transition: none; } }
</style>
