<script lang="ts">
  import { onMount, tick } from "svelte";
  import { store, THIS_DEVICE } from "$lib/store.svelte";
  import { settingsScope, type SettingsScope } from "$lib/settings-scope.svelte";
  import { machineIcon } from "$lib/sources";
  import Icon from "./Icon.svelte";

  // The machine-context control for Settings: All machines, this machine, or another machine.
  let { saves = false, defaults = false, machineOnly = false, align = "end", scope = settingsScope }: { saves?: boolean; defaults?: boolean; machineOnly?: boolean; align?: "start" | "end"; scope?: SettingsScope } = $props();
  let open = $state(false);
  let detail = $state(false);
  let root = $state<HTMLElement | null>(null);
  let trigger = $state<HTMLButtonElement | null>(null);
  const machines = $derived([...store.machines].sort((a, b) => Number(b.machine.id === THIS_DEVICE) - Number(a.machine.id === THIS_DEVICE)));
  const failures = $derived(scope.results.filter(result => !["saved", "offline"].includes(result.status)));
  const savedCount = $derived(scope.results.filter(result => result.status === "saved").length);
  const skipped = $derived(scope.results.filter(result => result.status === "offline").length);
  const targetView = $derived(store.machine(scope.target));
  const label = $derived(scope.fleet ? "All machines" : scope.target === THIS_DEVICE ? "This machine" : scope.label);

  async function toggle() {
    open = !open;
    detail = false;
    if (open) { await tick(); root?.querySelector<HTMLButtonElement>('[role="menuitemradio"][aria-checked="true"]')?.focus(); }
  }
  function choose(id: string) { if (scope.select(id)) { open = false; detail = false; trigger?.focus(); } }
  function keys(event: KeyboardEvent) {
    if (event.key === "Escape" && (open || detail)) { event.preventDefault(); event.stopPropagation(); open = detail = false; trigger?.focus(); return; }
    if (!open || !["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const buttons = Array.from(root?.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]') ?? []);
    const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : (index + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length;
    buttons[next]?.focus();
  }
  onMount(() => {
    // Capture phase: page-level Escape handlers must not leave the page while the menu is open.
    document.addEventListener("keydown", keys, true);
    return () => document.removeEventListener("keydown", keys, true);
  });
</script>

<svelte:window onpointerdown={event => { if ((open || detail) && root && event.target instanceof Node && !root.contains(event.target)) open = detail = false; }} />
<div class="scope" class:start={align === "start"} bind:this={root}>
  <span class="status" aria-live="polite">
    {#if saves && scope.busy}<span class="spinner sm"></span>Saving…
    {:else if saves && scope.results.length}
      <button class="result" class:bad={failures.length > 0} type="button" aria-expanded={detail} onclick={() => { detail = !detail; open = false; }}>
        <Icon name={failures.length ? "warn" : "check"} size={12} />{failures.length ? `${failures.length} not saved` : scope.fleet ? scope.preferenceContext ? "Saved for all machines" : `Saved on ${savedCount}` : "Saved"}{#if skipped}, {skipped} skipped{/if}
      </button>
    {:else if !scope.ids.length}<span class="bad">Machine unavailable</span>
    {:else if !scope.connectedIds.length}<span class="dot"></span>{saves || machineOnly ? "Offline" : "Offline, last known"}
    {:else if scope.fleet && scope.offlineIds.length}<span class="dot on"></span>{scope.connectedIds.length} of {scope.ids.length} connected{/if}
  </span>
  <button class="trigger" class:expanded={open} type="button" bind:this={trigger} aria-label={`Machine: ${label}`} aria-haspopup="menu" aria-expanded={open} disabled={scope.busy} data-tooltip="Choose machine" onclick={toggle}>
    <Icon name={scope.fleet ? "layers" : targetView ? machineIcon(targetView.machine, store.servers[scope.target]?.info ?? null) : "server"} size={14} />
    <span class="label">{label}</span>
    {#if !scope.fleet && targetView}<span class="dot" class:on={targetView.state.state === "connected"}></span>{/if}
    <Icon name="chevron" size={12} />
  </button>
  {#if open}
    <div class="menu menu-surface" role="menu" aria-label="Machine">
      {#if !machineOnly}
        <button class="option menu-option" role="menuitemradio" aria-checked={scope.fleet} type="button" onclick={() => choose("all")}>
          <Icon name="layers" size={15} /><span class="copy"><strong>All machines</strong><small>{defaults ? "Fleet defaults; machine overrides stay in place" : saves ? "Save to each connected machine; skip offline machines" : "Every machine together"}</small></span>
        </button>
        <div class="divider"></div>
      {/if}
      {#each machines as view (view.machine.id)}
        {@const connected = view.state.state === "connected"}
        <button class="option menu-option" role="menuitemradio" aria-checked={scope.target === view.machine.id} type="button" onclick={() => choose(view.machine.id)}>
          <Icon name={machineIcon(view.machine, store.servers[view.machine.id]?.info ?? null)} size={15} />
          <span class="copy"><strong>{view.machine.id === THIS_DEVICE ? "This machine" : view.machine.label}</strong><small>{defaults ? `Overrides on ${view.machine.label}${connected ? "" : " (offline)"}` : view.machine.id === THIS_DEVICE ? view.machine.label : connected ? "Connected" : "Offline"}</small></span>
          <span class="dot" class:on={connected}></span>
        </button>
      {/each}
    </div>
  {/if}
  {#if detail && scope.results.length}
    <div class="menu details menu-surface" role="status">
      {#each scope.results as result (result.id)}<p><strong>{result.label}</strong><span>{result.message}</span></p>{/each}
    </div>
  {/if}
</div>

<style>
  .scope { position: relative; display: flex; align-items: center; gap: 10px; min-width: 0; }
  .status { display: inline-flex; align-items: center; gap: 6px; color: var(--muted); font-size: var(--fs-xs); white-space: nowrap; }
  .result { display: inline-flex; align-items: center; gap: 5px; padding: 2px 6px; border: 0; border-radius: var(--radius-sm); background: transparent; color: var(--muted); font-size: var(--fs-xs); }
  .result:hover { background: var(--panel-hover); color: var(--text); }
  .result :global(.icon) { color: var(--ok); }
  .bad, .result.bad, .result.bad :global(.icon) { color: var(--bad); }
  .trigger { display: inline-flex; align-items: center; gap: 7px; min-width: 0; max-width: 240px; height: 26px; padding: 0 8px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel); color: var(--text); font-size: var(--fs-sm); }
  .trigger:hover:not(:disabled), .trigger.expanded { border-color: var(--border-strong); background: var(--panel-hover); }
  .trigger :global(.icon:last-child) { color: var(--muted); }
  .label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .dot { width: 6px; height: 6px; border-radius: 50%; background: var(--faint); flex-shrink: 0; }
  .dot.on { background: var(--ok); }
  .start { flex-direction: row-reverse; }
  .start .menu { right: auto; left: 0; }
  .menu { position: absolute; right: 0; top: calc(100% + 6px); z-index: 60; width: min(280px, calc(100vw - 48px)); max-height: min(420px, 65vh); overflow-y: auto; padding: 5px; }
  .option { display: flex; align-items: center; gap: 10px; width: 100%; padding: 7px 9px; border: 0; background: transparent; text-align: left; }
  .option :global(.icon) { color: var(--muted); }
  .copy { display: flex; flex-direction: column; flex: 1; min-width: 0; }
  .copy strong { font-size: var(--fs-sm); font-weight: 500; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .copy small { color: var(--muted); font-size: var(--fs-xs); }
  .divider { height: 1px; margin: 4px 6px; background: var(--border); }
  .details { padding: 8px 12px; }
  .details p { display: grid; grid-template-columns: minmax(70px, auto) 1fr; gap: 10px; margin: 4px 0; font-size: var(--fs-xs); color: var(--muted); }
  .details strong { color: var(--text-2); font-weight: 500; }
  @media (max-width: 640px) {
    .scope { flex-wrap: wrap; justify-content: flex-end; gap: 4px 8px; }
    .trigger { height: 44px; max-width: min(240px, 70vw); }
    .option { min-height: 44px; }
  }
</style>
