<script lang="ts" module>
  /** "12m 05s", "1h 02m"; `compact` keeps one unit: "45s", "12m", "1.5h". */
  export function formatElapsed(ms: number, compact = false): string {
    const seconds = Math.max(0, Math.floor(ms / 1000));
    const minutes = Math.floor(seconds / 60);
    const hours = Math.floor(minutes / 60);
    if (compact) {
      if (minutes === 0) return `${seconds}s`;
      if (hours === 0) return `${minutes}m`;
      return minutes >= 600 ? `${hours}h` : `${Math.floor(minutes / 6) / 10}h`;
    }
    if (minutes === 0) return `${seconds}s`;
    if (hours === 0) return `${minutes}m ${String(seconds % 60).padStart(2, "0")}s`;
    return `${hours}h ${String(minutes % 60).padStart(2, "0")}m`;
  }
</script>

<script lang="ts">
  import { surfaceVisibility } from "$lib/surface";
  // Live spans tick through direct DOM writes: one interval per visible timer,
  // zero Svelte updates per second. Settled spans show the recorded duration.
  let { start, duration, active, compact = false }: { start: number | null; duration: number; active: boolean; compact?: boolean } = $props();
  const visible = surfaceVisibility();
  let node = $state<HTMLSpanElement | null>(null);
  const empty = $derived(start === null && duration <= 0);

  $effect(() => {
    const el = node;
    if (!el) return;
    const since = start, recorded = duration, live = active, short = compact;
    const write = () => {
      const ms = live && since !== null ? Math.max(recorded, Date.now() - since) : recorded;
      const text = formatElapsed(ms, short);
      if (el.textContent !== text) el.textContent = text;
    };
    write();
    if (!live || since === null || !visible()) return;
    const id = setInterval(write, 1000);
    return () => clearInterval(id);
  });
</script>

{#if !empty}<span bind:this={node} class="elapsed"></span>{/if}
<style>
  .elapsed { font-variant-numeric: tabular-nums; white-space: nowrap; }
</style>
