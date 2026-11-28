<script lang="ts">
  import { untrack } from "svelte";
  import type { NativeSettingsController } from "$lib/native-settings.svelte";
  import { store } from "$lib/store.svelte";

  let { controller }: { controller: NativeSettingsController } = $props();
  type Extension = { id: string; name: string; description?: string; version?: string; enabled: boolean; managed: boolean; removable: boolean; toggleable: boolean; source?: string };
  let items = $state<Extension[]>([]);
  let busy = $state(false);
  let error = $state("");
  let notice = $state("");
  let adding = $state(false);
  let input = $state("");
  let query = $state("");
  let generation = 0;
  const title = "Plugins";
  const local = $derived((store.machine(controller.machineId)?.machine.transport.kind ?? (controller.machineId === "local" ? "local" : "")) === "local");
  const visible = $derived(items.filter(item => `${item.name} ${item.description ?? ""}`.toLowerCase().includes(query.trim().toLowerCase())));

  function target(token: number) {
    const owner = controller, machine = controller.machineId, profile = controller.profile;
    return { owner, machine, profile, current: () => token === generation && owner === controller && machine === controller.machineId && profile === controller.profile };
  }
  function normalize(value: unknown): Extension[] {
    if (!value || typeof value !== "object" || !Array.isArray((value as Record<string, unknown>).items)) throw new Error("The machine returned an invalid native extension inventory.");
    return ((value as Record<string, unknown>).items as unknown[]).map(value => {
      if (!value || typeof value !== "object") throw new Error("The machine returned an invalid native extension entry.");
      const item = value as Record<string, unknown>;
      if (typeof item.id !== "string" || typeof item.name !== "string" || typeof item.enabled !== "boolean" || typeof item.removable !== "boolean" || typeof item.toggleable !== "boolean") throw new Error("The machine returned an unsupported native extension entry.");
      const managed = item.managed === true || /^(?:@oh-my-pi\/)?omp-noli$/i.test(item.name);
      return { id: item.id, name: item.name, description: typeof item.description === "string" ? item.description : undefined, version: typeof item.version === "string" ? item.version : undefined, enabled: item.enabled, managed, removable: !managed && item.removable, toggleable: !managed && item.toggleable, source: typeof item.source === "string" ? item.source : undefined };
    });
  }
  async function workflow(name: string, parameters: Record<string, unknown> = {}, confirmed = false) {
    const result = await controller.request({ action: "workflow", workflow: name, parameters, confirmed });
    if (result.kind !== "workflow") throw new Error("Unexpected native inventory response.");
    return result.data;
  }
  async function inventory() {
    return normalize(await workflow("plugins.list"));
  }
  async function refresh() {
    const token = ++generation;
    const scope = target(token);
    busy = true; error = "";
    try { const next = await inventory(); if (scope.current()) items = next; }
    catch (cause) { if (scope.current()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (scope.current()) busy = false; }
  }
  $effect(() => {
    controller; controller.machineId; controller.profile;
    untrack(() => { items = []; input = ""; query = ""; adding = false; notice = ""; busy = false; void refresh(); });
    return () => { generation++; };
  });
  async function mutate(name: string, parameters: Record<string, unknown>, message: string) {
    if (!local || busy) return;
    const token = ++generation;
    const scope = target(token);
    busy = true; error = ""; notice = "";
    try {
      await workflow(name, parameters, true);
      if (!scope.current()) return;
      await scope.owner.load(scope.machine, scope.profile);
      if (!scope.current()) return;
      if (scope.owner.error) throw new Error(`The native change completed, but settings readback failed: ${scope.owner.error}`);
      const next = await inventory();
      if (!scope.current()) return;
      items = next;
      notice = `${message} Start a new OMP session to load the change.`;
      adding = false; input = "";
    } catch (cause) { if (scope.current()) error = `${cause instanceof Error ? cause.message : String(cause)} Refresh before retrying; the native installer may have already saved part of the operation.`; }
    finally { if (scope.current()) busy = false; }
  }
  function toggle(item: Extension) {
    if (item.managed || !item.toggleable) return;
    if (!item.enabled && !window.confirm(`Enable ${item.name}? Its trusted code and scripts can run with your account’s permissions.`)) return;
    void mutate(`plugins.${item.enabled ? "disable" : "enable"}`, { name: item.id, ...(!item.enabled ? { trust: true } : {}) }, `${item.name} ${item.enabled ? "disabled" : "enabled"}.`);
  }
  function remove(item: Extension) {
    if (item.managed || !item.removable || !window.confirm(`Remove ${item.name} from this machine’s Oh My Pi environment? The native plugin installer will remove this plugin.`)) return;
    void mutate("plugins.uninstall", { name: item.id }, `${item.name} removed.`);
  }
  function add(event: SubmitEvent) {
    event.preventDefault();
    if (!input.trim() || !window.confirm("Add this plugin? Its code runs with your permissions.")) return;
    void mutate("plugins.install", { spec: input.trim(), trust: true }, "Plugin added.");
  }
</script>

<section class="extensions" aria-label={`${title} manager`} aria-busy={busy}>
  <header>
    <p class="intro">Native capabilities for Oh My Pi. Noli keeps its own bridge enabled and up to date.</p>
    <div class="header-actions"><button class="btn ghost sm" disabled={busy} onclick={refresh}>Refresh</button><button class="btn primary sm" disabled={!local || busy} onclick={() => { adding = !adding; input = ""; }}>{adding ? "Cancel" : "Add plugin"}</button></div>
  </header>
  {#if !local}<p class="local-note">Make changes on that machine.</p>{/if}
  {#if error}<p class="failure" role="alert">{error}</p>{/if}
  {#if notice}<p class="notice" role="status">{notice}</p>{/if}
  {#if adding}
    <form class="add-form" onsubmit={add}>
      <h4>Add a plugin</h4>
      <label>Native package specification<input class="input" bind:value={input} disabled={busy} spellcheck="false" autocomplete="off" placeholder="package@version or https://github.com/owner/plugin" required /></label>
      <p>An npm package or HTTPS Git URL.</p>
      <div class="form-actions"><button class="btn primary sm" type="submit" disabled={busy || !local || !input.trim()}>{busy ? "Adding…" : "Add plugin"}</button><button class="btn ghost sm" type="button" disabled={busy} onclick={() => { adding = false; input = ""; }}>Cancel</button></div>
    </form>
  {/if}
  {#if items.length > 5}<label class="search">Find plugins<input class="input" type="search" bind:value={query} placeholder="Search plugins" /></label>{/if}
  <div class="list">
    {#each visible as item (item.id)}
      <article class="extension">
        <div class="details"><div class="name-line"><h4>{item.name}</h4>{#if item.managed}<span class="badge managed">Managed by Noli</span>{:else}<span class:enabled={item.enabled} class="badge">{item.enabled ? "Enabled" : "Disabled"}</span>{/if}{#if item.version}<span class="version">{item.version}</span>{/if}</div>{#if item.description}<p>{item.description}</p>{/if}{#if item.managed}<p>Connects OMP to Noli. Noli keeps it updated.</p>{:else if item.source === "marketplace"}<p>From a marketplace; manage it with OMP's plugin commands.</p>{/if}</div>
        {#if !item.managed}<div class="item-actions">{#if item.toggleable}<button class="toggle" role="switch" aria-checked={item.enabled} aria-label={`${item.enabled ? "Disable" : "Enable"} ${item.name}`} disabled={!local || busy} onclick={() => toggle(item)}><span></span></button>{/if}{#if item.removable}<button class="btn ghost sm remove" disabled={!local || busy} onclick={() => remove(item)}>Remove</button>{/if}</div>{/if}
      </article>
    {:else}
      <div class="empty">{busy ? "Loading plugins…" : query.trim() ? "No plugins match your search." : "No plugins found in Oh My Pi."}{#if !busy && !query.trim()}<p>Add a trusted native plugin to extend Oh My Pi.</p>{/if}</div>
    {/each}
  </div>
</section>

<style>
  .extensions { display: grid; gap: 16px; }
  header { display: flex; align-items: start; justify-content: space-between; gap: 16px; }
  .intro { margin: 0; min-width: 0; }
  h4 { margin: 0; font-size: var(--fs-xs); font-weight: 650; overflow-wrap: anywhere; }
  p { margin: 6px 0 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; overflow-wrap: anywhere; }
  .header-actions, .item-actions, .form-actions { display: flex; align-items: center; gap: 8px; flex-shrink: 0; }
  .header-actions { flex-wrap: wrap; justify-content: end; }
  .list { border: 1px solid var(--border); border-radius: var(--radius-lg); overflow: hidden; }
  .extension { padding: 16px; display: flex; gap: 16px; align-items: center; }
  .extension + .extension { border-top: 1px solid var(--border); }
  .details { min-width: 0; flex: 1; }
  .name-line { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
  .badge { color: var(--muted); background: var(--panel-raised); padding: 3px 7px; border: 1px solid var(--border); border-radius: 999px; font-size: 10px; white-space: nowrap; }
  .badge.enabled, .managed { color: var(--accent); }
  .version { color: var(--muted); font-size: 10px; }
  .toggle { width: 32px; height: 18px; border-radius: 999px; border: 1px solid var(--border); background: var(--panel-raised); padding: 2px; cursor: pointer; }
  .toggle span { display: block; height: 12px; width: 12px; border-radius: 50%; background: var(--muted); transition: transform 120ms; }
  .toggle[aria-checked="true"] { background: var(--accent); border-color: var(--accent); }
  .toggle[aria-checked="true"] span { transform: translateX(13px); background: white; }
  button:disabled { opacity: .45; cursor: not-allowed; }
  .toggle:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  .add-form { padding: 16px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--panel-raised); display: grid; gap: 12px; }
  label { display: grid; gap: 6px; font-size: var(--fs-xs); color: var(--muted); }
  .input { width: 100%; min-width: 0; }
  .failure { color: var(--bad); } .notice { color: var(--ok); }
  .local-note { padding: 10px 12px; border: 1px solid var(--border); border-radius: var(--radius); }
  .empty { padding: 28px 16px; text-align: center; color: var(--muted); font-size: var(--fs-xs); }
  @media (max-width: 560px) { header { flex-direction: column; gap: 10px; } .header-actions { justify-content: start; } .extension { flex-wrap: wrap; gap: 12px; } .details { flex-basis: 100%; } .item-actions { margin-left: auto; } }
</style>
