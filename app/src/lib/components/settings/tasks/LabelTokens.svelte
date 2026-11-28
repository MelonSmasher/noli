<script lang="ts">
  import Icon from "../../Icon.svelte";
  import type { ForgeIssueFilterOption } from "@melonsmasher/noli-contracts";
  import Skeleton from "../../loading/Skeleton.svelte";

  let { label, values = $bindable(), suggestions, loading = false, more = false, onmore }: {
    label: string; values: string[]; suggestions: ForgeIssueFilterOption[];
    loading?: boolean; more?: boolean; onmore: () => void;
  } = $props();
  let query = $state("");
  let open = $state(false);
  let input = $state<HTMLInputElement>();
  const choices = $derived(suggestions.filter(value => !values.includes(value.name) && value.name.toLowerCase().includes(query.toLowerCase())));

  function add(value: string) {
    const name = value.trim();
    if (!name) return;
    if (!values.includes(name)) values = [...values, name];
    query = "";
    input?.focus();
  }
</script>

<div class="label-picker" onfocusout={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) open = false; }}>
  <label><span>{label}</span>
    <div class="tokens">
      {#each values as value (value)}
        <span class="token">{value}<button type="button" aria-label={`Remove ${value} from ${label.toLowerCase()}`} onclick={() => { values = values.filter(item => item !== value); }}><Icon name="x" size={12} /></button></span>
      {/each}
      <input bind:this={input} bind:value={query} aria-label={label} placeholder={values.length ? "Add another…" : "Choose labels…"} onfocus={() => open = true} onkeydown={event => {
        if (event.key === "Enter" && query.trim()) { event.preventDefault(); add(choices.find(value => value.name.toLowerCase() === query.toLowerCase())?.name ?? query); }
        if (event.key === "Escape") { event.preventDefault(); open = false; }
        if (event.key === "Backspace" && !query && values.length) values = values.slice(0, -1);
      }} />
    </div>
  </label>
  {#if open}
    <div class="suggestions menu-surface" aria-label={`${label} choices`}>
      {#each choices as choice (choice.id)}<button type="button" onclick={() => add(choice.name)}>{choice.name}{#if choice.description}<small>{choice.description}</small>{/if}</button>{/each}
      {#if query.trim() && !suggestions.some(value => value.name.toLowerCase() === query.trim().toLowerCase()) && !values.includes(query.trim())}<button type="button" onclick={() => add(query)}>Add “{query.trim()}”</button>{/if}
      {#if loading}<div class="loading-delay" aria-busy="true"><span class="sr-only" role="status">Loading labels…</span><Skeleton height="24px" /></div>{:else if more}<button class="more" type="button" onclick={onmore}>Load more labels</button>{:else if !choices.length && !query}<p>No more labels to choose.</p>{/if}
    </div>
  {/if}
</div>

<style>
  .label-picker { position: relative; min-width: 0; }
  label { display: grid; gap: 8px; font-size: var(--fs-sm); }
  .tokens { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; padding: 8px; min-height: 42px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel-raised); }
  .tokens:focus-within { border-color: var(--accent); outline: 2px solid color-mix(in srgb, var(--accent) 15%, transparent); }
  .token { display: inline-flex; align-items: center; gap: 5px; padding: 3px 6px 3px 9px; border-radius: var(--radius-sm); background: var(--accent-soft); color: var(--text); max-width: 100%; overflow-wrap: anywhere; }
  .token button { display: grid; place-items: center; padding: 2px; background: transparent; border: 0; color: inherit; cursor: pointer; }
  input { flex: 1; width: 90px; min-width: 90px; border: 0; background: transparent; color: var(--text); font: inherit; padding: 3px; outline: none; }
  .suggestions { position: absolute; top: calc(100% + 5px); left: 0; right: 0; z-index: 5; padding: 5px; max-height: 230px; overflow: auto; }
  .suggestions button { display: block; width: 100%; text-align: left; padding: 8px; border: 0; border-radius: var(--radius-sm); background: transparent; color: var(--text); font: inherit; cursor: pointer; overflow-wrap: anywhere; }
  .suggestions button:hover, .suggestions button:focus-visible { background: var(--panel-raised); }
  .suggestions small { display: block; color: var(--muted); margin-top: 2px; }
  .suggestions p { margin: 8px; color: var(--muted); font-size: var(--fs-xs); }
  .suggestions .more { color: var(--accent); }
  button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
</style>
