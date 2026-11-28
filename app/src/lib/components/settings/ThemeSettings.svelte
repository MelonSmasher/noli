<script lang="ts">
  import { onDestroy } from "svelte";
  import { appearance, DEFAULT_THEME } from "$lib/appearance.svelte";
  import {
    installTheme, paletteFor, searchThemes, type OpenVsxHost, type Theme, type ThemeListing, type ThemeSort, type ThemeVariant,
  } from "@melonsmasher/noli-presentation/themes";
  import ChipMenu from "../ChipMenu.svelte";
  import Icon from "../Icon.svelte";
  import ThemePreview from "./ThemePreview.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";

  const SUGGESTIONS = ["Catppuccin", "Dracula", "Nord", "Tokyo Night", "GitHub", "Rosé Pine"];
  const SORTS: { value: ThemeSort; label: string }[] = [
    { value: "relevance", label: "Relevance" },
    { value: "downloadCount", label: "Downloads" },
    { value: "rating", label: "Rating" },
    { value: "timestamp", label: "Recently updated" },
  ];
  const downloads = new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 });
  /** The webview's own fetch (streamed, size-capped reads), timers and Web Crypto. */
  const openVsx: OpenVsxHost = {
    fetch: (url, init) => fetch(url, init),
    sha256: (bytes) => crypto.subtle.digest("SHA-256", bytes as Uint8Array<ArrayBuffer>),
    setTimeout: (run, ms) => setTimeout(run, ms),
    clearTimeout: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
  };

  let themeOpen = $state(false);
  let previewInstalled = $state(false);
  let styleOpen = $state(false);
  let sortOpen = $state(false);
  let query = $state("");
  let sort = $state<ThemeSort>("relevance");
  let results = $state<ThemeListing[] | null>(null);
  let searching = $state(false);
  let installing = $state<string | null>(null);
  let error = $state<string | null>(null);
  let installRequest: AbortController | null = null;
  let previewRequest: AbortController | null = null;
  let previewId = $state<string | null>(null);
  let previewTheme = $state<Theme | null>(null);
  let previewError = $state<string | null>(null);
  let previewLoading = $state(false);
  const previewCache = new Map<string, Theme>();
  onDestroy(() => { installRequest?.abort(); previewRequest?.abort(); });

  const styleLabel = $derived(appearance.choice.mode === "system" ? "System"
    : appearance.choice.mode === "day-night" ? "Day/Night" : appearance.variant.label);

  // Debounced search; a newer query aborts the one in flight.
  $effect(() => {
    const text = query.trim();
    const by = sort;
    if (!text) { results = null; error = null; searching = false; return; }
    const controller = new AbortController();
    const timer = setTimeout(async () => {
      searching = true;
      error = null;
      try {
        const found = await searchThemes(openVsx, text, by, controller.signal);
        if (controller.signal.aborted) return;
        results = found;
      } catch (cause) {
        if (controller.signal.aborted) return;
        results = null;
        error = cause instanceof Error ? cause.message : "Open VSX search failed.";
      }
      searching = false;
    }, 350);
    return () => { clearTimeout(timer); controller.abort(); searching = false; };
  });

  async function install(listing: ThemeListing) {
    const controller = new AbortController();
    installRequest = controller;
    installing = listing.id;
    error = null;
    try {
      const theme = await installTheme(openVsx, listing, controller.signal);
      if (!controller.signal.aborted) appearance.install(theme);
    } catch (cause) {
      if (!controller.signal.aborted) error = cause instanceof Error ? cause.message : "That theme could not be installed.";
    }
    if (installRequest === controller) { installRequest = null; installing = null; }
  }

  function chooseStyle(style: "system" | "day-night" | ThemeVariant) {
    appearance.setStyle(style);
    styleOpen = false;
  }

  async function preview(listing: ThemeListing) {
    previewRequest?.abort();
    previewTheme = null;
    previewError = null;
    previewLoading = false;
    if (previewId === listing.id) { previewId = null; return; }
    previewId = listing.id;
    const cached = appearance.themes.find((t) => t.id === listing.id && (t.id === DEFAULT_THEME || t.version === listing.version)) ?? previewCache.get(`${listing.id}@${listing.version}`);
    if (cached) { previewTheme = cached; return; }
    const controller = new AbortController();
    previewRequest = controller;
    previewLoading = true;
    try {
      const theme = await installTheme(openVsx, listing, controller.signal);
      if (controller.signal.aborted) return;
      previewCache.set(`${listing.id}@${listing.version}`, theme);
      previewTheme = theme;
    } catch (cause) {
      if (!controller.signal.aborted) previewError = cause instanceof Error ? cause.message : "Preview could not be loaded.";
    } finally {
      if (previewRequest === controller) { previewRequest = null; previewLoading = false; }
    }
  }

  function applyPreview(theme: Theme, variant: ThemeVariant) {
    if (!appearance.themes.some((t) => t.id === theme.id && t.version === theme.version)) appearance.install(theme);
    else appearance.useTheme(theme.id);
    appearance.setStyle(variant);
    previewId = null;
  }
</script>

{#snippet swatch(variant: ThemeVariant, size = 18)}
  {@const p = paletteFor(variant)}
  <span class="swatch" style:width="{size}px" style:height="{size}px" style:background={p["--bg"]} style:border-color={p["--border-strong"]}>
    <span style:background={p["--panel"]}></span><span style:background={p["--accent"]}></span>
  </span>
{/snippet}

{#snippet themeSwatches(theme: Theme)}
  <span class="swatches">
    {#each theme.variants.slice(0, 4) as variant (variant.label)}{@render swatch(variant, 14)}{/each}
  </span>
{/snippet}

<SettingsSection id="theme" title="Theme" device>
  <div class="theme-layout"><div class="theme-controls">
  <SettingsRow id="theme-row" title="Theme" description="Any VS Code color theme. Evergruv ships with Noli." labelled={false}>
    {#snippet control()}
    <ChipMenu label="Theme" bind:open={themeOpen} width={300} align="end">
      {#snippet trigger()}
        {@render swatch(appearance.variant, 14)}
        <span class="chip-text">{appearance.theme.name}</span>
      {/snippet}
      <div class="options" role="listbox" aria-label="Installed themes">
        {#each appearance.themes as theme (theme.id)}
          <div class="option-row">
            <button type="button" role="option" class="option tall menu-option" aria-selected={theme.id === appearance.theme.id}
              onclick={() => { appearance.useTheme(theme.id); themeOpen = false; }}>
              {@render themeSwatches(theme)}
              <span class="option-main"><strong>{theme.name}</strong><small>{theme.publisher} · {theme.variants.length} {theme.variants.length === 1 ? "style" : "styles"}</small></span>
              <span class="tick"><Icon name="check" size={12} /></span>
            </button>
            {#if theme.id !== DEFAULT_THEME}
              <button type="button" class="remove" aria-label={`Remove ${theme.name}`} data-tooltip="Remove" onclick={() => appearance.remove(theme.id)}><Icon name="x" size={12} /></button>
            {/if}
          </div>
        {/each}
      </div>
    </ChipMenu>
    {/snippet}
  </SettingsRow>
  <SettingsRow id="theme-style" title="Style" description="System follows your OS. Day/Night follows daylight estimated from your time zone." labelled={false}>
    {#snippet control()}
    <ChipMenu label="Style" bind:open={styleOpen} width={330} align="end">
      {#snippet trigger()}
        <Icon name={appearance.choice.mode === "system" ? "monitor" : appearance.appearance === "dark" ? "moon" : "sun"} size={13} />
        <span class="chip-text">{styleLabel}</span>
      {/snippet}
      <div class="options" role="listbox" aria-label="Style">
        <button type="button" role="option" class="option tall menu-option" aria-selected={appearance.choice.mode === "system"} onclick={() => chooseStyle("system")}>
          <Icon name="monitor" size={15} />
          <span class="option-main"><strong>System</strong><small>{appearance.slots.light.label} · {appearance.slots.dark.label}</small></span>
          <span class="tick"><Icon name="check" size={12} /></span>
        </button>
        <button type="button" role="option" class="option tall menu-option" aria-selected={appearance.choice.mode === "day-night"} onclick={() => chooseStyle("day-night")}>
          <Icon name="sun" size={15} />
          <span class="option-main"><strong>Day/Night</strong><small>{appearance.daylightDescription}</small></span>
          <span class="tick"><Icon name="check" size={12} /></span>
        </button>
        {#each ["dark", "light"] as const as group (group)}
          {@const variants = appearance.theme.variants.filter((v) => v.appearance === group)}
          {#if variants.length}
            <div class="menu-group">{group}</div>
            {#each variants as variant (variant.label)}
              <button type="button" role="option" class="option menu-option" aria-selected={appearance.choice.mode === group && appearance.variant === variant} onclick={() => chooseStyle(variant)}>
                {@render swatch(variant)}
                <span class="option-main">{variant.label}</span>
                <Icon name={group === "dark" ? "moon" : "sun"} size={12} />
                <span class="tick"><Icon name="check" size={12} /></span>
              </button>
            {/each}
          {/if}
        {/each}
      </div>
    </ChipMenu>
    {/snippet}
  </SettingsRow>
  </div>
  <div class="live-preview" role="group" aria-label="Live appearance preview" style={Object.entries(paletteFor(appearance.variant)).map(([key, value]) => `${key}:${value}`).join(";")}>
    <strong>Live preview · Sample conversation</strong>
    <p class="preview-prompt">Make this action clearer.</p>
    <p>The new name makes the action clearer:</p>
    <pre><span>− Run</span>{"\n"}<span>+ Review changes</span></pre>
  </div></div>
  <details class="installed-preview" bind:open={previewInstalled}>
    <summary>Preview other installed styles before applying</summary>
    {#if previewInstalled}
      {#key appearance.theme.id}<ThemePreview theme={appearance.theme} initial={appearance.variant} onapply={chooseStyle} />{/key}
    {/if}
  </details>
</SettingsSection>

<SettingsSection id="open-vsx-themes" title="Find themes on Open VSX" variant="plain">
<details class="theme-library"><summary>Browse theme library</summary>
<div class="market">
  <div class="search-bar">
    <label class="search">
      {#if searching}<span class="spinner sm"></span>{:else}<Icon name="search" size={14} />{/if}
      <input type="search" bind:value={query} placeholder="Search VS Code themes…" aria-label="Search Open VSX themes" autocomplete="off" />
    </label>
    <ChipMenu label="Sort themes" bind:open={sortOpen} width={190} align="end">
      {#snippet trigger()}<Icon name="sort" size={13} /><span class="chip-text">{SORTS.find((s) => s.value === sort)?.label}</span>{/snippet}
      <div class="options" role="listbox" aria-label="Sort">
        {#each SORTS as option (option.value)}
          <button type="button" role="option" class="option menu-option" aria-selected={sort === option.value} onclick={() => { sort = option.value; sortOpen = false; }}>
            <span class="option-main">{option.label}</span><span class="tick"><Icon name="check" size={12} /></span>
          </button>
        {/each}
      </div>
    </ChipMenu>
  </div>
  <div class="suggestions">
    {#each SUGGESTIONS as suggestion (suggestion)}
      <button type="button" class="suggestion" class:on={query === suggestion} onclick={() => (query = suggestion)}>{suggestion}</button>
    {/each}
  </div>

  <div class="visually-hidden" role="status">{searching ? "Searching themes…" : results ? `${results.length} themes found` : ""}</div>
  {#if error}<p class="error" role="alert"><Icon name="warn" size={12} />{error}</p>{/if}

  {#if results}
    {#if results.length === 0}
      <p class="none">No open-source color themes match “{query.trim()}”.</p>
    {:else}
      <div class="results">
        {#each results as listing (listing.id)}
          {@const installed = appearance.installed.find((t) => t.id === listing.id)}
          {@const current = installed?.version === listing.version || listing.id === DEFAULT_THEME}
          <article class="card">
            <div class="card-head">
              {#if listing.icon}<img src={listing.icon} alt="" width="32" height="32" loading="lazy" />{:else}<span class="placeholder"><Icon name="palette" size={16} /></span>{/if}
              <div class="card-title"><strong data-tooltip={listing.name}>{listing.name}</strong><small>{listing.publisher} · {downloads.format(listing.downloads)} downloads</small></div>
            </div>
            <p class="description">{listing.description || "A VS Code color theme."}</p>
            <div class="card-foot">
              <span class="variants">{listing.variants.length} {listing.variants.length === 1 ? "style" : "styles"}</span>
              <button type="button" class="preview-toggle" aria-label={`Preview ${listing.name}`} aria-expanded={previewId === listing.id} onclick={() => preview(listing)}>
                <Icon name="palette" size={12} />Preview
              </button>
              {#if current}
                <button type="button" class="btn sm" disabled={appearance.theme.id === listing.id} onclick={() => appearance.useTheme(listing.id)}>
                  {#if appearance.theme.id === listing.id}<Icon name="check" size={12} />In use{:else}Use{/if}
                </button>
              {:else}
                <button type="button" class="btn sm" disabled={installing !== null} onclick={() => install(listing)}>
                  {#if installing === listing.id}<span class="spinner sm"></span>Installing…{:else}<Icon name={installed ? "refresh" : "download"} size={12} />{installed ? "Update" : "Install"}{/if}
                </button>
              {/if}
            </div>
            {#if previewId === listing.id}
              <div class="card-preview">
                {#if previewLoading}<SettingsLoading label="Loading preview…" />
                {:else if previewError}<p class="error" role="alert">{previewError}</p><button type="button" class="btn sm" onclick={() => { previewId = null; void preview(listing); }}>Retry</button>
                {:else if previewTheme}
                  <ThemePreview theme={previewTheme} onapply={(variant) => previewTheme && applyPreview(previewTheme, variant)} />
                {/if}
              </div>
            {/if}
          </article>
        {/each}
      </div>
    {/if}
  {/if}
</div>
</details>
</SettingsSection>

<style>
  .theme-layout { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, .8fr); align-items: start; gap: 16px; padding-right: 16px; }
  .installed-preview { padding: 0 16px 12px; }
  .installed-preview summary { margin-block: 8px; cursor: pointer; color: var(--muted); }
  .theme-controls > :global([data-slot="settings-row"] + [data-slot="settings-row"]) { border-top: 1px solid var(--border); }
  .live-preview { min-width: 0; margin: 12px 0; padding: 12px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--bg); color: var(--text); font-size: var(--fs-sm); }
  .live-preview p { margin: 8px 0; }
  .preview-prompt, pre { padding: 8px; border-radius: var(--radius); background: var(--panel); }
  .live-preview pre { margin: 0; white-space: pre-wrap; }
  .live-preview pre span:first-child { color: var(--bad); }
  .live-preview pre span:last-child { color: var(--ok); }
  .theme-library > summary { cursor: pointer; padding: 10px 16px; }
  @media (max-width: 800px) { .theme-layout { grid-template-columns: minmax(0, 1fr); padding-right: 0; gap: 0; } .live-preview { margin-inline: 16px; } }
  .chip-text { overflow: hidden; text-overflow: ellipsis; max-width: 200px; }
  .swatch { position: relative; display: inline-flex; flex-shrink: 0; overflow: hidden; border: 1px solid; border-radius: 4px; }
  .swatch span:first-child { position: absolute; inset: 0 auto 0 0; width: 35%; }
  .swatch span:last-child { position: absolute; right: 22%; bottom: 22%; width: 30%; height: 30%; border-radius: 50%; }
  .swatches { display: inline-flex; flex-shrink: 0; }
  .swatches > :global(.swatch + .swatch) { margin-left: -5px; }
  .options { max-height: min(340px, 50dvh); overflow: auto; }
  .menu-group { padding: 8px 8px 3px; color: var(--faint); font-size: 10px; letter-spacing: .06em; text-transform: uppercase; }
  .option-row { display: flex; align-items: center; gap: 2px; }
  .option { display: flex; align-items: center; gap: 9px; width: 100%; min-height: 30px; padding: 4px 8px; border: 0; background: transparent; text-align: left; font-size: var(--fs-sm); }
  .option.tall { padding: 7px 8px; }
  .option-main { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .option-main strong { display: block; font-weight: 500; overflow: hidden; text-overflow: ellipsis; }
  .option-main small { display: block; color: var(--muted); font-size: var(--fs-xs); overflow: hidden; text-overflow: ellipsis; }
  .option :global(.icon) { color: var(--muted); }
  .tick { display: inline-flex; color: var(--accent); visibility: hidden; }
  .option[aria-selected="true"] .tick { visibility: visible; }
  .remove { display: grid; place-items: center; flex-shrink: 0; width: 24px; height: 24px; border: 0; border-radius: 6px; background: transparent; color: var(--faint); opacity: 0; }
  .option-row:hover .remove, .remove:focus-visible { opacity: 1; }
  .remove:hover { background: var(--bad-soft); color: var(--bad); }
  .market { min-width: 0; }
  .search-bar { display: flex; gap: 8px; align-items: center; }
  .search { display: flex; flex: 1; align-items: center; gap: 8px; height: 32px; padding: 0 10px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); color: var(--faint); }
  .search:focus-within { border-color: var(--border-strong); color: var(--text-2); }
  .search input { flex: 1; min-width: 0; height: 100%; border: 0; outline: none; background: transparent; color: var(--text); font-size: var(--fs-sm); }
  .suggestions { display: flex; flex-wrap: wrap; gap: 4px; margin: 8px 0 12px; }
  .suggestion { height: 22px; padding: 0 8px; border: 1px solid transparent; border-radius: 999px; background: transparent; color: var(--muted); font-size: var(--fs-xs); }
  .suggestion:hover { background: var(--panel-hover); color: var(--text); }
  .suggestion.on { border-color: var(--border-strong); color: var(--text); }
  .error { display: flex; align-items: center; gap: 7px; margin: 0 0 12px; color: var(--bad); font-size: var(--fs-xs); }
  .none { padding: 24px; border: 1px dashed var(--border); border-radius: var(--radius-lg); color: var(--faint); font-size: var(--fs-sm); text-align: center; }
  .results { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); align-items: start; gap: 8px; }
  .card { display: flex; flex-direction: column; gap: 8px; min-width: 0; padding: 12px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--panel); transition: border-color 100ms ease; }
  .card:hover { border-color: var(--border-strong); }
  .card-head { display: flex; gap: 10px; align-items: center; min-width: 0; }
  .card-head img, .placeholder { flex-shrink: 0; width: 32px; height: 32px; border-radius: 7px; object-fit: cover; }
  .placeholder { display: grid; place-items: center; background: var(--panel-active); color: var(--muted); }
  .card-title { display: flex; flex-direction: column; min-width: 0; }
  .card-title strong, .card-title small { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .card-title strong { font-size: var(--fs-sm); font-weight: 500; }
  .card-title small { color: var(--muted); font-size: var(--fs-xs); }
  .description { display: -webkit-box; min-height: 2lh; margin: 0; overflow: hidden; color: var(--muted); font-size: var(--fs-xs); line-height: 1.4; -webkit-line-clamp: 2; line-clamp: 2; -webkit-box-orient: vertical; }
  .card-foot { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-top: auto; }
  .variants { color: var(--faint); font-size: var(--fs-xs); }
  .card-foot .btn { gap: 5px; }
  .preview-toggle { display: inline-flex; align-items: center; gap: 5px; padding: 4px 6px; border: 0; border-radius: 5px; background: transparent; color: var(--muted); font-size: var(--fs-xs); }
  .preview-toggle:hover, .preview-toggle[aria-expanded="true"] { background: var(--panel-hover); color: var(--text); }
  .card-preview { padding-top: 10px; border-top: 1px solid var(--border); }
</style>
