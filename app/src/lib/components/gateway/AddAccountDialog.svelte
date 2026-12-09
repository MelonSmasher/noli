<script lang="ts">
  import { untrack } from "svelte";
  import { openLink } from "$lib/api";
  import { gatewayFor, type MachineGateway } from "$lib/gateway.svelte";
  import { toasts } from "$lib/toasts.svelte";
  import { store } from "$lib/store.svelte";
  import { validEndpoint } from "$lib/endpoint";
  import type { AccountView, FleetGrantView, KeyCheck, LoginOption, LoginProvider, LoginView, ProviderKind, SyncChoice } from "@melonsmasher/noli-contracts";
  import Icon from "../Icon.svelte";
  import ProviderMark from "./ProviderMark.svelte";
  import { markFor } from "@melonsmasher/noli-presentation/brand";
  import Skeleton from "../loading/Skeleton.svelte";

  let { machineId, onclose, reconnectAccount = null, chooseMachine = false, onruntime }: { machineId: string; onclose: (added: AccountView | null) => void; reconnectAccount?: AccountView | null; chooseMachine?: boolean; onruntime: (machineId: string, provider: LoginProvider) => void } = $props();
  // The overview filter is never an implicit credential target.
  let machineChoice = $state("");
  const selectedMachineId = $derived(chooseMachine && !reconnectAccount ? machineChoice : machineId);
  const gateway = $derived(gatewayFor(selectedMachineId));
  const selectedMachine = $derived(store.machines.find(view => view.machine.id === selectedMachineId));
  const machineName = $derived(selectedMachine?.machine.label ?? selectedMachineId);
  const machineReady = $derived(!!selectedMachineId && (selectedMachine ? selectedMachine.state.state === "connected" : !chooseMachine));
  let grants = $state<FleetGrantView[] | null>(null);
  let grantsError = $state("");
  let grantsTarget = $state.raw<MachineGateway | null>(null);
  let optionsTarget = $state.raw<MachineGateway | null>(null);
  let observedFleet = $state.raw<FleetGrantView[] | null>(null);
  const secretPeers = $derived(grants?.filter(peer => peer.domains.includes("gateway.secrets")) ?? []);
  const verifiedRecipients = $derived(grantsTarget === gateway && Array.isArray(grants) && secretPeers.every(peer => !!peer.peer && !!peer.machine_label.trim()) && new Set(secretPeers.map(peer => peer.peer)).size === secretPeers.length);
  let sync = $state<SyncChoice>(untrack(() => chooseMachine ? "this_machine" : "fleet"));
  const credentialSync = $derived<SyncChoice>(reconnectAccount ? reconnectAccount.synced.kind === "this_machine_only" ? "this_machine" : "fleet" : sync);
  const canHandoff = $derived(machineReady && (credentialSync === "this_machine" || verifiedRecipients));

  let dialog = $state<HTMLDialogElement | null>(null);
  let options = $state<LoginOption[] | null>(null);
  let optionsError = $state("");
  let optionsRetry = $state(0);
  let loginId = $state<string | null>(null);
  let handoffLogin = $state<string | null>(null);
  let startedLogin = $state<LoginView | null>(null);
  type Attempt = { target: MachineGateway; generation: number; id: string | null; abandoned: boolean; cancelling: Promise<boolean> | null };
  let attempt = $state.raw<Attempt | null>(null);
  let loginGeneration = 0;
  let live = true;
  let closing = false;
  let cancelling = $state(false);
  let cancellationRequested = $state(false);
  let authorizationCode = $state("");
  let submittingCode = $state(false);
  // The link and device code stay visible after the phase moves on to waiting.
  let handoff = $state<{ url: string; code: string | null; acceptsInput: boolean } | null>(null);
  let key = $state("");
  let accountLabel = $state("");
  let urlCopyStatus = $state<"idle" | "copied" | "failed">("idle");
  // Your own OpenAI-compatible server (Ollama, llama.cpp, a hosted API…); its key is optional.
  let useEndpoint = $state(false);
  let endpoint = $state("");
  let check = $state<KeyCheck | null>(null);
  // Anthropic organization-scoped keys name a workspace on every request.
  let workspace = $state("");
  // The exact key, endpoint and workspace `check` describes; a result never validates different input.
  let checkedKey = $state("");
  let checkedEndpoint = $state<string | null>(null);
  let checkedWorkspace = $state<string | null>(null);
  let checkedTarget = $state.raw<MachineGateway | null>(null);
  let checking = $state(false);
  let chosen = $state<ProviderKind | null>(null);
  let saving = $state(false);
  let error = $state("");

  const login = $derived<LoginView | null>(loginId ? (attempt?.target ?? gateway).logins[loginId] ?? startedLogin : startedLogin);
  const phase = $derived(login?.phase.phase ?? null);
  const acceptsInput = $derived(!cancellationRequested && (login?.phase.phase === "open_browser" ? login.phase.accepts_input === true : handoff?.acceptsInput === true && phase === "waiting_for_approval"));
  const nativeOptions = $derived(options?.filter(option => option.provider === "claude" || option.provider === "codex") ?? []);
  const signIns = $derived(nativeOptions.filter(option => option.method.method !== "unsupported"));
  const METERED = new Set<ProviderKind>(["anthropic", "open_ai", "gemini", "xai", "kimi", "opencode", "open_ai_compatible"]);
  // A result only counts for the exact key, endpoint and workspace it checked.
  const target = $derived(useEndpoint ? endpoint.trim() : null);
  const anthropicKey = $derived(!useEndpoint && key.trim().startsWith("sk-ant-api"));
  const workspaceTarget = $derived(anthropicKey && workspace.trim() ? workspace.trim() : null);
  const works = $derived(check?.result.result === "works" && check.provider != null && METERED.has(check.provider) && checkedKey === key.trim() && checkedEndpoint === target && checkedWorkspace === workspaceTarget && checkedTarget === gateway ? check.result : null);
  const PROVIDER_LABEL: Partial<Record<ProviderKind, string>> = { anthropic: "Anthropic", open_ai: "OpenAI", gemini: "Google Gemini / Vertex", xai: "xAI", kimi: "Moonshot", opencode: "OpenCode Zen", open_ai_compatible: "Other (OpenAI-compatible)" };
  const SIGN_IN_FOR: Partial<Record<ProviderKind, LoginProvider>> = { anthropic: "claude", open_ai: "codex" };
  const nativeLabel = (provider: LoginProvider) => provider === "claude" ? "Claude Code" : "Codex";

  $effect(() => { if (dialog && !dialog.open) dialog.showModal(); });
  $effect(() => { if (machineReady) return gateway.watch(); });
  $effect(() => {
    const selected = gateway, owned = attempt;
    if (owned && owned.target !== selected) abandon(owned);
  });
  // A connection flap refreshes observations but never abandons the selected machine's login.
  $effect(() => {
    const origin = gateway;
    return () => untrack(() => { clearTargetInput(); if (attempt?.target === origin) abandon(attempt); });
  });
  $effect(() => {
    const origin = gateway;
    const ready = machineReady;
    let current = true;
    untrack(() => {
      grants = null; grantsTarget = null; grantsError = "";
      observedFleet = origin.fleet;
      if (!ready) return;
      // These are the selected host's grants, not the overview's machine roster.
      void origin.call({ op: "fleet.grants" }).then(list => {
        if (current) { grants = list; grantsTarget = origin; }
      }, failure => { if (current) grantsError = message(failure); });
    });
    return () => { current = false; };
  });
  $effect(() => {
    const origin = gateway;
    const ready = machineReady;
    optionsRetry;
    options = null; optionsTarget = null; optionsError = "";
    if (!ready) return;
    let current = true;
    void origin.call({ op: "login.providers" }).then(list => { if (current) { options = list; optionsTarget = origin; } }, failure => { if (current) optionsError = message(failure); });
    return () => { current = false; };
  });
  // Follow grant changes already delivered by the shared selected-host watch.
  // Never authorize from an old cached stream snapshot before fleet.grants succeeds.
  $effect(() => {
    const origin = gateway, streamed = origin.fleet;
    if (grantsTarget === origin && streamed !== null && streamed !== observedFleet) {
      observedFleet = streamed; grants = streamed;
    }
  });
  $effect(() => () => { live = false; clearTargetInput(); if (attempt) abandon(attempt); });
  // Retain streamed browser/device progress; opening the browser is a user action.
  $effect(() => {
    if (login?.phase.phase === "open_browser" && handoffLogin !== login.login_id) {
      handoffLogin = login.login_id;
      handoff = { url: login.phase.url, code: login.phase.code ?? null, acceptsInput: login.phase.accepts_input === true };
    }
  });
  $effect(() => { if (phase === "done" || phase === "failed" || phase === "finishing") authorizationCode = ""; });

  function clearTargetInput() {
    checkGeneration++; clearTimeout(checkTimer);
    key = ""; endpoint = ""; workspace = ""; accountLabel = ""; authorizationCode = "";
    check = null; checkedKey = ""; checkedEndpoint = null; checkedWorkspace = null; checkedTarget = null;
    chosen = null; checking = false; error = "";
  }

  function selectMachine(event: Event) {
    if (saving) return;
    if (attempt) abandon(attempt);
    clearTargetInput();
    machineChoice = (event.currentTarget as HTMLSelectElement).value;
    sync = "this_machine";
  }

  function openRuntime(provider: LoginProvider) {
    const id = selectedMachineId;
    if (!id) return;
    close();
    onruntime(id, provider);
  }

  function message(failure: unknown) { return failure instanceof Error ? failure.message : String(failure); }

  async function launchBrowser(url: string) {
    const owned = attempt;
    try { await openLink(url); }
    catch (failure) { if (live && !closing && attempt === owned) error = `Couldn't open your browser: ${message(failure)}`; }
  }

  async function copySignInUrl() {
    if (!handoff) return;
    const owned = attempt;
    try {
      await navigator.clipboard.writeText(handoff.url);
      if (live && !closing && attempt === owned) urlCopyStatus = "copied";
    } catch { if (live && !closing && attempt === owned) urlCopyStatus = "failed"; }
  }

  async function signIn(provider: LoginProvider) {
    const selected = gateway;
    // A machine selection can reach this action before effect cleanup runs.
    // Retire its old fence synchronously, while its continuation keeps cancellation ownership.
    if (attempt && attempt.target !== selected) abandon(attempt);
    if (attempt || saving || closing || !live || optionsTarget !== selected || !canHandoff || !signIns.some(option => option.provider === provider)) return;
    if (reconnectAccount && SIGN_IN_FOR[reconnectAccount.provider] !== provider) return;
    const owned: Attempt = { target: selected, generation: ++loginGeneration, id: null, abandoned: false, cancelling: null };
    attempt = owned;
    error = ""; urlCopyStatus = "idle";
    // Accept locally before the start acknowledgement; a second click is unsafe.
    startedLogin = { login_id: `pending-${owned.generation}`, provider_label: nativeLabel(provider), phase: { phase: "starting" }, started_ms: Date.now(), updated_ms: Date.now() };
    try {
      const started = await owned.target.call({ op: "login.start", provider, reconnect_account: reconnectAccount?.id ?? null, sync: credentialSync });
      owned.id = started.login_id;
      if (owned.abandoned || !live || closing || attempt !== owned || gateway !== owned.target) {
        await cancelOwned(owned);
        return;
      }
      startedLogin = started; loginId = started.login_id;
      if (started.phase.phase === "open_browser") {
        handoffLogin = started.login_id;
        handoff = { url: started.phase.url, code: started.phase.code ?? null, acceptsInput: started.phase.accepts_input === true };
      }
    } catch (failure) {
      if (attempt === owned && live && !closing) { resetLogin(owned); error = message(failure); }
    }
  }

  function resetLogin(owned = attempt) {
    if (attempt !== owned) return;
    attempt = null; loginId = null; startedLogin = null; handoffLogin = null; handoff = null;
    authorizationCode = ""; submittingCode = false; cancelling = false; cancellationRequested = false;
  }

  function abandon(owned: Attempt) {
    owned.abandoned = true;
    const terminal = owned.id ? owned.target.logins[owned.id]?.phase.phase ?? (attempt === owned ? startedLogin?.phase.phase : null) : null;
    if (terminal === "done" || terminal === "failed") { resetLogin(owned); return; }
    // The continuation retains ownership when start has not acknowledged yet.
    resetLogin(owned);
    if (owned.id) void cancelOwned(owned);
  }

  async function cancelOwned(owned: Attempt): Promise<boolean> {
    if (!owned.id) return true;
    if (owned.cancelling) return owned.cancelling;
    const pending = (async () => {
      try {
        await owned.target.call({ op: "login.cancel", login_id: owned.id! });
        if (attempt === owned) { resetLogin(owned); error = ""; }
        return true;
      } catch (failure) {
        const detail = `Couldn't cancel sign-in: ${message(failure)}`;
        if (live && !closing && attempt === owned) error = detail;
        else toasts.push({ level: "error", message: detail, action: { label: "Retry cancellation", run: async () => { await cancelOwned(owned); } } });
        return false;
      } finally { owned.cancelling = null; if (attempt === owned) cancelling = false; }
    })();
    owned.cancelling = pending;
    return pending;
  }

  async function cancelSignIn() {
    const owned = attempt;
    authorizationCode = "";
    if (!owned) { resetLogin(); return; }
    if (phase === "done" || phase === "failed") { resetLogin(owned); return; }
    owned.abandoned = true;
    cancellationRequested = true;
    cancelling = true;
    if (owned.id) await cancelOwned(owned);
  }

  async function submitAuthorizationCode() {
    const owned = attempt;
    if (!owned?.id || owned.abandoned || !machineReady || submittingCode || !acceptsInput) return;
    const code = authorizationCode;
    authorizationCode = "";
    if (!code.trim() || code.length > 4096 || /[\r\n]/.test(code)) { error = "Enter the authorization code from the official sign-in page (up to 4096 characters, on one line)."; return; }
    submittingCode = true; error = "";
    try { await owned.target.call({ op: "login.input", login_id: owned.id, code }); }
    catch (failure) { if (attempt === owned && live && !closing) error = `Couldn't submit authorization code: ${message(failure)}`; }
    finally { if (attempt === owned) submittingCode = false; }
  }

  let checkTimer: ReturnType<typeof setTimeout> | undefined;
  let checkGeneration = 0;
  function keyChanged() {
    // Any edit retires an in-flight check, so its result can't validate the new input.
    checkGeneration++;
    check = null; checkedKey = ""; checkedEndpoint = null; checkedWorkspace = null; checkedTarget = null;
    chosen = null; error = ""; checking = false;
    clearTimeout(checkTimer);
    if (machineReady && (useEndpoint ? validEndpoint(endpoint.trim()) : key.trim().length >= 12)) checkTimer = setTimeout(() => void runCheck(useEndpoint ? "open_ai_compatible" : null), 350);
  }

  function toggleEndpoint() {
    useEndpoint = !useEndpoint;
    if (!useEndpoint) endpoint = "";
    keyChanged();
  }

  async function runCheck(provider: ProviderKind | null) {
    if (!machineReady || saving || closing || !live) return;
    const origin = gateway;
    const generation = ++checkGeneration;
    const secret = key.trim();
    const base = target;
    const workspaceId = workspaceTarget;
    checking = true;
    try {
      const result = await origin.call({ op: "keys.check", secret, provider, base_url: base, workspace_id: workspaceId });
      if (generation === checkGeneration && gateway === origin && live && !closing) { check = result; checkedKey = secret; checkedEndpoint = base; checkedWorkspace = workspaceId; checkedTarget = origin; }
    } catch (failure) { if (generation === checkGeneration && live && !closing) error = message(failure); }
    finally { if (generation === checkGeneration) checking = false; }
  }

  async function pick(provider: ProviderKind) { chosen = provider; await runCheck(provider); }

  async function save() {
    const provider = check?.provider ?? chosen;
    if (!works || !provider || saving || !canHandoff || closing || !live) return;
    const origin = gateway;
    saving = true; error = "";
    try {
      const account = await origin.call({ op: "keys.add", secret: checkedKey, provider, label: accountLabel.trim() || works.suggested_label, base_url: checkedEndpoint, workspace_id: checkedWorkspace, sync: credentialSync });
      if (live && !closing && gateway === origin) { key = ""; close(account); }
    } catch (failure) { if (live && !closing && gateway === origin) error = message(failure); }
    finally { saving = false; }
  }

  function close(added: AccountView | null = null) {
    if (closing) return;
    closing = true;
    clearTargetInput();
    if (attempt) abandon(attempt);
    dialog?.close();
    onclose(added);
  }
</script>

<dialog bind:this={dialog} class="add-account" aria-labelledby="add-account-title" oncancel={event => { event.preventDefault(); close(); }}>
  {#if login && phase}
    {@const failed = login.phase.phase === "failed" ? login.phase : null}
    {@const done = login.phase.phase === "done" ? login.phase : null}
    <section class="progress-view" aria-live="polite">
      <div class="mark" class:ok={done} class:bad={failed}>
        {#if done}<Icon name="check" size={28} />{:else if failed}<Icon name="x" size={26} />{:else}<span class="loading-delay" aria-hidden="true"><Skeleton width="28px" height="14px" /></span>{/if}
      </div>
      <h1 id="add-account-title">
        {#if done}Connected{:else if failed}Couldn't connect{:else if cancelling}Cancelling sign-in{:else if phase === "finishing"}Almost there{:else if handoff}Continue in your browser{:else}Starting sign-in{/if}
      </h1>
      <p class="lede">
        {#if done}{done.account.label}{done.account.plan ? ` · ${done.account.plan}` : ""} {done.warning ? "has been saved." : `is ready with ${done.models} models.`}
        {:else if failed}{failed.message}
        {:else if phase === "finishing"}Setting up {login.provider_label}…
        {:else if handoff}Open your browser to complete the official client’s sign-in. This window updates on its own; OMP remains the agent.
        {:else}Waiting for {login.provider_label} to start its sign-in…{/if}
      </p>
      <p class="hint">Sign-in machine: {machineName}</p>
      {#if done?.warning}<p class="problem" role="alert">{done.warning}</p>{/if}
      {#if acceptsInput && !done && !failed && !cancelling}
        <form class="signin-url" onsubmit={event => { event.preventDefault(); void submitAuthorizationCode(); }}>
          <label for="authorization-code">Authorization code</label>
          <input id="authorization-code" class="input" aria-label="Authorization code" type="password" bind:value={authorizationCode} maxlength="4096" autocomplete="off" spellcheck="false" />
          <p class="hint">If the browser cannot return to this machine, paste the authorization code shown by the official sign-in page.</p>
          <button class="btn ghost" type="submit" disabled={!machineReady || submittingCode || !authorizationCode.trim()}>Submit authorization code</button>
        </form>
      {/if}
      {#if handoff?.code && !done && !failed}
        {@const code = handoff.code}
        <button class="code" type="button" data-tooltip="Copy code" onclick={() => navigator.clipboard?.writeText(code)}>{code}</button>
      {/if}
      {#if handoff && !done && !failed && phase !== "finishing"}
        <div class="signin-url">
          <label for="signin-url">Sign-in URL</label>
          <textarea id="signin-url" readonly rows="3" value={handoff.url} onclick={event => event.currentTarget.select()}></textarea>
          <button class="btn ghost" type="button" onclick={() => void copySignInUrl()}>
            {urlCopyStatus === "copied" ? "Copied!" : urlCopyStatus === "failed" ? "Copy failed — try again" : "Copy URL"}
          </button>
          <span class="copy-status" role="status">{urlCopyStatus === "copied" ? "Sign-in URL copied to clipboard" : urlCopyStatus === "failed" ? "Couldn't copy. Select the URL above and copy it manually." : ""}</span>
        </div>
      {/if}
      {#if error}<p class="problem" role="alert">{error}</p>{/if}
      <div class="actions">
        {#if done}<button class="btn primary wide" type="button" onclick={() => close(done.account)}>Done</button>
        {:else if failed}<button class="btn primary wide" type="button" onclick={() => { resetLogin(); error = ""; }}>Try again</button>
        {:else}
          {#if handoff && phase !== "finishing"}
            {@const url = handoff.url}
            <button class="btn ghost wide" type="button" onclick={() => void launchBrowser(url)}>Open browser</button>
          {/if}
          <button class="text-button" type="button" disabled={cancelling} onclick={() => void cancelSignIn()}>{cancelling ? "Cancelling…" : "Cancel"}</button>
        {/if}
      </div>
    </section>
  {:else}
    <header><h1 id="add-account-title">{reconnectAccount ? `Reconnect ${reconnectAccount.label}` : "Add an account"}</h1><button class="close" type="button" aria-label="Close" onclick={() => close()}><Icon name="x" size={14} /></button></header>
    {#if chooseMachine && !reconnectAccount}
      <div class="machine-choice">
        <label for="account-machine">Sign-in machine</label>
        <select id="account-machine" class="input" value={machineChoice} onchange={selectMachine} disabled={saving}>
          <option value="">Choose a machine…</option>
          {#each store.machines as { machine, state } (machine.id)}
            <option value={machine.id}>{machine.label}{state.state === "connected" ? " — connected" : " — offline"}</option>
          {/each}
        </select>
        <p class="hint" role="status">{!selectedMachineId ? "Choose where to sign in or check a key. The account view filter does not select a machine." : machineReady ? `${machineName} is connected. Sign-in readiness appears below.` : `${machineName} is offline. Reconnect it in Machines or choose a connected machine.`}</p>
      </div>
    {:else}
      <p class="target-name">Sign-in machine: {machineName}{machineReady ? "" : " — offline"}</p>
    {/if}
    <fieldset class="credential-scope" disabled={!machineReady || saving}>
      <legend>{reconnectAccount ? "Existing credential access" : "Credential access"}</legend>
      {#if reconnectAccount}
        <p class="hint">{credentialSync === "this_machine" ? `${machineName} only. Reconnecting keeps this account local.` : "Keep this account’s existing fleet access. Reconnecting does not change its scope."}</p>
      {:else}
        <label><input type="radio" name="credential-scope" value="this_machine" bind:group={sync} />{machineName || "Selected machine"} only</label>
        <label><input type="radio" name="credential-scope" value="fleet" bind:group={sync} disabled={!verifiedRecipients} />Share with authorized peers</label>
      {/if}
      {#if credentialSync === "this_machine"}
        <p class="hint">Credentials stay on {machineName || "the machine you choose"}; no peer receives them.</p>
      {:else if verifiedRecipients}
        <p class="hint">Credentials are stored on {machineName} and shared with these peers granted gateway.secrets by this machine:</p>
        {#if secretPeers.length}
          <ul class="recipients">{#each secretPeers as peer (peer.peer)}<li>{peer.machine_label} <span class="hint">({peer.online ? "online" : "offline; sync when connected"})</span></li>{/each}</ul>
        {:else}<p class="hint">No peers currently have credential access.</p>{/if}
        <p class="hint">This is the selected machine’s grant list, not a fleet-wide audit. Future grant changes can change who receives shared credentials.</p>
      {/if}
      {#if machineReady && !verifiedRecipients}<p class="hint" role="status">{grantsError ? `Cannot verify credential recipients: ${grantsError}. Fleet sharing is unavailable.` : grants === null ? "Checking credential recipients. Fleet sharing is unavailable until verified." : "The machine returned an incomplete recipient list. Fleet sharing is unavailable."}</p>{/if}
    </fieldset>
    {#if machineReady}
    <section class="signin">
      <h2>Sign in with a subscription</h2>
      <p class="hint">Official Claude Code and Codex handle sign-in and credential refresh. OMP runs the conversation, tools and compaction.</p>
      {#if optionsError}<p class="error" role="alert">Could not check sign-in on {machineName}: {optionsError} <button type="button" class="link" onclick={() => optionsRetry++}>Retry sign-in check</button></p>
      {:else if !options}<div class="tiles loading-delay" aria-busy="true"><span class="sr-only" role="status">Loading sign-in options…</span>{#each [1, 2, 3, 4] as item (item)}<Skeleton height="50px" radius="10px" />{/each}</div>
      {:else}
        <div class="tiles">
          {#each signIns.filter(option => !reconnectAccount || option.provider === SIGN_IN_FOR[reconnectAccount.provider]) as option (option.provider)}
            <button class="tile" type="button" disabled={!canHandoff || saving} onclick={() => void signIn(option.provider)}><ProviderMark provider={markFor({ kind: "product", provider: option.provider }) ?? undefined} /><span>{nativeLabel(option.provider)}<small>{canHandoff ? `Ready on ${machineName}` : "Credential access not verified"}</small></span></button>
          {/each}
        </div>
        {#each nativeOptions as option (option.provider)}
          {#if option.method.method === "unsupported" && (!reconnectAccount || option.provider === SIGN_IN_FOR[reconnectAccount.provider])}<p class="hint">{nativeLabel(option.provider)} on {machineName}: {option.method.why} <button class="link" type="button" onclick={() => openRuntime(option.provider)}>Open {nativeLabel(option.provider)} runtime</button></p>{/if}
        {/each}
        {#each ["claude", "codex"] as provider}
          {#if !nativeOptions.some(option => option.provider === provider) && (!reconnectAccount || provider === SIGN_IN_FOR[reconnectAccount.provider])}<p class="hint">{nativeLabel(provider as LoginProvider)} is unavailable on {machineName}. <button class="link" type="button" onclick={() => openRuntime(provider as LoginProvider)}>Open {nativeLabel(provider as LoginProvider)} runtime</button></p>{/if}
        {/each}
      {/if}
    </section>
    {#if !reconnectAccount}
    <div class="or" aria-hidden="true"><span>or</span></div>
    <section class="key">
      <h2>{useEndpoint ? "Use your own endpoint" : "Use an API key"}</h2>
      {#if !useEndpoint}<p class="hint">Metered API keys and Vertex credentials. A Claude Console API key that uses your subscription’s API credits goes here too; subscription sign-in tokens do not.</p>{/if}
      {#snippet status()}
        <span class="state" aria-live="polite">
          {#if checking}<span class="spinner sm"></span>
          {:else if works}<Icon name="check" size={14} />{/if}
        </span>
      {/snippet}
      {#if useEndpoint}
        <div class="key-field endpoint" class:valid={works} class:invalid={check && !works}>
          <!-- svelte-ignore a11y_autofocus -->
          <input bind:value={endpoint} oninput={keyChanged} type="url" autocomplete="off" spellcheck="false" placeholder="http://localhost:11434" aria-label="Endpoint address" autofocus onkeydown={event => { if (event.key === "Enter") void save(); }} />
          {@render status()}
        </div>
      {/if}
      <div class="key-field" class:valid={works && !useEndpoint} class:invalid={check && !works && !useEndpoint && check.result.result !== "needs_provider"}>
        <input bind:value={key} oninput={keyChanged} type="password" autocomplete="off" spellcheck="false" placeholder={useEndpoint ? "API key, if it needs one" : "Paste a key — the provider is detected for you"} aria-label={useEndpoint ? "API key (optional)" : "API key"} onkeydown={event => { if (event.key === "Enter") void save(); }} />
        {#if !useEndpoint}{@render status()}{/if}
      </div>
      {#if anthropicKey}
        <label class="account-label">Workspace ID <span class="hint">Only for keys scoped to your organization</span>
          <input class="input" bind:value={workspace} oninput={keyChanged} maxlength="71" placeholder="wrkspc_…" autocomplete="off" spellcheck="false" aria-label="Anthropic workspace ID" onkeydown={event => { if (event.key === "Enter") void save(); }} />
        </label>
        <p class="hint">Copy it from the ID column in <button class="link" type="button" onclick={() => void openLink("https://platform.claude.com/settings/workspaces")}>Console → Workspaces</button>. Keys scoped to one workspace don’t need it.</p>
      {/if}
      {#if check}
        {@const result = check.result}
        {#if result.result === "works"}
          {#if !works}<p class="problem">This account method is no longer supported. Use a metered API key instead.</p>{:else}
          <p class="found">{useEndpoint ? works?.suggested_label ?? check.provider_label : check.provider_label} · {result.models} {result.models === 1 ? "model" : "models"}{#if result.examples.length}, including {result.examples.slice(0, 2).join(" and ")}{/if}</p>
          {/if}
        {:else if result.result === "needs_provider"}
          <p class="hint">Which service is this key for?</p>
          <div class="chips">{#each result.choices.filter(provider => METERED.has(provider)) as provider (provider)}{@const mark = markFor({ kind: "vendor", provider })}<button class="chip" class:on={chosen === provider} type="button" onclick={() => void pick(provider)}>{#if mark}<ProviderMark provider={mark} size={14} bare />{/if}{PROVIDER_LABEL[provider]}</button>{/each}</div>
        {:else if result.result === "use_sign_in"}
          {@const option = signIns.find(item => item.provider === SIGN_IN_FOR[result.provider])}
          <p class="hint">This is a subscription token. {#if option}<button class="link" type="button" disabled={!canHandoff} onclick={() => void signIn(option.provider)}>Sign in through {nativeLabel(option.provider)}</button> instead — the official client handles credential refresh.{:else if SIGN_IN_FOR[result.provider]}Official client sign-in is unavailable on {machineName}. <button class="link" type="button" onclick={() => openRuntime(SIGN_IN_FOR[result.provider]!)}>Open {nativeLabel(SIGN_IN_FOR[result.provider]!)} runtime</button>, then try again.{:else}This subscription method is no longer supported. Use official Claude Code or Codex above, or add a metered API key.{/if}</p>
        {:else}
          <p class="problem">{result.message}</p>
        {/if}
      {/if}
      {#if works}
        <label class="account-label">Account label <span class="hint">Optional</span>
          <input class="input" bind:value={accountLabel} maxlength="128" placeholder={works.suggested_label} autocomplete="off" aria-label="Account label" onkeydown={event => { if (event.key === "Enter") void save(); }} />
        </label>
        <div class="save-row">
          <button class="btn primary" type="button" disabled={saving || !canHandoff} onclick={() => void save()}>{saving ? "Adding…" : useEndpoint ? "Add endpoint" : "Add key"}</button>
        </div>
      {/if}
      <button class="link quiet aside" type="button" onclick={toggleEndpoint}>{useEndpoint ? "Paste a provider key instead" : "Use your own endpoint"}</button>
    </section>
    {/if}
    {/if}
    {#if error}<p class="problem bottom" role="alert">{error}</p>{/if}
  {/if}
</dialog>

<style>
  .add-account { width: min(480px, calc(100vw - 32px)); max-height: calc(100dvh - 48px); padding: 0; overflow-y: auto; border: 1px solid var(--border-strong); border-radius: 16px; background: var(--panel); color: var(--text); box-shadow: 0 24px 90px #0006; }
  .add-account::backdrop { background: #0008; backdrop-filter: blur(6px); }
  header { display: flex; align-items: center; justify-content: space-between; padding: 22px 24px 4px; }
  h1 { margin: 0; font-size: 20px; font-weight: 600; letter-spacing: -.02em; }
  h2 { margin: 0 0 12px; font-size: var(--fs-sm); font-weight: 500; color: var(--muted); }
  .account-label { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; margin-top: 12px; font-size: var(--fs-sm); }
  .account-label input { flex-basis: 100%; width: 100%; }
  .close { display: grid; place-items: center; flex-shrink: 0; width: 44px; height: 44px; border: 0; border-radius: var(--radius); background: transparent; color: var(--muted); }
  .close:hover { background: var(--panel-hover); color: var(--text); }
  section { padding: 16px 24px; }
  .credential-scope { margin: 16px 24px 0; padding: 12px; border: 1px solid var(--border); border-radius: 10px; }
  .machine-choice { display: grid; gap: 8px; margin: 16px 24px 0; font-size: var(--fs-sm); }
  .machine-choice select { min-width: 0; width: 100%; min-height: 44px; }
  .target-name { margin: 12px 24px 0; color: var(--text-2); font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .recipients { margin: 8px 0; padding-left: 20px; font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .tile small { display: block; margin-top: 4px; color: var(--text-2); font-size: var(--fs-xs); font-weight: 400; }
  .tile:disabled { opacity: .6; cursor: not-allowed; }
  .credential-scope label { min-height: 44px; overflow-wrap: anywhere; }
  .add-account :is(button, input, select, textarea):focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .credential-scope legend { padding: 0 4px; color: var(--muted); font-size: var(--fs-sm); }
  .credential-scope label { display: inline-flex; align-items: center; gap: 6px; margin-right: 16px; font-size: var(--fs-sm); }
  .credential-scope input { accent-color: var(--accent); }
  .tiles { display: grid; grid-template-columns: repeat(2, 1fr); gap: 8px; }
  .tile { display: flex; align-items: center; gap: 12px; padding: 12px 14px; border: 1px solid var(--border); border-radius: 10px; background: var(--bg); color: var(--text); font-size: var(--fs-md); font-weight: 500; text-align: left; transition: border-color 120ms ease, background 120ms ease, transform 120ms ease; }
  .tile:hover { border-color: var(--border-strong); background: var(--panel-hover); }
  .tile:active { transform: scale(.98); }
  .tile:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .or { display: flex; align-items: center; gap: 12px; padding: 0 24px; color: var(--faint); font-size: var(--fs-xs); }
  .or::before, .or::after { content: ""; flex: 1; height: 1px; background: var(--border); }
  .key { padding-bottom: 24px; }
  .key-field { display: flex; align-items: center; border: 1px solid var(--border); border-radius: 10px; background: var(--bg); transition: border-color 150ms ease; }
  .key-field:focus-within { border-color: var(--border-strong); }
  .key-field.valid { border-color: color-mix(in srgb, var(--ok) 60%, var(--border)); }
  .key-field.invalid { border-color: color-mix(in srgb, var(--bad) 55%, var(--border)); }
  .key-field input { flex: 1; min-width: 0; height: 42px; padding: 0 14px; border: 0; background: transparent; color: var(--text); font-family: var(--mono); font-size: var(--fs-sm); outline: none; }
  .key-field input::placeholder { font-family: var(--font); color: var(--faint); }
  .key-field.endpoint { margin-bottom: 8px; }
  .state { display: grid; place-items: center; width: 36px; color: var(--ok); }
  .found { margin: 10px 2px 0; color: var(--text-2); font-size: var(--fs-sm); }
  .hint { margin: 10px 2px 8px; color: var(--text-2); font-size: var(--fs-sm); line-height: 1.5; }
  .problem { margin: 10px 2px 0; color: var(--bad); font-size: var(--fs-sm); line-height: 1.5; }
  .problem.bottom { margin: 0; padding: 0 24px 20px; }
  .chips { display: flex; flex-wrap: wrap; gap: 6px; }
  .chip { display: inline-flex; align-items: center; gap: 6px; padding: 5px 11px; border: 1px solid var(--border); border-radius: 999px; background: transparent; color: var(--text-2); font-size: var(--fs-sm); }
  .chip:hover { border-color: var(--border-strong); color: var(--text); }
  .chip.on { border-color: var(--accent); background: var(--accent-soft); color: var(--text); }
  .link { padding: 0; border: 0; background: none; color: var(--accent); font: inherit; text-decoration: underline; text-underline-offset: 2px; }
  .link.quiet { color: var(--muted); text-decoration-color: color-mix(in srgb, var(--muted) 50%, transparent); }
  .link.quiet:hover { color: var(--text); }
  .aside { margin: 8px 0 0; font-size: var(--fs-sm); }
  .save-row { display: flex; align-items: center; justify-content: flex-end; gap: 12px; margin-top: 16px; }
  .progress-view { display: flex; flex-direction: column; align-items: center; padding: 40px 32px 28px; text-align: center; }
  .mark { display: grid; place-items: center; width: 64px; height: 64px; margin-bottom: 20px; border-radius: 50%; background: var(--accent-soft); color: var(--accent); }
  .mark.ok { background: var(--ok-soft); color: var(--ok); animation: pop 260ms cubic-bezier(.2, 1.4, .4, 1); }
  .mark.bad { background: var(--bad-soft); color: var(--bad); }
  @keyframes pop { from { transform: scale(.6); opacity: 0; } }
  .lede { max-width: 340px; margin: 10px 0 0; color: var(--text-2); font-size: var(--fs-md); line-height: 1.55; }
  .code { margin-top: 20px; padding: 10px 18px; border: 1px dashed var(--border-strong); border-radius: 10px; background: var(--bg); color: var(--text); font-family: var(--mono); font-size: 22px; letter-spacing: .12em; }
  .signin-url { display: flex; flex-direction: column; align-items: stretch; gap: 8px; width: 100%; min-width: 0; margin-top: 20px; text-align: left; }
  .signin-url label, .copy-status { color: var(--text-2); font-size: var(--fs-sm); }
  .signin-url textarea { box-sizing: border-box; width: 100%; resize: vertical; padding: 10px; border: 1px solid var(--border); border-radius: 8px; background: var(--bg); color: var(--text); font-family: var(--mono); font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .signin-url textarea:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .signin-url button { align-self: flex-end; }
  .copy-status:empty { display: none; }
  .actions { display: flex; flex-direction: column; align-items: center; gap: 10px; width: 100%; max-width: 280px; margin-top: 28px; }
  .wide { width: 100%; justify-content: center; min-height: 38px; }
  .text-button { border: 0; background: none; color: var(--muted); font-size: var(--fs-sm); }
  .text-button:hover { color: var(--text); }
  @media (prefers-reduced-motion: reduce) { .mark.ok { animation: none; } .tile { transition: none; } }
  @media (max-width: 380px) { .tiles { grid-template-columns: 1fr; } header, section { padding-inline: 16px; } .machine-choice, .target-name, .credential-scope { margin-inline: 16px; } }
</style>
