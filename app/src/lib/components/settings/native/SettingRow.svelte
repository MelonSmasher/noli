<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import type { NativeSetting, NativeSettingChange } from "@melonsmasher/noli-contracts";
  import { inputValue, parseSetting, requiresSettingTrust, settingValue, supportsSetting } from "$lib/native-settings";
  let { setting, disabled = false, global = false, local = false, details = false, save, resolve }: { setting: NativeSetting; disabled?: boolean; global?: boolean; local?: boolean; details?: boolean; save: (change: NativeSettingChange) => Promise<boolean>; resolve: (change: NativeSettingChange) => Promise<boolean> } = $props();
  let text = $state("");
  let dirty = $state(false);
  let error = $state("");
  let items = $state<string[]>([]);
  const listValue = $derived(settingValue(setting, global));
  const stringList = $derived(setting.value_type === "array" && !setting.sensitive && Array.isArray(listValue) && listValue.every(item => typeof item === "string"));
  const customized = $derived(!setting.sensitive && setting.machine_override);
  let observation = "";
  $effect(() => {
    const value = inputValue(setting, global);
    const next = JSON.stringify([setting.key, setting.value_type, setting.sensitive, global, value]);
    // Other rows/controllers publish fresh objects too; unchanged values must not erase a draft.
    if (next === observation) return;
    observation = next;
    text = value; items = stringList ? [...(listValue as string[])] : []; dirty = false; error = "";
  });
  const blocked = $derived(disabled || !supportsSetting(setting) || !!setting.locked || (global && !setting.portable) || (!local && (setting.sensitive || setting.requires_trust)));
  async function change(change: NativeSettingChange, resolving = false) {
    if (blocked) return false;
    error = "";
    if (!local && requiresSettingTrust(change.key, change.op === "set" ? change.value : null)) {
      error = "Confirm executable configuration on the execution machine before saving.";
      return false;
    }
    try {
      const saved = await (resolving ? resolve(change) : save(change));
      if (saved) { dirty = false; if (setting.sensitive) text = ""; }
      else error = "The change was not applied. Review the native error and retry.";
      return saved;
    } catch (cause) {
      error = cause instanceof Error ? cause.message : String(cause);
      return false;
    }
  }
  async function submit() {
    if (blocked) return;
    error = "";
    try {
      const saved = await change({ op: "set", key: setting.key, value: stringList ? [...items] : parseSetting(setting, text) });
      // Auto-save toggles show the authoritative value, never a rejected attempt.
      if (!saved && setting.value_type === "boolean") { text = inputValue(setting, global); dirty = false; }
    } catch (cause) { error = cause instanceof Error ? cause.message : String(cause); }
  }
</script>

<div class="setting-row" class:blocked data-slot="settings-row">
  <div class="layout">
  <div class="description">
    <label for={`native-${setting.key}`}>{setting.label}</label>
    <p>{setting.description}</p>
    <small>{setting.applicability}</small>
    {#if !supportsSetting(setting)}<small>This runtime does not support editing this setting.</small>{/if}
    {#if setting.status !== "applied"}<small role="status">Native setting status: {setting.status}.</small>{/if}
    {#if setting.locked}<small>{setting.locked}</small>{:else if global && !setting.portable}<small>Machine-only: may contain credentials, local paths or endpoints.</small>{/if}
    {#if !local && (setting.sensitive || setting.requires_trust)}<small>Confirm on execution machine: sensitive or executable settings must be changed there.</small>{/if}
    {#if setting.error || error}<small class="error" role="alert">{error || setting.error}</small>{/if}
  </div>
  <form class="control" onsubmit={(event) => { event.preventDefault(); void submit(); }}>
    {#if setting.choices.length && setting.value_type !== "array"}
      <select use:styledSelect id={`native-${setting.key}`} class="select" disabled={blocked} value={text} onchange={(event) => { text = event.currentTarget.value; dirty = true; }}>
        {#if !setting.choices.some(choice => (typeof choice === "string" ? choice : JSON.stringify(choice)) === text)}<option value={text} disabled>{text || "Not set"}</option>{/if}
        {#each setting.choices as choice}<option value={typeof choice === "string" ? choice : JSON.stringify(choice)}>{String(choice)}</option>{/each}
      </select>
    {:else if stringList}
      <div class="list-editor">{#each items as item, index}<div class="list-item"><input class="input" aria-label={`${setting.label} item ${index + 1}`} value={item} disabled={blocked} oninput={(event) => { items[index] = event.currentTarget.value; dirty = true; }} /><button class="btn ghost sm" type="button" aria-label={`Remove item ${index + 1}`} disabled={blocked} onclick={() => { items = items.filter((_, i) => i !== index); dirty = true; }}>Remove</button></div>{/each}<button class="btn ghost sm" type="button" disabled={blocked} onclick={() => { items = [...items, ""]; dirty = true; }}>Add item</button></div>
    {:else if setting.value_type === "boolean"}
      <label class="toggle"><input id={`native-${setting.key}`} type="checkbox" disabled={blocked} checked={text === "true"} onchange={(event) => { text = String(event.currentTarget.checked); dirty = true; void submit(); }} />Enabled</label>
    {:else if ["object", "array", "record"].includes(setting.value_type)}
      <textarea id={`native-${setting.key}`} class="input mono" rows="3" disabled={blocked} bind:value={text} oninput={() => dirty = true} aria-label={setting.label}></textarea>
    {:else}
      <input id={`native-${setting.key}`} class="input" type={setting.sensitive ? "password" : setting.value_type === "number" ? "number" : "text"} step={setting.value_type === "number" ? "any" : undefined} disabled={blocked} value={text} oninput={(event) => { text = event.currentTarget.value; dirty = true; }} autocomplete={setting.sensitive ? "new-password" : "off"} placeholder={setting.sensitive ? "Replace saved secret" : "Not set"} />
    {/if}
    <div class="actions">
      {#if dirty && setting.value_type !== "boolean"}<button class="btn sm" type="submit" disabled={blocked}>Save</button>{/if}
      {#if !details && customized && !dirty}<button class="btn ghost sm reset" type="button" disabled={blocked} data-tooltip="Use inherited value" onclick={() => change({ op: "inherit", key: setting.key })}>Reset</button>{/if}
      {#if details}
      <details><summary aria-label={`Options for ${setting.label}`}>Options & details</summary><div class="detail"><code>{setting.key}</code><p>{setting.source}{setting.status !== "applied" ? ` · ${setting.status}` : ""}</p><p>Editing: {global ? "Mesh Global" : "This machine"}. Inherit removes this scope’s override. Default explicitly selects OMP’s default.</p><div class="actions"><button class="btn ghost sm" type="button" disabled={blocked} onclick={() => change({ op: "inherit", key: setting.key })}>Use inherited value</button><button class="btn ghost sm" type="button" disabled={blocked} onclick={() => change({ op: "default", key: setting.key })}>Reset to default</button></div>{#if !setting.sensitive}<p>OMP default: {JSON.stringify(setting.default) ?? "Not set"}</p><p>Machine: {JSON.stringify(setting.machine) ?? "Inherited"}</p><p>Global: {JSON.stringify(setting.global) ?? "Not set"}</p>{/if}</div></details>
      {/if}
    </div>
    {#if setting.candidates.length > 1}
      <fieldset class="conflict"><legend>Competing global changes</legend><p>The provisional value is from {setting.provisional_author}. Choose one value to resolve every competing change.</p>
        {#each setting.candidates as candidate (`${candidate.author}/${candidate.sequence}`)}
          <button class="btn ghost sm" type="button" disabled={blocked} onclick={() => { if (blocked || !["set", "default", "inherit"].includes(candidate.mode)) return; if (window.confirm("Use this value to resolve the global conflict on all authorized members?")) void change(candidate.mode === "set" ? { op: "set", key: setting.key, value: candidate.value } : { op: candidate.mode === "default" ? "default" : "inherit", key: setting.key }, true); }}><span>{candidate.author}</span><code>{setting.sensitive ? "Private value" : candidate.mode === "set" ? JSON.stringify(candidate.value) : candidate.mode === "default" ? "OMP default" : "Inherit"}</code></button>
        {/each}
      </fieldset>
    {/if}
  </form>
  </div>
</div>

<style>
  .setting-row { container-type: inline-size; min-width: 0; padding: 12px 16px; }
  .layout { display: flex; flex-direction: column; gap: 10px; }
  .description label { color: var(--text); font-size: var(--fs-md); font-weight: 500; }
  p { max-width: 580px; margin: 3px 0 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  small { display: block; margin-top: 6px; font-size: var(--fs-xs); color: var(--muted); }
  .control { min-width: 0; align-self: center; }
  .control > :is(input, select, textarea) { width: 100%; }
  .list-item { display: flex; align-items: center; gap: 6px; margin-bottom: 6px; }
  .list-item input { min-width: 0; width: 100%; }
  .toggle { display: flex; align-items: center; gap: 8px; font-size: var(--fs-sm); }
  .actions { display: flex; align-items: center; gap: 4px; margin-top: 6px; flex-wrap: wrap; }
  .actions:empty { display: none; }
  .reset { color: var(--muted); }
  summary { color: var(--muted); font-size: var(--fs-xs); cursor: pointer; }
  .detail { margin-top: 8px; overflow-wrap: anywhere; }
  code { font-size: var(--fs-xs); }
  .error { color: var(--text); }
  .conflict { margin: 12px 0 0; padding: 10px; border: 1px solid var(--border); border-radius: var(--radius); min-width: 0; }
  .conflict legend { font-size: var(--fs-xs); }
  .conflict button { display: flex; gap: 8px; margin-top: 8px; max-width: 100%; }
  .conflict code { overflow-wrap: anywhere; white-space: normal; }
  .blocked .description > label { color: var(--muted); }
  @container (min-width: 32rem) { .layout { display: grid; grid-template-columns: minmax(0, 1fr) minmax(180px, 40%); gap: 32px; } }
</style>
