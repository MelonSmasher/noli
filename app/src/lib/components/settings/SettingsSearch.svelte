<script lang="ts">
  import { onMount, tick } from "svelte";
  import { isSearchShortcut, searchKey, searchSettings, sectionLabel, type SettingsSearchItem } from "$lib/settings-search";
  import { SETTINGS_SECTIONS } from "$lib/settings-sections";
  import Icon from "../Icon.svelte";

  // Settings search in the nav, after T3 Code's SettingsSidebarNav: `/` or ⌘F focuses it, arrows
  // move through results, Enter opens one, Escape clears, then leaves the box.
  let { query = $bindable(""), onchoose }: { query?: string; onchoose: (item: SettingsSearchItem) => void } = $props();
  let input = $state<HTMLInputElement | null>(null);
  let active = $state(0);
  let focused = $state(false);
  const results = $derived(searchSettings(query));
  const searching = $derived(query.trim().length > 0);
  const icons = Object.fromEntries(SETTINGS_SECTIONS.map(section => [section.id, section.icon]));

  $effect(() => { query; active = 0; });
  $effect(() => { if (searching) document.getElementById(`settings-search-result-${active}`)?.scrollIntoView({ block: "nearest" }); });

  function choose(item: SettingsSearchItem) {
    query = "";
    input?.blur();
    onchoose(item);
  }
  function onkeydown(event: KeyboardEvent) {
    const next = searchKey(event.key, query, active, results.length);
    if (next.action === "none") return;
    event.preventDefault();
    // Escape belongs to the box, not the page handler that would leave Settings.
    event.stopPropagation();
    active = next.active;
    if (next.action === "clear") query = "";
    else if (next.action === "leave") input?.blur();
    else if (next.action === "choose") { const result = results[active]; if (result) choose(result); }
  }
  onMount(() => {
    const shortcut = (event: KeyboardEvent) => {
      // Window capture runs before the tooltip layer's document-level Escape, so a tooltip left
      // over from the nav cannot take the key meant for the search box.
      if (event.target === input) { onkeydown(event); return; }
      if (!isSearchShortcut(event)) return;
      event.preventDefault();
      input?.focus();
      input?.select();
    };
    window.addEventListener("keydown", shortcut, true);
    return () => window.removeEventListener("keydown", shortcut, true);
  });
</script>

<div class="settings-search" class:open={focused || searching}>
  <label class="box">
    <Icon name="search" size={14} />
    <input bind:this={input} type="search" bind:value={query} placeholder="Search settings" aria-label="Search settings" autocomplete="off" spellcheck="false"
      role="combobox" aria-autocomplete="list" aria-expanded={searching && results.length > 0} aria-controls={searching && results.length ? "settings-search-results" : undefined}
      aria-activedescendant={searching && results[active] ? `settings-search-result-${active}` : undefined}
      onfocus={() => (focused = true)} onblur={() => (focused = false)} />
    {#if searching}
      <button class="clear" type="button" aria-label="Clear settings search" data-tooltip="Clear" onmousedown={event => event.preventDefault()} onclick={() => { query = ""; void tick().then(() => input?.focus()); }}><Icon name="x" size={12} /></button>
    {:else}
      <kbd aria-hidden="true">/</kbd>
    {/if}
  </label>
  {#if searching}
    {#if results.length}
      <ul id="settings-search-results" class="results" role="listbox" aria-label="Settings search results">
        {#each results as result, index (result.id)}
          <!-- Options are chosen through the combobox's keys; the pointer only previews and clicks. -->
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <li id={`settings-search-result-${index}`} class="result" class:active={index === active} role="option" aria-selected={index === active}
            onmousemove={() => (active = index)} onmousedown={event => event.preventDefault()} onclick={() => choose(result)}>
            <Icon name={icons[result.section]!} size={13} />
            <span class="text"><span class="title">{result.title}</span><span class="where">{sectionLabel(result.section)}</span></span>
          </li>
        {/each}
      </ul>
    {:else}
      <p class="none" role="status">No settings found</p>
    {/if}
  {/if}
</div>

<style>
  .settings-search { display: flex; flex-direction: column; gap: 6px; }
  .box { display: flex; align-items: center; gap: 8px; height: 30px; padding: 0 8px 0 10px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--bg); color: var(--muted); cursor: text; }
  .box:focus-within { border-color: var(--border-strong); color: var(--text-2); }
  input { flex: 1; min-width: 0; height: 100%; padding: 0; border: 0; outline: none; background: transparent; color: var(--text); font-size: var(--fs-sm); }
  input::-webkit-search-cancel-button { display: none; }
  kbd { padding: 0 5px; border: 1px solid var(--border); border-radius: var(--radius-sm); color: var(--faint); font: 500 var(--fs-xs) / 16px var(--font); }
  .clear { display: grid; place-items: center; width: 18px; height: 18px; padding: 0; border: 0; border-radius: var(--radius-sm); background: transparent; color: var(--muted); }
  .clear:hover { background: var(--panel-hover); color: var(--text); }
  .results { display: flex; flex-direction: column; gap: 2px; margin: 0; padding: 0; list-style: none; }
  .result { display: flex; align-items: flex-start; gap: 9px; padding: 6px 10px; border-radius: var(--radius-lg); color: var(--text-2); cursor: pointer; }
  .result :global(.icon) { margin-top: 2px; color: var(--muted); }
  .result.active { background: var(--panel-active); color: var(--text); }
  .text { display: flex; flex-direction: column; min-width: 0; }
  .title, .where { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .title { font-size: var(--fs-sm); }
  .where { color: var(--muted); font-size: var(--fs-xs); }
  .none { margin: 0; padding: 16px 8px; color: var(--muted); font-size: var(--fs-xs); text-align: center; }
  @media (max-width: 640px) {
    .box { min-height: 44px; }
    .results { max-height: min(44dvh, 320px); overflow-y: auto; overscroll-behavior: contain; }
    .result { min-height: 44px; }
  }
</style>
