<script lang="ts">
  import { clientCall } from "$lib/api";
  import { store, THIS_DEVICE } from "$lib/store.svelte";
  import { relativeTime } from "$lib/format";
  import {
    connectionText,
    connectionTone,
    machineIcon,
    transportText,
  } from "$lib/sources";
  import type { MachineView, OmpSetup, OmpUpdate } from "@melonsmasher/noli-contracts";
  import {
    componentUpdate, isProvider, providerProgress, providerUpdates, supportsUpdateFeature as supports,
    updateComponents as components, updateKey, updateKinds, type UpdateKind,
  } from "$lib/software-updates.svelte";
  import Icon from "../Icon.svelte";
  import { DEVICE_ICONS, deviceIcons, iconSyncState } from "$lib/deviceIcons.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  import StatusChip from "./StatusChip.svelte";

  /** The id whose display name is being edited. */
  let editing = $state<string | null>(null);
  let label = $state("");
  let busy = $state(false);
  let rescanning = $state<string | null>(null);
  let iconPicker = $state<string | null>(null);
  let updateRequests = $state<Record<string, boolean>>({});
  let updateErrors = $state<Record<string, string>>({});
  let installRequests = $state<Record<string, boolean>>({});
  let installErrors = $state<Record<string, string>>({});
  let pairRequests = $state<Record<string, boolean>>({});
  let pairErrors = $state<Record<string, string>>({});

  /** Only OMP and omp-noli share activation admission. Provider CLIs are independent. */
  function installBlocked(machineId: string, kind: UpdateKind, setup: OmpSetup | null | undefined): boolean {
    if (kind === "omp" || kind === "bridge") {
      return !!(pairRequests[machineId] || installRequests[updateKey(machineId, "omp")] || installRequests[updateKey(machineId, "bridge")]
        || setup?.update?.updating || setup?.bridge_update?.updating || setup?.install && !setup.install.error);
    }
    return providerUpdates.status(machineId, kind).busy;
  }

  /** This client's request failure first, then the server's recorded one. */
  function failureOf(key: string, update: OmpUpdate | undefined): { text: string; check: boolean } | null {
    if (updateRequests[key] || installRequests[key] || update?.checking || update?.updating) return null;
    if (updateErrors[key]) return { text: updateErrors[key], check: true };
    if (installErrors[key]) return { text: installErrors[key], check: false };
    return update?.error ? { text: update.error, check: update.error_kind === "check" } : null;
  }

  function startEdit(view: MachineView) {
    editing = view.machine.id;
    label = view.machine.name_override ?? "";
  }

  async function save() {
    if (busy || editing === null) return;
    busy = true;
    try {
      if (await store.updateMachine(editing, label.trim())) editing = null;
    } finally { busy = false; }
  }

  async function rescan(machineId: string) {
    rescanning = machineId;
    await store.rescan(machineId);
    rescanning = null;
  }

  async function checkUpdate(machineId: string, kind: UpdateKind) {
    if (isProvider(kind)) return providerUpdates.check(machineId, kind);
    const key = updateKey(machineId, kind);
    const setup = store.servers[machineId]?.info?.omp_setup;
    const update = componentUpdate(setup, kind);
    if (!update || updateRequests[key] || update.checking || installBlocked(machineId, kind, setup)
      || !store.isConnected(machineId)) return;
    updateRequests[key] = true;
    updateErrors[key] = "";
    installErrors[key] = "";
    try {
      await clientCall(machineId, { command: components[kind].check });
    } catch (cause) {
      updateErrors[key] = cause instanceof Error ? cause.message : "Could not check for updates. Reconnect and retry.";
    } finally {
      updateRequests[key] = false;
    }
  }

  async function installUpdate(machineId: string, kind: UpdateKind, offerId?: string, allowSetup = false) {
    if (isProvider(kind)) {
      if (offerId) await providerUpdates.install(machineId, kind, offerId, allowSetup);
      return;
    }
    const key = updateKey(machineId, kind);
    const setup = store.servers[machineId]?.info?.omp_setup;
    const update = componentUpdate(setup, kind);
    if (!update?.available_version || !update.can_update || updateRequests[key] || update.checking
      || installBlocked(machineId, kind, setup) || !store.isConnected(machineId)) return;
    installRequests[key] = true;
    installErrors[key] = "";
    updateErrors[key] = "";
    try {
      await clientCall(machineId, { command: components[kind].install });
    } catch (cause) {
      installErrors[key] = cause instanceof Error ? cause.message : "Could not start the installation. Reconnect and retry.";
    } finally {
      installRequests[key] = false;
    }
  }

  async function installPair(machineId: string) {
    const setup = store.servers[machineId]?.info?.omp_setup;
    if (!supports(machineId, "omp_update_pair@1") || !setup || installBlocked(machineId, "omp", setup)
      || setup.update?.checking || setup.bridge_update?.checking
      || updateRequests[updateKey(machineId, "omp")] || updateRequests[updateKey(machineId, "bridge")]) return;
    pairRequests[machineId] = true;
    pairErrors[machineId] = "";
    for (const kind of ["omp", "bridge"] as const) {
      installErrors[updateKey(machineId, kind)] = "";
      updateErrors[updateKey(machineId, kind)] = "";
    }
    try {
      await clientCall(machineId, { command: "omp.update_pair" });
    } catch (cause) {
      pairErrors[machineId] = cause instanceof Error ? cause.message : "Could not start the paired update. Reconnect and retry.";
    } finally {
      pairRequests[machineId] = false;
    }
  }
</script>
<svelte:window onkeydown={(event) => { if (event.key === "Escape") iconPicker = null; }} />

{#snippet updateStatus(update: OmpUpdate | undefined, key: string)}
  {#if !update}<span>Update status unavailable from this server</span>
  {:else}
    {#if update.available_version}<span class="update">→ {update.available_version} available</span>{/if}
    {#if update.checking || updateRequests[key]}<span>Checking for updates…</span>
    {:else if update.updating || installRequests[key]}<span>{update.phase === "downloading" ? "Downloading…" : update.phase === "pending_activation" ? "Waiting to activate…" : update.phase === "verifying" ? "Verifying…" : update.current_version ? "Updating…" : "Installing…"}</span>
    {:else if failureOf(key, update)}{@const failure = failureOf(key, update)!}<span class="missing" data-tooltip={failure.text}>{failure.check ? "Update check failed" : update.current_version ? "Update failed" : "Install failed"}</span>
    {:else if !update.current_version}<span>Not installed</span>
    {:else if update.checked_ms != null && !update.available_version}<span>Up to date</span>
    {:else if !update.available_version}<span>Not checked for updates</span>{/if}
    {#if update.available_version && !update.can_update}<span>Not managed by Noli; update it outside Noli</span>{/if}
  {/if}
{/snippet}

<p class="page-note">Names, connections and updates. Pair new devices in Mesh.</p>
{#each store.machines as view (view.machine.id)}
  {@const m = view.machine}
  {@const state = view.state}
  {@const tone = connectionTone(view)}
  {@const info = store.servers[m.id]?.info ?? null}
  {@const setup = info?.omp_setup}
  {@const isLocal = m.transport.kind === "local"}
  <SettingsSection id={`machine-${m.id}`} title={m.label} icon={machineIcon(m, info)}>
    {#snippet description()}<span class="mono">{#if !isLocal}{transportText(m)} · {/if}{#if info}{info.hostname} · {info.os} {info.arch}{/if}</span>{/snippet}
    {#snippet titleAction()}
      <!-- The reason of a failed or reconnecting machine shows in full below. -->
      <StatusChip {tone} busy={state.state === "connecting"} label={state.state === "failed" ? "Failed" : state.state === "reconnecting" ? `Reconnecting (attempt ${state.attempt})` : connectionText(view)} detail={connectionText(view)} />
    {/snippet}
    {#snippet headerAction()}
      {#if state.state === "connected"}
        <button class="btn ghost sm icon" type="button" data-tooltip="Rescan tools and sign-ins" aria-label="Rescan {m.label}" disabled={rescanning === m.id} onclick={() => rescan(m.id)}>
          {#if rescanning === m.id}<span class="spinner sm"></span>{:else}<Icon name="refresh" size={13} />{/if}
        </button>
      {:else}
        <button id={`machine-${encodeURIComponent(m.id)}-reconnect`} class="btn ghost sm" type="button" onclick={() => store.reconnectMachine(m.id)}>Reconnect {m.label}</button>
      {/if}
      <button class="btn ghost sm" type="button" aria-label={`Choose icon for ${m.label}`} aria-expanded={iconPicker === m.id} onclick={() => (iconPicker = iconPicker === m.id ? null : m.id)}>Icon</button>
      <button class="btn ghost sm" type="button" disabled={busy} onclick={() => startEdit(view)}>Rename</button>
    {/snippet}
    {#if iconPicker === m.id}
      <div class="icon-picker" role="group" aria-label={`Device icon for ${m.label}`}>
        {#each DEVICE_ICONS as option}
          <button class="btn ghost icon menu-option" class:selected={machineIcon(m, info) === option.name} type="button" data-tooltip={option.label} aria-label={option.label} aria-pressed={machineIcon(m, info) === option.name} onclick={() => { void deviceIcons.set(m.id, option.name); iconPicker = null; }}><Icon name={option.name} size={16} /></button>
        {/each}
        <button class="btn ghost sm menu-option" type="button" onclick={() => { void deviceIcons.set(m.id, null); iconPicker = null; }}>Automatic</button>
      </div>
    {/if}
    {@const iconSync = iconSyncState(store.preferences[THIS_DEVICE], m)}
    {#if iconSync}
      <SettingsRow title="Icon sync" labelled={false}>
        {#snippet status()}<span class:missing={iconSync.problem}>{iconSync.text}</span>{/snippet}
      </SettingsRow>
    {/if}
    {#if editing === m.id}
      <SettingsRow title="Name" description="Optional. Leave blank to use the hostname." controlId={`machine-name-${m.id}`}>
        {#snippet control({ id, describedby })}
          <input {id} aria-describedby={describedby} class="input" bind:value={label} placeholder={store.machine(m.id)?.machine.hostname ?? "Hostname"} />
          <button class="btn ghost sm" type="button" disabled={busy} onclick={() => (editing = null)}>Cancel</button>
          <button class="btn primary sm" type="button" disabled={busy} onclick={save}>{#if busy}<span class="spinner sm"></span>{/if}Save</button>
        {/snippet}
      </SettingsRow>
    {/if}
    {#if state.state === "connected" && info}
      {@const omp = info.agents.find((a) => a.state === "available") ?? info.agents[0]}
      {#each updateKinds as component}
        {@const componentInfo = components[component]}
        {@const provider = isProvider(component) ? providerUpdates.status(m.id, component) : null}
        {@const componentUpdate = provider ? provider.update : setup?.[componentInfo.field]}
        {@const key = updateKey(m.id, component)}
        {@const checking = provider ? provider.checking : !!(updateRequests[key] || componentUpdate?.checking)}
        {@const failure = provider ? provider.failure : failureOf(key, componentUpdate)}
        {@const installing = provider ? provider.busy : !!(installRequests[key] || componentUpdate?.updating)}
        {@const blocked = provider ? provider.busy : installBlocked(m.id, component, setup)}
        {@const providerTarget = provider?.pending?.offer ?? provider?.target}
        {@const target = provider ? providerTarget?.version : componentUpdate?.available_version}
        {@const installLabel = componentUpdate?.current_version ? "Update" : "Install"}
        <SettingsRow id={`machine-${encodeURIComponent(m.id)}-${component}`} title={componentInfo.title} labelled={false}>
          {#snippet description()}
            {#if component === "omp" && !componentUpdate}<span class="mono" class:missing={!omp || omp.state !== "available"} data-tooltip={omp?.detail}>{omp ? `${omp.name}${omp.version ? ` ${omp.version}` : ""}` : "not found"}</span>
            {:else}<span class="mono" class:missing={!componentUpdate?.current_version}>{componentUpdate ? componentUpdate.current_version ?? "Not installed" : "Version not reported"}</span>{/if}
          {/snippet}
          {#snippet status()}
            <span class="update-status" role="status">
              {#if provider && componentUpdate}
                {#if target}<span class="update">{target} available{providerTarget?.sdkVersion ? ` (SDK ${providerTarget.sdkVersion})` : ""}</span>{/if}
                {#if checking}<span>Checking for updates…</span>
                {:else if installing}<span>{providerProgress(componentUpdate.phase, !!componentUpdate.current_version)}</span>
                {:else if provider.succeeded && provider.succeeded.id !== providerTarget?.id}<span>{provider.initialInstall ? "Installed" : "Updated to"} {provider.succeeded.version}{provider.succeeded.sdkVersion ? ` (SDK ${provider.succeeded.sdkVersion})` : ""}</span>
                {:else if !componentUpdate.current_version}<span>Not installed</span>
                {:else if !target && !failure && !provider.failedOffer}<span>{componentUpdate.checked_ms != null ? "Up to date" : "Not checked for updates"}</span>{/if}
                {#if target && !componentUpdate.can_update}<span>Not managed by Noli; update it outside Noli</span>{/if}
              {:else}{@render updateStatus(componentUpdate, key)}{/if}
            </span>
            {#if componentUpdate?.checked_ms != null}<span>Last checked {relativeTime(componentUpdate.checked_ms) === "now" ? "just now" : `${relativeTime(componentUpdate.checked_ms)} ago`}</span>{/if}
            {#if failure}<span class="update-error" role="alert">{componentInfo.label} {failure.check ? "update check failed" : componentUpdate?.current_version ? "update failed" : "install failed"}: {failure.text}</span>{/if}
            {#if provider?.failedOffer}<span class="update-error" role="alert">{componentInfo.label} update failed: {provider.failedOffer.text}</span>{/if}
          {/snippet}
          {#snippet control()}
            {#if componentUpdate}
              {#if target && componentUpdate.can_update}
                <button id={`machine-${encodeURIComponent(m.id)}-${component}-install`} class="btn primary sm" type="button" aria-label={`${installLabel} ${componentInfo.label} on ${m.label}`} aria-busy={installing}
                  data-tooltip={`${installLabel} ${componentInfo.label} ${target} for Noli`}
                  disabled={provider ? !provider.ready : blocked || checking} onclick={() => installUpdate(m.id, component, provider?.target?.id, installLabel === "Install")}>
                  {#if installing}<span class="spinner sm"></span>{/if}
                  {failure && !failure.check ? `Retry ${installLabel.toLowerCase()}` : installLabel}
                </button>
              {/if}
              <button id={`machine-${encodeURIComponent(m.id)}-${component}-check`} class="btn sm" type="button" aria-label={`Check ${componentInfo.label} updates on ${m.label}`} aria-busy={checking} disabled={checking || blocked} onclick={() => checkUpdate(m.id, component)}>
                {#if checking}<span class="spinner sm"></span>{:else}<Icon name="refresh" size={13} />{/if}
                Check {componentInfo.label} updates
              </button>
            {/if}
          {/snippet}
        </SettingsRow>
      {/each}
      {#if setup && supports(m.id, "omp_update_pair@1") && (setup.update?.available_version || setup.bridge_update?.available_version)}
        <SettingsRow title="Update agent and plugin together" description="Explicitly update both OMP and omp-noli. Both must pass verification before either is activated." labelled={false}>
          {#snippet status()}
            {#if pairErrors[m.id]}<span class="update-error" role="alert">{pairErrors[m.id]}</span>{/if}
          {/snippet}
          {#snippet control()}
            <button class="btn sm" type="button" aria-label={`Update OMP and omp-noli together on ${m.label}`}
              aria-busy={!!pairRequests[m.id] || setup.update?.updating && setup.bridge_update?.updating}
              disabled={installBlocked(m.id, "omp", setup) || setup.update?.checking || setup.bridge_update?.checking
                || updateRequests[updateKey(m.id, "omp")] || updateRequests[updateKey(m.id, "bridge")]}
              onclick={() => installPair(m.id)}>{#if pairRequests[m.id] || setup.update?.updating && setup.bridge_update?.updating}<span class="spinner sm"></span>{/if}Update both together</button>
          {/snippet}
        </SettingsRow>
      {/if}
      <SettingsRow title="Home" labelled={false}>
        {#snippet description()}<span class="mono">{info.home}</span>{/snippet}
        {#snippet status()}Checked {relativeTime(info.checked_ms) === "now" ? "just now" : `${relativeTime(info.checked_ms)} ago`}{/snippet}
      </SettingsRow>
    {:else if state.state === "failed" || state.state === "reconnecting"}
      <SettingsNotice tone="bad"><span class="mono">{state.reason}</span></SettingsNotice>
    {:else if state.state === "connected"}
      <SettingsLoading label="Waiting for the server's status…" />
    {:else}
      <SettingsNotice>Reconnect {m.label} to see its agent and software versions.</SettingsNotice>
    {/if}
  </SettingsSection>
{/each}

<style>
  .page-note { margin: 0 0 -16px; padding: 0 16px; color: var(--muted); font-size: var(--fs-xs); line-height: 1.55; }
  .mono { font-size: var(--fs-xs); overflow-wrap: anywhere; }
  .update { color: var(--accent); }
  .update-status { display: inline-flex; flex-wrap: wrap; gap: 6px; }
  .update-error { display: block; margin-top: 4px; color: var(--bad); overflow-wrap: anywhere; }
  .missing { color: var(--bad); }
  .icon-picker { display: flex; flex-wrap: wrap; gap: 6px; padding: 10px 12px; }
  .icon-picker .selected { color: var(--accent); background: var(--panel-hover); }
</style>
