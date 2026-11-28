<script lang="ts">
  let { label, value = $bindable(), max }: { label: string; value: number; max: number } = $props();
</script>
<label><span>{label}</span><span class="stepper">
  <button type="button" aria-label={`Decrease ${label.toLowerCase()}`} disabled={value <= 1} onclick={() => value = Math.max(1, value - 1)}>−</button>
  <input type="number" aria-label={label} min="1" {max} step="1" bind:value required />
  <button type="button" aria-label={`Increase ${label.toLowerCase()}`} disabled={value >= max} onclick={() => value = Math.min(max, value + 1)}>+</button>
</span></label>
<style>
  label { display: flex; align-items: center; justify-content: space-between; gap: 12px; font-size: var(--fs-sm); }
  .stepper { display: flex; align-items: center; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel-raised); flex-shrink: 0; overflow: hidden; }
  button { width: 30px; height: 34px; border: 0; background: transparent; color: var(--text); font: inherit; cursor: pointer; }
  button:hover:not(:disabled) { background: var(--accent-soft); color: var(--accent); }
  button:disabled { color: var(--muted); cursor: default; }
  input { width: 60px; min-width: 0; text-align: center; border: 0; background: transparent; color: var(--text); font: inherit; padding: 4px 0; appearance: textfield; }
  input::-webkit-inner-spin-button { appearance: none; }
  button:focus-visible, input:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
</style>
