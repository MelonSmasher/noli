<script lang="ts">
  import { tick } from "svelte";
  import { editors } from "$lib/editors.svelte";
  import { store } from "$lib/store.svelte";
  import type { EditorInfo } from "$lib/editors";
  import EditorIcon from "./EditorIcon.svelte";
  import Icon from "./Icon.svelte";

  let { machineId, path }: { machineId: string; path: string } = $props();
  const available = $derived(editors.available(machineId !== "local", store.servers[machineId]?.info?.terminal_editors));
  const preferred = $derived(available[0]);
  const unavailableReason = $derived(editors.error ?? (editors.loading ? "Detecting editors…" : machineId !== "local"
    ? "No remote-capable editor"
    : "No supported editor installed"));
  let expanded = $state(false);
  let root: HTMLDivElement;
  let toggle: HTMLButtonElement;
  let menu = $state<HTMLDivElement>();
  $effect(() => { machineId; path; expanded = false; });

  async function reveal() {
    expanded = !expanded;
    if (expanded) { await tick(); menu?.querySelector<HTMLButtonElement>("button")?.focus(); }
  }
  async function launch(editor: EditorInfo) {
    expanded = false;
    toggle?.focus();
    await editors.open(editor, machineId, path);
  }
  function keydown(event: KeyboardEvent) {
    if (!expanded) return;
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); expanded = false; toggle.focus(); }
    if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
      event.preventDefault();
      const buttons = Array.from(menu?.querySelectorAll<HTMLButtonElement>("button") ?? []);
      const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
      const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : (index + (event.key === "ArrowUp" ? -1 : 1) + buttons.length) % buttons.length;
      buttons[next]?.focus();
    }
  }
</script>

<svelte:window onpointerdown={(event) => { if (expanded && !root?.contains(event.target as Node)) expanded = false; }} />
<div class="launcher" bind:this={root} onfocusout={(event) => { if (!root.contains(event.relatedTarget as Node)) expanded = false; }} role="group" aria-label="Open workspace">
  <div class="split" data-tooltip={!preferred ? unavailableReason : undefined}>
    <button class="primary" type="button" disabled={!preferred || editors.launching} onclick={() => preferred && launch(preferred)} data-tooltip={preferred ? `Open in ${preferred.name}` : unavailableReason} aria-label={preferred ? `Open in ${preferred.name}` : unavailableReason}>
      {#if preferred}<EditorIcon id={preferred.id} name={preferred.name} />{/if}<span>Open</span>
    </button>
    <button class="toggle" type="button" bind:this={toggle} onclick={reveal} disabled={!available.length || editors.launching} aria-label="Choose editor" aria-haspopup="menu" aria-expanded={expanded}><Icon name="chevron" size={13} /></button>
  </div>
  {#if expanded}
    <div class="menu menu-surface" role="menu" tabindex="-1" aria-label="Open in" bind:this={menu} onkeydown={keydown}>
      {#each available as editor (editor.id)}
        <button class="menu-option" type="button" role="menuitem" onclick={() => launch(editor)}><EditorIcon id={editor.id} name={editor.name} size={20} /><span>{editor.name}</span><span class="command">/{editor.command}</span></button>
      {/each}
    </div>
  {/if}
</div>

<style>
  .launcher { position: relative; flex-shrink: 0; }
  .split { display: flex; }
  button { color: var(--text); cursor: pointer; }
  .primary, .toggle { display: inline-flex; align-items: center; justify-content: center; gap: 6px; height: 30px; border: 0; background: transparent; padding: 0 9px; font-size: var(--fs-sm); }
  .primary { border-radius: 7px 0 0 7px; }
  .toggle { border-left: 1px solid var(--border); border-radius: 0 7px 7px 0; width: 26px; padding: 0; color: var(--muted); }
  button:disabled { cursor: default; opacity: .45; }
  button:hover:not(:disabled) { background: var(--panel-hover); }
  .toggle[aria-expanded="true"] { background: var(--panel-hover); color: var(--text); }
  button:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .menu { position: absolute; bottom: calc(100% + 6px); left: 0; z-index: 80; min-width: 230px; max-width: calc(100vw - 48px); max-height: min(420px, 65vh); overflow-y: auto; padding: 5px; }
  .menu button { display: flex; align-items: center; gap: 10px; width: 100%; padding: 9px 10px; border: 0; background: transparent; text-align: left; white-space: nowrap; }
  .command { margin-left: auto; color: var(--muted); font-size: var(--fs-xs); }
</style>
