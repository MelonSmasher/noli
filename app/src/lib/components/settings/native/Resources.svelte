<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { onDestroy, untrack } from "svelte";
  import type { NativeResource, NativeResourceKind } from "@melonsmasher/noli-contracts";
  import type { NativeSettingsController } from "$lib/native-settings.svelte";
  import ContentSync from "./ContentSync.svelte";
  import { store } from "$lib/store.svelte";
  let { controller, kinds }: { controller: NativeSettingsController; kinds: NativeResourceKind[] } = $props();
  let kind = $state<NativeResourceKind>("models");
  let items = $state<NativeResource[]>([]);
  let selected = $state<NativeResource | null>(null);
  let text = $state("");
  let path = $state("");
  let busy = $state(false);
  let error = $state("");
  let dirty = $state(false);
  let trust = $state(false);
  let contentBusy = $state(false);
  const locked = $derived(busy || contentBusy);
  const local = $derived((store.machine(controller.machineId)?.machine.transport.kind ?? (controller.machineId === "local" ? "local" : "")) === "local");
  const fileManaged = $derived(kind !== "plugins" && kind !== "marketplaces");
  let generation = 0;
  let alive = true;
  onDestroy(() => { alive = false; ++generation; });
  $effect(() => { controller; controller.machineId; controller.profile; kinds; untrack(() => { const first = kinds[0]; if (first) { kind = first; void load(); } }); });
  function currentTarget() {
    const owner = controller, machine = controller.machineId, profile = controller.profile, resourceKind = kind, current = generation;
    return () => alive && owner === controller && machine === controller.machineId && profile === controller.profile && resourceKind === kind && current === generation;
  }
  async function load() {
    ++generation;
    const isCurrent = currentTarget();
    busy = true; error = "";
    items = []; selected = null; dirty = false; text = ""; path = ""; trust = false;
    try {
      const result = await controller.request({ action: "resources", kind });
      if (!isCurrent()) return;
      if (result.kind !== "resources") throw new Error("Unexpected resource inventory.");
      items = result.data; selected = null; dirty = false; text = ""; path = ""; trust = false;
    } catch (cause) { if (isCurrent()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent()) busy = false; }
  }
  async function open(item: NativeResource) {
    if (dirty && !window.confirm("Discard unsaved file edits?")) return;
    const isCurrent = currentTarget();
    busy = true; error = "";
    try {
      const result = await controller.request({ action: "read_resource", kind, path: item.path });
      if (!isCurrent()) return;
      if (result.kind !== "resource") throw new Error("Unexpected resource content.");
      selected = result.data; path = result.data.path; text = result.data.content ?? ""; dirty = false; trust = false;
    } catch (cause) { if (isCurrent()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent()) busy = false; }
  }
  async function save() {
    if (!local || locked || !fileManaged || (selected && !selected.editable)) return;
    const isCurrent = currentTarget();
    busy = true; error = "";
    try {
      const result = await controller.request({ action: "write_resource", kind, path, content: text, expected: selected?.revision ?? null, trust });
      if (!isCurrent()) return;
      if (result.kind !== "resource") throw new Error("Unexpected file save result.");
      selected = { ...result.data, editable: false }; dirty = false; text = ""; trust = false;
      items = [...items.filter(item => item.path !== result.data.path), result.data];
      try {
        const observed = await controller.request({ action: "read_resource", kind, path: result.data.path });
        if (!isCurrent()) return;
        if (observed.kind !== "resource") throw new Error("Unexpected saved resource content.");
        selected = observed.data; path = observed.data.path; text = observed.data.content ?? "";
        items = items.map(item => item.path === observed.data.path ? observed.data : item);
      } catch (cause) { if (isCurrent()) error = `The file was saved, but readback failed: ${cause instanceof Error ? cause.message : String(cause)} Refresh before editing again.`; }
    } catch (cause) { if (isCurrent()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent()) busy = false; }
  }
  async function remove() {
    if (!local || !selected || !window.confirm(`Delete ${selected.path}? This cannot be undone.`)) return;
    const isCurrent = currentTarget();
    busy = true; error = "";
    try {
      const response = await controller.request({ action: "remove_resource", kind, path: selected.path, expected: selected.revision, confirmed: true });
      if (response.kind !== "done") throw new Error("Unexpected file deletion result.");
      if (!isCurrent()) return;
      await load();
    } catch (cause) { if (isCurrent()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent()) busy = false; }
  }
  async function materialized(resourcePath: string) {
    const loading = load();
    const isCurrent = currentTarget();
    await loading;
    if (!isCurrent()) return;
    const item = items.find(item => item.path === resourcePath);
    if (item) await open(item);
  }
</script>

<details class="resource-panel">
  <summary>Native files & definitions</summary>
  <p>Oh My Pi files on this machine. Running sessions may need a restart after saving.</p>
  <div class="toolbar"><label>Resource<select use:styledSelect class="select" value={kind} disabled={locked} onchange={(event) => { if (dirty && !window.confirm("Discard unsaved file edits?")) { event.currentTarget.value = kind; return; } kind = event.currentTarget.value as NativeResourceKind; void load(); }}>{#each kinds as item}<option value={item}>{item}</option>{/each}</select></label><button class="btn ghost sm" disabled={locked} onclick={() => { if (!dirty || window.confirm("Discard unsaved file edits?")) void load(); }}>Refresh</button>{#if fileManaged}<button class="btn ghost sm" disabled={locked || !local} onclick={() => { if (!local || (dirty && !window.confirm("Discard unsaved file edits?"))) return; selected = null; text = ""; path = ""; dirty = true; trust = false; }}>New file</button>{/if}</div>
  {#if !local}<p>Edit these files on that machine.</p>{/if}
  {#if !fileManaged}<p>Managed by its installer; change it with plugin actions.</p>{/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  <div class="editor-layout">
    <div class="files">{#each items as item (item.path)}<button class:active={selected?.path === item.path} disabled={locked} onclick={() => open(item)}><strong>{item.name}</strong><small>{item.origin}{item.executable ? " · Executes code" : ""}</small></button>{:else}<p>No Oh My Pi files found.</p>{/each}</div>
    <div class="editor">
      {#if selected || dirty}
        <label>Oh My Pi path<input class="input mono" bind:value={path} readonly={!!selected || !local} placeholder="agent/skills/example/SKILL.md" disabled={locked} /></label>
        {#if !selected || selected.editable}
          <label>Content<textarea class="input mono" rows="12" bind:value={text} disabled={locked} readonly={!local} oninput={() => dirty = true} spellcheck="false"></textarea></label>
          <label class="trust"><input type="checkbox" bind:checked={trust} disabled={locked || !local} />I trust this definition to run commands or code when loaded.</label>
          <div class="actions"><button class="btn" disabled={locked || !local || !dirty || !path.trim()} onclick={save}>{busy ? "Working…" : "Validate & save"}</button>{#if selected}<button class="btn ghost" disabled={locked || !local} onclick={remove}>Delete</button>{/if}</div>
        {:else}{#if selected?.content !== null}<label>Inspection-only content<textarea class="input mono" rows="12" value={selected?.content ?? ""} readonly spellcheck="false"></textarea></label>{/if}<p>Read-only here. Change it through its own setup.</p>{/if}
        {#each selected?.diagnostics ?? [] as diagnostic}<p class="error">{diagnostic}</p>{/each}
      {:else}<p>Select a file to inspect its source and native validation.</p>{/if}
    </div>
  </div>
  <ContentSync {controller} {kind} {selected} disabled={busy || dirty} bind:busy={contentBusy} onmaterialized={materialized} />
</details>
<style>
  .resource-panel { border-top: 1px solid var(--border); padding-top: 20px; margin-top: 24px; }
  summary { cursor: pointer; font-size: var(--fs-sm); font-weight: 600; }
  p, small { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .toolbar, .actions { display: flex; align-items: end; gap: 10px; margin: 16px 0; flex-wrap: wrap; }
  label { display: flex; flex-direction: column; gap: 6px; font-size: var(--fs-xs); }
  .editor-layout { display: grid; grid-template-columns: 180px minmax(0, 1fr); gap: 16px; }
  .files button { display: flex; flex-direction: column; text-align: left; gap: 5px; width: 100%; background: transparent; border: 0; border-radius: var(--radius); padding: 10px; color: var(--text); }
  .files button.active, .files button:hover { background: var(--panel-active); }
  .files strong { font-size: var(--fs-xs); overflow-wrap: anywhere; }
  .editor { min-width: 0; }
  .editor label + label { margin-top: 12px; }
  textarea { width: 100%; resize: vertical; }
  .trust { flex-direction: row; align-items: start; line-height: 1.5; margin-top: 10px; }
  .error { color: var(--text); border-left: 2px solid var(--muted); padding-left: 10px; }
  @media (max-width: 700px) { .editor-layout { grid-template-columns: 1fr; } .files { display: flex; flex-wrap: wrap; } .files button { width: auto; } }
</style>
