<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { onMount } from "svelte";
  import { dictation, type DictationPreferences } from "$lib/dictation.svelte";
  import Icon from "../Icon.svelte";
  import { store } from "$lib/store.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";

  let microphones = $state<string[]>([]);
  let listingMicrophones = $state(false);
  let capturingShortcut = $state(false);
  let resetTick = $state(0);
  const status = $derived(dictation.status);
  const unavailable = $derived(!dictation.supported || !status || dictation.busy);
  const installedBytes = $derived(status?.models.reduce((sum, model) => sum + model.installed_bytes, 0) ?? 0);
  const downloadModel = $derived(status?.models.find(model => model.id === status?.download?.model_id));
  const selectedModel = $derived(status?.models.find(model => model.id === status?.selected_model));
  const readiness = $derived(!dictation.supported ? "Desktop app required" : dictation.loading ? "Checking local service…" : !status ? "Local service unavailable" : dictation.error ? "Needs attention" : status.download ? "Downloading speech model" : !status.enabled ? "Dictation is off" : status.active_model ? "Speech model ready" : "Loading speech model…");

  onMount(() => { void initialize(); });

  async function initialize() {
    await dictation.init();
    if (dictation.supported && dictation.status) await refreshMicrophones();
  }

  async function refreshMicrophones() {
    listingMicrophones = true;
    try { microphones = await dictation.microphones(); }
    catch { /* The controller exposes the native error below. */ }
    finally { listingMicrophones = false; }
  }

  async function update(action: () => Promise<unknown>) {
    try { await action(); }
    catch { /* The controller exposes the native error below. */ }
    finally { resetTick += 1; }
  }

  function captureShortcut(event: KeyboardEvent) {
    if (!capturingShortcut) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.key === "Escape") {
      capturingShortcut = false;
    } else if (dictation.captureHotkey(event)) {
      capturingShortcut = false;
    }
  }

  function bytes(value: number): string {
    if (value < 1024) return `${value} B`;
    if (value < 1024 ** 2) return `${(value / 1024).toFixed(1)} KiB`;
    if (value < 1024 ** 3) return `${(value / 1024 ** 2).toFixed(1)} MiB`;
    return `${(value / 1024 ** 3).toFixed(2)} GiB`;
  }
</script>

<SettingsSection id="dictation-readiness" title="Microphone & model readiness">
  <SettingsRow title={readiness} labelled={false}>
    {#snippet description()}{status ? `${status.microphone || "System default microphone"}. ${selectedModel?.name ?? "No speech model selected"}${selectedModel ? selectedModel.installed ? " is downloaded." : " is not downloaded." : "."}` : "Recording and transcription run on this device, not the selected remote machine."}{/snippet}
  </SettingsRow>
</SettingsSection>

<SettingsSection id="dictation" title="Local transcription" description="Speech becomes draft text. Recording and transcription stay on this device, even in remote threads." disabled={unavailable} label="Local dictation">
  <!-- Download progress and Cancel stay usable while the group is disabled, as before. -->
  {#snippet footer()}
    {#if status?.download}
      <div class="download" role="status">
        <div class="download-heading"><strong>Downloading {downloadModel?.name ?? status.download.model_id}</strong><button class="btn ghost sm" type="button" disabled={dictation.busy} onclick={() => update(() => dictation.cancelDownload())}>Cancel download</button></div>
        <progress aria-label="Model download progress" max={status.download.total || 1} value={status.download.total ? status.download.received : undefined}></progress>
        <small class="muted">{bytes(status.download.received)}{status.download.total ? ` of ${bytes(status.download.total)}` : " downloaded"}</small>
      </div>
    {:else if status?.enabled && !dictation.error}
      <SettingsNotice>{status.active_model ? `Speech model loaded: ${status.models.find(model => model.id === status.active_model)?.name ?? status.active_model}.` : "Loading the selected local speech model…"}</SettingsNotice>
    {/if}
  {/snippet}
  <!-- Recovery sits in the header, outside the group the unavailable service disables. -->
  {#snippet headerAction()}{#if dictation.supported && !dictation.loading && !status}<button class="btn ghost sm" type="button" onclick={initialize}>Retry</button>{/if}{/snippet}
  {#if dictation.loading}
    <SettingsLoading label="Loading local dictation…" />
  {:else if !dictation.supported}
    <SettingsNotice>Dictation needs the Noli desktop app.</SettingsNotice>
  {:else if !status}
    <SettingsNotice tone="warn">Dictation service couldn't load.</SettingsNotice>
  {/if}
  {#if dictation.error}<SettingsNotice tone="bad">{dictation.error}</SettingsNotice>{/if}
  {#key resetTick}
    <SettingsRow id="dictation-enabled" title="Enable dictation" description="Uses Parakeet TDT v3 by default. Enabling or selecting a missing model starts its download; it does not start recording.">
      {#snippet control({ id, describedby })}<span class="switch"><input {id} aria-describedby={describedby} type="checkbox" checked={status?.enabled ?? false} onchange={(event) => update(() => dictation.configure({ enabled: event.currentTarget.checked }))} /></span>{/snippet}
    </SettingsRow>
    <SettingsRow id="dictation-model-row" title="Speech model" description="Curated local models from Handy. Model downloads need internet; transcription does not." controlId="dictation-model">
      {#snippet control({ id, describedby })}
        <select use:styledSelect {id} aria-describedby={describedby} class="select" value={status?.selected_model ?? ""} onchange={(event) => update(() => dictation.configure({ modelId: event.currentTarget.value }))}>
          <option value="" disabled>No model selected</option>
          {#each status?.models ?? [] as model (model.id)}
            <option value={model.id}>{model.name}{model.installed ? " · Downloaded" : ` · ${bytes(model.download_bytes)}`}</option>
          {/each}
        </select>
      {/snippet}
    </SettingsRow>
    <SettingsRow id="dictation-microphone-row" title="Microphone" description="Native recording uses this device's microphone, not a remote machine." controlId="dictation-microphone">
      {#snippet control({ id, describedby })}
        <select use:styledSelect {id} aria-describedby={describedby} class="select" value={status?.microphone ?? ""} disabled={unavailable || listingMicrophones} onchange={(event) => update(() => dictation.configure({ microphone: event.currentTarget.value }))}>
          <option value="">System default</option>
          {#if status?.microphone && !microphones.includes(status.microphone)}
            <option value={status.microphone}>{status.microphone} (unavailable)</option>
          {/if}
          {#each microphones as microphone, index (`${microphone}/${index}`)}<option value={microphone}>{microphone}</option>{/each}
        </select>
        <button class="btn ghost sm icon" type="button" disabled={unavailable || listingMicrophones} onclick={refreshMicrophones} aria-label="Refresh microphones" data-tooltip="Refresh microphones"><Icon name="refresh" size={14} /></button>
      {/snippet}
    </SettingsRow>
  {/key}
</SettingsSection>

<SettingsSection id="dictation-recording" title="Recording" disabled={!dictation.supported} label="Dictation recording controls">
  <SettingsRow id="dictation-mode-row" title="Recording behavior" description="Toggle starts and stops with a press; push-to-talk records while held." controlId="dictation-mode">
    {#snippet control({ id, describedby })}
      <select use:styledSelect {id} aria-describedby={describedby} class="select" value={dictation.preferences.mode} onchange={(event) => dictation.setMode(event.currentTarget.value as DictationPreferences["mode"])}>
        <option value="toggle">Toggle recording</option>
        <option value="push">Push-to-talk</option>
      </select>
    {/snippet}
  </SettingsRow>
  <SettingsRow id="dictation-shortcut" title="Keyboard shortcut" description={capturingShortcut ? "Press a key chord; Escape cancels. Modifier keys alone do not set a shortcut." : "Works while Noli is focused. Click the shortcut to remap it."} labelled={false}>
    {#snippet control()}
      <button class="btn shortcut" class:capturing={capturingShortcut} data-keybinding-capture={capturingShortcut ? "" : undefined} type="button" aria-label={capturingShortcut ? "Press new dictation shortcut" : `Change dictation shortcut, currently ${dictation.shortcutLabel}`} aria-pressed={capturingShortcut} onclick={() => (capturingShortcut = !capturingShortcut)} onkeydown={captureShortcut} onblur={() => (capturingShortcut = false)}>{capturingShortcut ? "Press shortcut…" : dictation.shortcutLabel}</button>
      <button class="btn ghost sm" type="button" onclick={() => { capturingShortcut = false; dictation.resetHotkey(); }}>Reset</button>
    {/snippet}
  </SettingsRow>
  <SettingsRow id="dictation-auto-send" title="Send after dictation" description="Sends the finished draft automatically. Cancelling or leaving the thread never sends.">
    {#snippet control({ id, describedby })}<span class="switch"><input {id} aria-describedby={describedby} type="checkbox" checked={dictation.preferences.autoSend} onchange={(event) => dictation.setAutoSend(event.currentTarget.checked)} /></span>{/snippet}
  </SettingsRow>
</SettingsSection>

<SettingsSection id="dictation-models" title="Speech models">
  {#snippet headerAction()}{#if status}<span class="disk">{bytes(installedBytes)} on disk</span>{/if}{/snippet}
  {#if status}
    {#each status.models as model (model.id)}
      {@const selected = status.selected_model === model.id}
      {@const active = status.active_model === model.id}
      {@const downloading = status.download?.model_id === model.id}
      <SettingsRow labelled={false}>
        {#snippet title()}{model.name}{#if active}<span class="badge">Active</span>{:else if selected}<span class="badge">Selected</span>{/if}{/snippet}
        {#snippet description()}{model.languages.length ? model.languages.join(", ") : "Multilingual"} · {model.installed ? `${bytes(model.installed_bytes)} on disk` : `${bytes(model.download_bytes)} download`}{/snippet}
        {#snippet status()}
          <span class="model-meta">{model.attribution} · <button class="model-link" type="button" onclick={() => store.openLink(model.source_url)}>Model source</button> · <button class="model-link" type="button" onclick={() => store.openLink(model.license_url)}>{model.license}</button></span>
          {#if model.installed && (selected || active)}<span class="model-meta">Deleting this model turns dictation off.</span>{/if}
        {/snippet}
        {#snippet control()}
          {#if model.installed}
            <button class="btn ghost sm delete" type="button" disabled={dictation.busy} aria-label={`Delete ${model.name} from this device`} onclick={() => update(() => dictation.delete(model.id))}><Icon name="trash" size={14} /> Delete</button>
          {:else}
            <span class="model-state muted">{downloading ? "Downloading…" : "Not downloaded"}</span>
          {/if}
        {/snippet}
      </SettingsRow>
    {/each}
  {:else}
    <SettingsNotice>The model catalog and disk usage are provided by the native desktop service.</SettingsNotice>
  {/if}
</SettingsSection>

<style>
  .download { padding: 12px 16px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--panel); }
  .download-heading { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 12px; font-size: var(--fs-sm); margin-bottom: 8px; }
  .download-heading strong { font-weight: 500; }
  progress { display: block; width: 100%; height: 8px; accent-color: var(--accent); margin-bottom: 6px; }
  .shortcut { font-family: var(--font); min-width: 110px; }
  .shortcut.capturing { outline: 2px solid var(--accent); outline-offset: 2px; }
  .badge { display: inline-block; margin-left: 8px; color: var(--accent); font-size: var(--fs-xs); font-weight: 400; }
  .disk { color: var(--muted); font-size: var(--fs-xs); }
  .model-meta { display: block; }
  .model-state { font-size: var(--fs-xs); flex-shrink: 0; }
  .delete { display: inline-flex; align-items: center; gap: 6px; }
  .delete:hover { color: var(--bad); }
  .model-link { border: 0; padding: 0; background: transparent; color: var(--accent); font: inherit; text-decoration: underline; }
</style>
