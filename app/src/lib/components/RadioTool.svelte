<script lang="ts">
  import { onMount } from "svelte";
  import { openLink } from "$lib/api";
  import Icon from "./Icon.svelte";
  import { surfaceVisibility } from "$lib/surface";
  import { openEscapeLayer } from "$lib/escape-layers";
  import { PRESETS, searchStations, uniqueStations, sameStation, brailleTrace, fetchJson, trackCredit, resolveArtist, type Station } from "@melonsmasher/noli-presentation/radio";
  import { artistLookup, radioNetwork } from "$lib/radio/player";
  import { radio, radioStorage } from "$lib/radio/radio.svelte";

  const FLAT_WAVE = brailleTrace(Array(72).fill(0)).join("");
  const FLAT_MINI = brailleTrace(Array(12).fill(0), 1).join("");
  const ARTIST_TTL_MS = 86_400_000;
  const labels: Record<string, string> = { paused: "Paused", connecting: "Connecting…", live: "Live", error: "Stream unavailable — try again or choose another station", "audio-unavailable": "Audio output unavailable. Start your audio service and try again.", elsewhere: "Paused — playing in another window" };

  // The inbox rail stays mounted (hidden) behind Settings; only a shown rail animates or keeps its picker open.
  const surface = surfaceVisibility();
  const shown = $derived(surface());
  const live = $derived(radio.status === "live");
  let expanded = $state(false);
  let widget = $state<HTMLDivElement | null>(null);
  let trigger = $state<HTMLButtonElement | null>(null);
  // Fixed-position: rails clip their overflow. Opens toward the roomier side of the button.
  let place = $state<{ left: number; top: number | null; bottom: number | null; room: number }>({ left: 0, top: null, bottom: null, room: 0 });
  let query = $state("");
  let remote = $state<Station[]>([]);
  let searching = $state(false);
  let searchError = $state(false);
  let credit = $state({ artist: "", title: "" });
  let artistUrl = $state<string | null>(null);
  let traces = $state<string[]>(["", "", ""]);
  let compact = $state(FLAT_MINI);
  const items = $derived(uniqueStations([...radio.favorites, ...PRESETS, ...remote]).filter((s: Station) => [s.name, s.description, s.provider].some(v => v?.toLowerCase().includes(query.trim().toLowerCase()))));

  onMount(() => radio.connect());
  $effect(() => {
    if (!shown) { expanded = false; return; }
    return radio.show();
  });
  $effect(() => { if (!radio.enabled) expanded = false; });
  function toggle() {
    if (expanded || !trigger) { expanded = false; return; }
    const rect = trigger.getBoundingClientRect();
    const gap = 6, margin = 8, width = Math.min(334, innerWidth - 24);
    const above = rect.top - gap - margin, below = innerHeight - rect.bottom - gap - margin;
    const left = Math.max(margin, Math.min(rect.left, innerWidth - width - margin));
    place = above >= below
      ? { left, top: null, bottom: innerHeight - rect.top + gap, room: above }
      : { left, top: rect.bottom + gap, bottom: null, room: below };
    expanded = true;
  }
  function close() {
    expanded = false;
    trigger?.focus();
  }
  $effect(() => {
    if (!expanded) return;
    // Escape closes only the picker, whatever has focus (a click may leave it in the composer).
    const releaseEscape = openEscapeLayer(close);
    const outside = (event: PointerEvent) => {
      if (widget && event.target instanceof Node && !widget.contains(event.target)) expanded = false;
    };
    document.addEventListener("pointerdown", outside, true);
    return () => { releaseEscape(); document.removeEventListener("pointerdown", outside, true); };
  });
  $effect(() => {
    const text = query.trim();
    remote = []; searchError = false; searching = false;
    if (!radio.enabled || !expanded || text.length < 2) return;
    const controller = new AbortController();
    searching = true;
    const timer = setTimeout(() => { searchStations(text, controller.signal, radioNetwork).then((rows: Station[]) => { remote = rows; }).catch(() => { if (!controller.signal.aborted) searchError = true; }).finally(() => { if (!controller.signal.aborted) searching = false; }); }, 350);
    return () => { clearTimeout(timer); controller.abort(); };
  });
  function cachedArtist(value: unknown): { at: number; href: string | null } | null {
    if (!value || typeof value !== "object" || !("at" in value) || !("href" in value)) return null;
    const { at, href } = value;
    return typeof at === "number" && (href === null || typeof href === "string") ? { at, href } : null;
  }
  $effect(() => {
    credit = { artist: "", title: "" }; artistUrl = null;
    if (!radio.enabled || !expanded || !shown || !radio.pageVisible || !live) return;
    const stream = new URL(radio.station.url);
    const endpoint = stream.hostname === "stream.nightride.fm" ? "https://stream.nightride.fm/status-json.xsl" : stream.hostname === "media01.gamingnow.net" ? "https://media01.gamingnow.net:8010/status-json.xsl" : null;
    if (!endpoint) return;
    const controller = new AbortController();
    const update = async () => {
      try {
        const data = await fetchJson(endpoint, controller.signal, radioNetwork) as { icestats?: { source?: unknown } };
        if (controller.signal.aborted) return;
        const sources = data.icestats?.source;
        const source = (Array.isArray(sources) ? sources : sources ? [sources] : []).find((s: unknown) => !!s && typeof s === "object" && "listenurl" in s && typeof s.listenurl === "string" && s.listenurl.endsWith(stream.pathname));
        const next = trackCredit(source); credit = next; artistUrl = null;
        if (next.artist) {
          const cached = cachedArtist(radioStorage.get(`artist.${next.artist}`, null));
          const href = cached && Date.now() - cached.at < ARTIST_TTL_MS ? cached.href : await resolveArtist(next.artist, controller.signal, artistLookup(radioStorage));
          if (!controller.signal.aborted) { artistUrl = href; radioStorage.set(`artist.${next.artist}`, { at: Date.now(), href }); }
        }
      } catch { /* Metadata is optional; playback remains authoritative. */ }
    };
    void update(); const timer = setInterval(update, 25000);
    return () => { controller.abort(); clearInterval(timer); };
  });
  $effect(() => {
    const player = radio.player; const meter = radio.mode;
    const showPicker = expanded; const draw = shown && radio.drawing && live;
    void radio.station.url;
    compact = FLAT_MINI;
    if (showPicker) traces = ["", "", FLAT_WAVE];
    if (!player || !draw || meter === "activity") return;
    const timer = setInterval(() => {
      if (player.refreshSampleFreshness() !== "fresh" && player.sampleFreshness.get() !== "waiting") return;
      if (showPicker) traces = [traces[1]!, traces[2]!, brailleTrace(player.waveform(72)).join("")];
      compact = brailleTrace(player.waveform(12), 1).join("");
    }, 84);
    return () => clearInterval(timer);
  });
  function external(url: string) { void openLink(url).catch(() => { window.open(url, "_blank", "noopener,noreferrer"); }); }
</script>

<svelte:window onresize={() => { expanded = false; }} />
{#if radio.enabled && radio.player}
  {@const player = radio.player}
  <div class="radio-widget" bind:this={widget}>
    <button bind:this={trigger} class="sidebar-tool radio-tool" class:live type="button" aria-label={live ? "Radio, playing" : "Radio"} aria-expanded={expanded}
      data-tooltip={expanded ? "Close radio (Esc)" : live ? [`Radio: ${radio.station.name}`, radio.freshnessLabel].filter(Boolean).join("\n") : "Radio"} onclick={toggle}>
      {#if live}<span class="mini" aria-hidden="true">{radio.freshness === "stale" ? "LATE" : radio.freshness === "unavailable" || radio.mode === "activity" ? "LIVE" : compact}</span>{:else}<Icon name="radio" />{/if}
    </button>
    {#if expanded}
      <section class="picker menu-surface" aria-label="Radio station picker" style:left={`${place.left}px`} style:top={place.top === null ? null : `${place.top}px`} style:bottom={place.bottom === null ? null : `${place.bottom}px`} style:max-height={`${place.room}px`}>
        <div class="heading"><strong>Radio</strong><button type="button" aria-label="Close radio picker" onclick={close}>×</button></div>
        <input aria-label="Find a station" placeholder="Find a station…" bind:value={query} />
        <div class="stations">
          {#each items as item (item.id)}
            <div class="station" class:selected={sameStation(item, radio.station)}>
              <button type="button" class="station-name menu-option" class:selected={sameStation(item, radio.station)} aria-label={`Play station: ${item.name}`} onclick={() => sameStation(item, radio.station) ? player.toggle() : player.play(item)}><span>{item.name}</span><small>{item.provider}</small></button>
              <button type="button" aria-label={`Pin station: ${item.name}`} aria-pressed={radio.favorites.some(s => sameStation(s, item))} onclick={() => player.favorite(item)}>⌖</button>
            </div>
          {/each}
          {#if searching}<p role="status">Searching stations…</p>{:else if searchError}<p role="status">Station search is unavailable. Presets still work.</p>{:else if !items.length}<p>No stations found.</p>{/if}
        </div>
        <div class="wave" aria-hidden="true">{#each traces as trace, i}<span class:older={i === 0} class:previous={i === 1}>{#each [...trace] as cell}<b>{cell}</b>{/each}</span>{/each}</div>
        <p class="status" role="status" data-tooltip={live && radio.freshnessLabel ? radio.freshnessLabel : undefined}>{#if live && radio.freshnessLabel}{radio.freshnessLabel}{:else}{#if credit.artist}{#if artistUrl}<button type="button" onclick={() => external(artistUrl!)}>{credit.artist} ↗</button>{:else}{credit.artist}{/if} — {/if}{credit.title || labels[radio.status]}{/if}</p>
        <div class="transport">
          <button type="button" aria-label={radio.active ? "Pause radio" : "Play radio"} onclick={() => player.toggle()}>{radio.active ? "Ⅱ" : "▶"}</button>
          <button type="button" aria-label="Next station" onclick={() => player.next()}>»</button>
          <button type="button" aria-label={radio.volume ? "Mute radio" : "Unmute radio"} onclick={() => player.mute()}>{radio.volume ? "Mute" : "Unmute"}</button>
          <input aria-label="Radio volume" type="range" min="0" max="100" value={radio.volume} oninput={e => player.setVolume(Number(e.currentTarget.value))} />
          {#if radio.station.homepage}<button type="button" aria-label="Visit station website" onclick={() => external(radio.station.homepage!)}>↗</button>{/if}
        </div>
        <small>Search powered by Radio Browser</small>
      </section>
    {/if}
  </div>
{/if}

<style>
  .radio-widget { display: flex; }
  /* Playback swaps the glyph for a waveform, so the button grows to fit it. */
  .radio-tool.live { width: auto; min-width: 28px; padding: 0 6px; color: var(--accent); }
  .mini { font: 600 12px monospace; width: 44px; overflow: hidden; white-space: nowrap; }
  .picker { position: fixed; z-index: 100; box-sizing: border-box; width: 334px; max-width: calc(100vw - 24px); height: 430px; display: flex; flex-direction: column; padding: 12px; font-size: 11px; }
  .picker > * { flex-shrink: 0; }
  .picker button { border: 0; background: transparent; color: inherit; padding: 3px 6px; cursor: pointer; font-size: 12px; }
  .picker button:not(.menu-option) { border-radius: var(--radius-sm); }
  .picker button:hover { background: var(--panel-hover); color: var(--text); }
  .picker button:focus-visible { outline: 1px solid var(--accent); }
  .selected, [aria-pressed="true"] { color: var(--accent); }
  .heading, .transport, .station { display: flex; align-items: center; gap: 6px; }
  .heading { justify-content: space-between; margin-bottom: 8px; }
  input:not([type="range"]) { width: 100%; box-sizing: border-box; background: var(--bg); color: var(--text); border: 1px solid var(--border); border-radius: 4px; padding: 6px; }
  .stations { flex: 1; min-height: 0; overflow: auto; scrollbar-gutter: stable; margin: 8px 0; }
  .station-name { flex: 1; text-align: left; min-width: 0; }
  .station-name span, small { display: block; }
  small { font-size: 10px; color: var(--muted); }
  .wave { height: 24px; position: relative; overflow: hidden; color: var(--accent); font: 12px/12px monospace; }
  .wave span { position: absolute; inset: 0; display: grid; grid-template-columns: repeat(36, minmax(0, 1fr)); grid-template-rows: repeat(2, 12px); }
  .wave b { font-weight: normal; text-align: center; min-width: 0; }
  .older { opacity: .12; } .previous { opacity: .28; }
  .status { height: 16px; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; margin: 6px 0; font-size: 11px; }
  .transport { margin: 8px 0; } input[type="range"] { width: 80px; accent-color: var(--accent); }
</style>
