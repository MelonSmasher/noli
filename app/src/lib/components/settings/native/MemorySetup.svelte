<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { store } from "$lib/store.svelte";
  import { NativeSettingsController } from "$lib/native-settings.svelte";
  import { confirmMachineSave, inputValue } from "$lib/native-settings";
  import type { NativeSettingChange } from "@melonsmasher/noli-contracts";
  import SettingRow from "./SettingRow.svelte";
  let { machineId, profile, services = false }: { machineId: string; profile: string; services?: boolean } = $props();
  const controller = new NativeSettingsController();
  let backend = $state("");
  let apiUrl = $state("");
  let bankId = $state("");
  let scoping = $state("");
  let token = $state("");
  // A credential save replies with pre-write definitions; until the revision moves on, that reply reports the old source.
  let tokenStoredAt = $state<string | null>(null);
  let firecrawlKey = $state("");
  let firecrawlEndpoint = $state("");
  let firecrawlConfigured = $state(false);
  let busy = $state(false);
  let error = $state("");
  let notice = $state("");
  let service = $state<"searxng" | "firecrawl" | "exa" | "reader">("searxng");
  let memoryStatus = $state("");
  let active = true;
  $effect(() => () => { active = false; });
  function checkTarget() {
    if (!active || controller.machineId !== machineId || controller.profile !== profile) throw new Error("The settings target changed; reopen this page before saving.");
  }
  function failure(message: string, cause: unknown) {
    return `${message} ${cause instanceof Error ? cause.message : String(cause)}`;
  }
  async function refresh() {
    await controller.load(machineId, profile);
    checkTarget();
    if (!controller.snapshot || controller.error) throw new Error(controller.error || "Native settings are unavailable.");
  }
  const local = $derived((store.machine(machineId)?.machine.transport.kind ?? (machineId === "local" ? "local" : "")) === "local");
  const settings = $derived(controller.snapshot?.settings ?? []);
  const backendSetting = $derived(settings.find(item => item.key === "memory.backend"));
  const scopingSetting = $derived(settings.find(item => item.key === "hindsight.scoping"));
  // Redacted, so `source` is the only presence signal: "default" means no layer supplies a token.
  // A rejected save still reports its machine source, alongside its error.
  const tokenSetting = $derived(settings.find(item => item.key === "hindsight.apiToken"));
  const tokenSaved = $derived(!!tokenSetting && !tokenSetting.error && (tokenSetting.source !== "default" || controller.snapshot?.revision === tokenStoredAt));
  const searchSetting = $derived(settings.find(item => item.key === "modelRoles.web"));
  const searchBlocked = $derived(busy || controller.saving || !searchSetting || !!searchSetting.locked);
  const serviceSettings = $derived(settings.filter(item => !["object", "record", "array"].includes(item.value_type) && (service === "reader" ? item.key === "web_search.enabled" || item.key === "providers.fetch" || item.key === "modelRoles.web" : item.key.startsWith(`${service}.`))));
  async function workflow(name: string, parameters: Record<string, unknown> = {}) {
    checkTarget();
    const result = await controller.request({ action: "workflow", workflow: name, parameters, confirmed: true });
    checkTarget();
    if (result.kind !== "workflow") throw new Error("Unexpected native response");
    return result.data;
  }
  async function load() {
    busy = true; error = "";
    try {
      await refresh();
      const value = (key: string) => { const setting = controller.snapshot?.settings.find(item => item.key === key); return setting ? inputValue(setting) : ""; };
      backend = value("memory.backend"); apiUrl = value("hindsight.apiUrl"); bankId = value("hindsight.bankId"); scoping = value("hindsight.scoping");
      if (services) {
        const status = await workflow("services.status") as { firecrawl: { configured: boolean; endpoint: string | null } };
        firecrawlConfigured = status.firecrawl.configured; firecrawlEndpoint = status.firecrawl.endpoint ?? "";
      }
    } catch (cause) { if (active) error = failure("Could not read this machine’s native service configuration.", cause); }
    finally { busy = false; }
  }
  $effect(() => { machineId; profile; services; token = ""; tokenStoredAt = null; firecrawlKey = ""; void load(); });
  async function apply(change: NativeSettingChange) {
    // An earlier save's follower may be reloading, which blocks the controller; a fresh read
    // supersedes it. Read again if a newer follower read started meanwhile.
    do await refresh(); while (controller.loading);
    if (!await controller.apply("machine", change)) throw new Error(controller.error || "Native save failed.");
    checkTarget();
    return confirmMachineSave(controller.snapshot?.settings.find(item => item.key === change.key), change);
  }
  async function saveMemory() {
    if (busy) return;
    busy = true; error = ""; notice = "";
    try {
      if (backend === "hindsight") {
        const url = new URL(apiUrl);
        if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.search || url.hash) throw new Error("Invalid endpoint");
        await apply({ op: "set", key: "hindsight.apiUrl", value: apiUrl });
        await apply(bankId.trim() ? { op: "set", key: "hindsight.bankId", value: bankId.trim() } : { op: "inherit", key: "hindsight.bankId" });
        await apply({ op: "set", key: "hindsight.scoping", value: scoping });
        if (token) { if (!local) throw new Error("Local only"); await apply({ op: "set", key: "hindsight.apiToken", value: token }); tokenStoredAt = controller.snapshot?.revision ?? null; token = ""; }
      }
      const effective = await apply({ op: "set", key: "memory.backend", value: backend });
      notice = effective === backend ? "Saved. Start a new session to use it." : "Saved, but another setting overrides it. See its source below.";
      memoryStatus = "";
    } catch (cause) { if (active) error = failure("Native memory save did not complete; earlier fields may already be saved.", cause); }
    finally { token = ""; busy = false; }
  }
  async function checkMemory() {
    if (busy) return;
    busy = true; error = ""; memoryStatus = "";
    try {
      const result = await workflow("memory.status") as { backend?: string; profileManaged?: boolean; requiresSession?: boolean; message?: string };
      memoryStatus = result.profileManaged ? "Local memory is managed for Oh My Pi on this machine." : result.backend === "off" ? "Memory is off." : `${result.backend ?? "Remote"} backend is selected. It connects when a session starts.`;
    } catch (cause) { if (active) error = failure("Could not inspect native memory status.", cause); }
    finally { busy = false; }
  }
  async function checkHindsight() {
    if (busy) return;
    busy = true; error = ""; memoryStatus = "";
    try {
      const result = await workflow("memory.check") as { connected?: boolean; bankAccessible?: boolean };
      if (!result.connected || !result.bankAccessible) throw new Error("Bank inaccessible");
      memoryStatus = "Connected to Hindsight.";
    } catch (cause) { if (active) error = failure("Hindsight connection or bank access failed; this check does not create a missing bank.", cause); }
    finally { busy = false; }
  }
  async function saveFirecrawl() {
    if (!local || busy) return;
    busy = true; error = ""; notice = "";
    const endpoint = firecrawlEndpoint.trim();
    const replacingKey = !!firecrawlKey;
    try {
      if (endpoint) await workflow("services.firecrawl_endpoint", { endpoint });
      if (firecrawlKey) await workflow("credentials.set_key", { provider: "firecrawl", secret: firecrawlKey });
      firecrawlKey = "";
      await load();
      checkTarget();
      if (error) throw new Error(error);
      if (endpoint && firecrawlEndpoint !== endpoint || replacingKey && !firecrawlConfigured) throw new Error("The saved connection could not be confirmed by native readback.");
      notice = "Firecrawl saved. Start a new session to use it.";
    } catch (cause) { if (active) error = failure("Could not save Firecrawl configuration; endpoint or credential may already be saved.", cause); }
    finally { firecrawlKey = ""; busy = false; }
  }
  async function useSearch(engine: "searxng" | "firecrawl" | "exa") {
    if (searchBlocked) return;
    busy = true; error = ""; notice = "";
    try {
      const effective = await apply({ op: "set", key: "modelRoles.web", value: `web/${engine}` });
      const label = engine === "firecrawl" ? "Firecrawl" : engine === "exa" ? "Exa" : "SearXNG";
      notice = effective === `web/${engine}` ? `${label} selected. Start a new session to use it.` : "Saved, but another setting overrides it.";
    } catch (cause) { if (active) error = failure("Could not save the native web search provider.", cause); }
    finally { busy = false; }
  }
</script>

<section class="setup" aria-label={services ? "Web search and tool services" : "Memory setup"}>
  <header><p>{services ? "Choose a service to configure. Credentials stay on this machine." : "Choose a memory backend, then configure it."}</p><button class="btn ghost sm" disabled={busy} onclick={load}>Refresh</button></header>
  {#if error}<p class="failure" role="alert">{error}</p>{/if}{#if notice}<p class="notice" role="status">{notice}</p>{/if}
  {#if controller.error && !error}<p class="failure" role="alert">{controller.error}</p>{/if}
  {#if services && !searchSetting && !busy}<p role="status">This runtime does not expose a writable search-provider setting. Update Noli before selecting a provider.</p>{/if}
  {#if services}
    <div class="service-picker" role="group" aria-label="Tool service">{#each [{id: "searxng", label: "SearXNG", detail: "Private web search"}, {id: "firecrawl", label: "Firecrawl", detail: "Search & website reading"}, {id: "exa", label: "Exa", detail: "Neural search"}, {id: "reader", label: "Web defaults", detail: "Search & reader behavior"}] as item}<button type="button" class:active={service === item.id} aria-pressed={service === item.id} onclick={() => service = item.id as typeof service}><strong>{item.label}</strong><span>{item.detail}</span></button>{/each}</div>
    <div class="service-panel">
    {#if service === "firecrawl"}
      <h3>Firecrawl</h3><p>{firecrawlConfigured ? "A private API key is saved. Enter a new key only to replace it." : "Add an API key, or use native keyless mode."}</p>
      <label>API endpoint<input class="input" type="url" bind:value={firecrawlEndpoint} disabled={!local || busy} placeholder="https://api.firecrawl.dev/v2" /></label><p>Optional: use the URL of your self-hosted Firecrawl server.</p>
      <label>API key<input class="input" type="password" bind:value={firecrawlKey} disabled={!local || busy} autocomplete="new-password" placeholder={firecrawlConfigured ? "Keep saved key" : "Enter API key"} /></label>
      <div class="actions"><button class="btn primary" disabled={!local || busy || (!firecrawlKey && !firecrawlEndpoint.trim())} onclick={saveFirecrawl}>Save connection</button><button class="btn ghost" disabled={searchBlocked || !searchSetting?.choices.includes("web/firecrawl")} onclick={() => useSearch("firecrawl")}>Use for web search</button></div>
      {#if !local}<p>Change credentials and this endpoint from the machine’s local Noli connection.</p>{/if}
    {:else}
      <h3>{service === "searxng" ? "SearXNG" : service === "exa" ? "Exa" : "Web defaults"}</h3>
      {#if service === "searxng"}<p>Connect your SearXNG instance using its base URL. Enable JSON results on your search server.</p>{/if}
      {#each serviceSettings as setting (setting.key)}<SettingRow {setting} {local} disabled={busy || controller.saving} global={false} save={change => controller.apply("machine", change)} resolve={change => controller.resolve(change)} />{:else}<p>This runtime does not expose configuration for this service. Search Advanced for additional integrations.</p>{/each}
      {#if service === "searxng" || service === "exa"}<button class="btn ghost" disabled={searchBlocked || !searchSetting?.choices.includes(`web/${service}`)} onclick={() => useSearch(service === "exa" ? "exa" : "searxng")}>Use for web search</button>{/if}
    {/if}
    </div>
  {:else if backendSetting}
    <label>Memory backend<select use:styledSelect class="select" bind:value={backend} disabled={busy || !!backendSetting.locked}>{#each backendSetting.choices as choice}{#if typeof choice === "string"}<option value={choice}>{choice}</option>{/if}{/each}</select></label>
    {#if backendSetting.status !== "applied"}<p role="status">{backendSetting.status === "pending" ? "Saved; applies to your next native session." : "Another configuration layer may override this preference. Inspect Advanced for details."}</p>{/if}
    {#if backend === "hindsight"}
      <label>Hindsight API URL<input class="input" type="url" bind:value={apiUrl} disabled={busy} placeholder="https://memory.example.com" /></label>
      <label>Bank ID<input class="input" bind:value={bankId} disabled={busy} placeholder="Use native default bank" /></label>
      {#if scopingSetting}<label>Bank scoping<select use:styledSelect class="select" bind:value={scoping} disabled={busy}>{#each scopingSetting.choices as choice}{#if typeof choice === "string"}<option value={choice}>{choice}</option>{/if}{/each}</select></label><p>{scopingSetting.description}</p>{/if}
      <label>API token<input class="input" type="password" bind:value={token} disabled={busy || !local} autocomplete="new-password" placeholder={tokenSaved ? "Leave empty to keep the saved token" : "Enter API token"} /></label>
      {#if tokenSetting}<p role="status">{tokenSetting.error ? `The last token change was rejected: ${tokenSetting.error}` : tokenSaved ? "A token is configured for this machine." : `No token is configured for this machine. Noli’s Oh My Pi does not read ~/.omp/agent/.env, and tokens do not sync between machines${local ? ": enter it here if your Hindsight server requires one." : "."}`}</p>{/if}
      {#if !local}<p>Set tokens from this machine’s local Noli connection. Non-secret memory preferences remain editable remotely.</p>{/if}
    {/if}
    <div class="actions"><button class="btn primary" disabled={busy || !!backendSetting.locked} onclick={saveMemory}>Save memory</button>{#if backendSetting.value === "hindsight"}<button class="btn ghost" disabled={busy} onclick={checkHindsight}>Check connection</button>{/if}</div>
    <details><summary>Memory status</summary><button class="btn ghost sm" disabled={busy} onclick={checkMemory}>Inspect status</button></details>
    {#if memoryStatus}<p role="status">{memoryStatus}</p>{/if}
  {:else}<p>The installed native runtime does not expose a memory backend setting.</p>{/if}
</section>
<style>
  .setup { margin: 0 0 24px; }
  header { display: flex; gap: 12px; align-items: start; } header > p { flex: 1; margin-top: 0; }
  h3 { margin: 0; font-size: var(--fs-md); }
  p { font-size: var(--fs-sm); color: var(--muted); line-height: 1.6; }
  label { display: flex; flex-direction: column; gap: 8px; margin: 18px 0; font-size: var(--fs-sm); max-width: 520px; }
  .service-picker { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 10px; margin: 20px 0; }
  .service-picker button { text-align: left; background: var(--panel); border: 1px solid var(--border); border-radius: var(--radius-lg); padding: 14px; min-height: 68px; }
  .service-picker button:hover { background: var(--panel-hover); }
  .service-picker button.active { border-color: var(--accent); background: var(--accent-soft); }
  .service-picker strong, .service-picker span { display: block; font-size: var(--fs-sm); }
  .service-picker span { margin-top: 4px; color: var(--muted); }
  .service-panel { border: 1px solid var(--border); border-radius: var(--radius-lg); padding: 20px; }
  .service-panel :global(.setting-row) { padding-left: 0; padding-right: 0; }
  summary { cursor: pointer; color: var(--muted); font-size: var(--fs-sm); margin: 16px 0; }
  @media (max-width: 500px) { .service-panel { padding: 16px; } .service-picker { gap: 8px; } .service-picker button { padding: 12px; } }
  .actions { display: flex; flex-wrap: wrap; gap: 8px; margin: 12px 0; }
  .failure { color: var(--bad); } .notice { color: var(--ok); }
</style>
