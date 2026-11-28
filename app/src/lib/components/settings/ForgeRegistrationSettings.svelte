<script lang="ts">
  import { untrack } from "svelte";
  import { store } from "$lib/store.svelte";
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import type { ForgeOrigin, ForgePublicRegistration, PreferenceChange, PreferenceScope } from "@melonsmasher/noli-contracts";

  let { origin, machineId, setup = false, onsaved, onbusy }: { origin: ForgeOrigin; machineId: string; setup?: boolean; onsaved?: () => void | Promise<void>; onbusy?: (busy: boolean) => void } = $props();
  let clientId = $state("");
  let redirectUri = $state("http://127.0.0.1:48901/callback");
  let busy = $state(false);
  let error = $state("");
  let notice = $state("");
  let generation = 0;
  const entry = $derived(store.preferences[machineId]?.entries.find(value => value.key.field === "forge_registration" && value.key.origin === origin.id));
  // Fleet preferences need an authorized settings-sync group. Without one the app is
  // saved on the machine that signs in; the account's credential carries its Client ID.
  const target = $derived<PreferenceScope>(scope.fleet && store.preferences[machineId]?.sync.group_id ? "fleet" : "this_machine");
  const machineOnly = $derived(scope.fleet && target === "this_machine");
  const registration = $derived.by((): ForgePublicRegistration | null => {
    const value = target === "fleet" ? entry?.conflict ? null : entry?.fleet?.mode === "set" ? entry.fleet.value : entry?.default_value : entry?.effective;
    return value?.field === "forge_registration" ? value.value : null;
  });
  const ownerKey = $derived(JSON.stringify([scope.target, target, machineId, origin, store.servers[machineId]?.generation, store.servers[machineId]?.info?.server_id]));
  const unavailable = $derived(busy || scope.busy || !store.isConnected(machineId) || !store.preferencesCurrent(machineId));
  $effect(() => store.watchPreferences(machineId));
  $effect.pre(() => {
    ownerKey;
    untrack(() => { generation++; busy = false; });
    return () => { generation++; };
  });
  $effect(() => {
    ownerKey; JSON.stringify(entry);
    const value = registration;
    untrack(() => { error = ""; notice = ""; clientId = value?.client_id ?? ""; redirectUri = value?.provider === "gitlab" ? value.redirect_uri : "http://127.0.0.1:48901/callback"; });
  });
  async function change(change: PreferenceChange) {
    if (unavailable) return;
    const id = machineId; const key = ownerKey; const epoch = generation; const server = store.servers[id]; const preferenceScope = target; const fallback = machineOnly;
    const current = () => epoch === generation && key === ownerKey && store.servers[id] === server && store.isConnected(id) && store.preferencesCurrent(id);
    busy = true; onbusy?.(true); error = ""; notice = "";
    try {
      const result = await store.applyPreferences(id, preferenceScope, [{ key: { field: "forge_registration", origin: origin.id }, change }], "Sign-in app", current);
      if (!current()) return;
      if (result === "ok") { notice = fallback ? `Sign-in app saved on ${store.machineLabel(id)}.` : "Sign-in app saved."; busy = false; onbusy?.(false); await onsaved?.(); }
      else if (current()) error = "Couldn't save the app. Please try again.";
    } catch (cause) { if (current()) error = cause instanceof Error ? cause.message : "Couldn't save the app."; }
    finally { if (current()) { busy = false; onbusy?.(false); } }
  }
  function save() {
    const id = clientId.trim();
    if (origin.provider === "github" ? !/^[A-Za-z0-9_.-]{1,256}$/.test(id) : !id || id.length > 4096 || /[^\x21-\x7e]/.test(id)) { error = "Enter the public Client ID from your Noli app."; return; }
    if (origin.provider === "gitlab") {
      try {
        const url = new URL(redirectUri);
        if (url.protocol !== "http:" || url.hostname !== "127.0.0.1" || !url.port || Number(url.port) <= 0 || url.username || url.password || url.search || url.hash || url.href !== redirectUri || /[\\\u0000-\u0020\u007f]/.test(redirectUri)) throw new Error();
      } catch { error = "Use an exact http://127.0.0.1 callback with a port and no query or fragment."; return; }
    }
    const value: ForgePublicRegistration = origin.provider === "github" ? { provider: "github", client_id: id } : { provider: "gitlab", client_id: id, redirect_uri: redirectUri };
    void change({ mode: "set", value: { field: "forge_registration", value } });
  }
  async function copyRedirect() {
    try { await navigator.clipboard.writeText(redirectUri); notice = "Redirect URI copied."; }
    catch { error = "Couldn't copy. Select the redirect URI and copy it manually."; }
  }
</script>

<div class="sign-in-app">
  {#if setup}
    <h3>Set up browser sign-in</h3>
    <p class="hint">A one-time setup for this host. Your app needs only a public Client ID — never a client secret.</p>
    <ol>
      <li><button type="button" class="btn ghost sm" onclick={() => store.openLink(`${origin.web_base}${origin.provider === "gitlab" ? "/-/user_settings/applications" : "/settings/apps/new"}`)}>Create a Noli app on {origin.provider === "github" ? "GitHub" : "GitLab"}</button></li>
      <li>{origin.provider === "gitlab" ? "Uncheck Confidential, select the api scope, and use the redirect URI below." : "Enable Device Flow for the app. Give it access to the repositories and Projects you want to use."}</li>
      <li>Paste its Client ID below.</li>
    </ol>
  {/if}
  {#if machineOnly}<p class="hint" role="note">This Client ID is saved on {store.machineLabel(machineId)} only.</p>{/if}
  <form onsubmit={event => { event.preventDefault(); save(); }}>
    {#if origin.provider === "gitlab"}<label>Redirect URI<div class="copy-row"><input class="input" bind:value={redirectUri} spellcheck="false" autocomplete="off" disabled={unavailable} /><button type="button" class="btn ghost sm" onclick={copyRedirect}>Copy</button></div></label>{/if}
    <label>Client ID<input class="input" bind:value={clientId} required autocomplete="off" spellcheck="false" disabled={unavailable} maxlength={origin.provider === "github" ? 256 : 4096} /></label>
    <div class="actions"><button class="btn primary" type="submit" disabled={unavailable || !clientId.trim()}>{busy ? "Saving…" : setup ? "Save & sign in" : "Save app"}</button>{#if !setup}<button class="btn ghost sm" type="button" disabled={unavailable || !registration} onclick={() => change({ mode: "set", value: { field: "forge_registration", value: null } })}>Disable browser sign-in</button>{/if}</div>
  </form>
  {#if error}<p class="error" role="alert">{error}</p>{/if}{#if notice}<p class="hint" role="status">{notice}</p>{/if}
</div>

<style>
  .sign-in-app { min-width: 0; } h3 { font-size: var(--fs-sm); margin: 0 0 8px; } .hint, li { color: var(--muted); font-size: var(--fs-sm); line-height: 1.6; } ol { padding-left: 22px; display: grid; gap: 10px; } form, label { display: grid; gap: 7px; } form { gap: 14px; } label { font-size: var(--fs-sm); } .input { width: 100%; min-width: 0; } .actions, .copy-row { display: flex; gap: 8px; flex-wrap: wrap; } .copy-row .input { flex: 1; min-width: 160px; } .error { color: var(--bad); font-size: var(--fs-sm); } button:focus-visible, input:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
</style>
