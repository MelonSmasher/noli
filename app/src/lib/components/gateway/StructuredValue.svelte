<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import StructuredValue from "./StructuredValue.svelte";
  let { value, onchange, label, disabled = false, depth = 0 }: { value: unknown; onchange: (value: unknown) => void; label: string; disabled?: boolean; depth?: number } = $props();
  let newKey = $state("");
  let kind = $state("string");
  const record = $derived(value !== null && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : null);
  function addField() {
    if (!record || !newKey.trim() || Object.hasOwn(record, newKey.trim())) return;
    const initial: Record<string, unknown> = { string: "", number: 0, boolean: false, list: [], object: {} };
    onchange({ ...record, [newKey.trim()]: initial[kind] });
    newKey = "";
  }
</script>
{#if typeof value === "boolean"}<label class="check"><input type="checkbox" role="switch" checked={value} {disabled} onchange={event => onchange(event.currentTarget.checked)} />{label}</label>
{:else if typeof value === "number"}<label>{label}<input class="input" type="number" value={value} {disabled} onchange={event => { const number = Number(event.currentTarget.value); if (event.currentTarget.value.trim() && Number.isFinite(number)) onchange(number); }} /></label>
{:else if typeof value === "string" || value == null}<label>{label}<input class="input" value={value == null ? "" : String(value)} {disabled} onchange={event => onchange(event.currentTarget.value)} /></label>
{:else if Array.isArray(value)}
  <div class="compound"><span class="caption">{label}</span>{#each value as item, index}<div class="entry"><StructuredValue value={item} label={`Item ${index + 1}`} {disabled} depth={depth + 1} onchange={next => onchange(value.map((current, i) => i === index ? next : current))} /><button class="btn ghost sm" type="button" {disabled} aria-label={`Remove ${label} item ${index + 1}`} onclick={() => onchange(value.filter((_, i) => i !== index))}>Remove</button></div>{/each}<button class="btn ghost sm" type="button" {disabled} onclick={() => onchange([...value, ""])}>Add item</button></div>
{:else if record}
  <div class="compound"><span class="caption">{label}</span>{#each Object.entries(record) as [key, item] (key)}<div class="entry"><StructuredValue value={item} label={key} {disabled} depth={depth + 1} onchange={next => onchange({ ...record, [key]: next })} /><button class="btn ghost sm" type="button" {disabled} aria-label={`Remove ${key}`} onclick={() => { const { [key]: removed, ...remaining } = record!; onchange(remaining); }}>Remove</button></div>{/each}
    <div class="new-field"><input class="input" aria-label={`New field in ${label}`} bind:value={newKey} placeholder="Field name" {disabled} /><select use:styledSelect class="select" aria-label={`New field type in ${label}`} bind:value={kind} {disabled}><option value="string">Text</option><option value="number">Number</option><option value="boolean">Toggle</option><option value="list">List</option><option value="object">Fields</option></select><button class="btn ghost sm" type="button" disabled={disabled || !newKey.trim() || Object.hasOwn(record, newKey.trim())} onclick={addField}>Add field</button></div>
  </div>
{/if}
<style>
  label, .compound { display: flex; flex-direction: column; gap: 6px; color: var(--muted); font-size: var(--fs-xs); min-width: 0; flex: 1; }
  .check { flex-direction: row; align-items: center; color: var(--text); } .entry { display: flex; gap: 10px; align-items: end; padding: 8px 0; } .entry > button { flex-shrink: 0; }
  .compound { padding: 8px 0 8px 12px; border-left: 1px solid var(--border); } .caption { color: var(--text); font-weight: 500; }
  .new-field { display: flex; gap: 8px; align-items: center; margin-top: 8px; } .new-field input { flex: 1; min-width: 0; } .new-field select, .new-field :global(.styled-select-trigger) { width: 100px; }
  @media (max-width: 600px) { .new-field { flex-wrap: wrap; } }
</style>
