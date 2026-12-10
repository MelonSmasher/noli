<script module lang="ts">
  // Memory only: reopening the app offers dismissed, uninstalled releases again.
  let dismissed = $state<string[]>([]);
  let completed = $state<Record<string, string>>({});
  const installing = new Map<string, string | null>();
</script>

<script lang="ts">
  import { clientCall, openLink } from "$lib/api";
  import { formatSize } from "$lib/format";
  import { onMount } from "svelte";
  import { componentUpdate, desktopProgress, desktopUpdates, providerUpdates, updateComponents, updateKey, type AgentUpdateKind as UpdateKind, type UpdateKind as SoftwareKind } from "$lib/software-updates.svelte";
  import { store } from "$lib/store.svelte";
  import OmpProgress from "./OmpProgress.svelte";

  let requests = $state<Record<string, boolean>>({});
  let errors = $state<Record<string, string>>({});
  const providerGroups = $derived(providerUpdates.groups());
  const desktop = $derived(desktopUpdates.view);
  let linkError = $state<string | null>(null);

  async function openExternal(event: MouseEvent, url: string) {
    event.preventDefault();
    linkError = null;
    try { await openLink(url); }
    catch { linkError = "Could not open your browser. Copy the link address and open it in your browser."; }
  }
  onMount(() => desktopUpdates.connect());
  $effect(() => providerUpdates.reconcile());
  const label = (kind: UpdateKind) => kind === "omp" ? "OMP" : "Bridge";
  const key = (machineId: string, kind: UpdateKind, version?: string | null) => JSON.stringify([machineId, kind, version ?? "unknown"]);
  const notices = $derived(store.machines.flatMap((view) => {
    const machineId = view.machine.id;
    const setup = store.servers[machineId]?.info?.omp_setup;
    return (["omp", "bridge"] as const).flatMap((kind) => {
      const update = componentUpdate(setup, kind);
      const requestKey = key(machineId, kind);
      return (update?.available_version || update?.updating || requests[requestKey] || completed[requestKey])
        && ((!update?.available_version && completed[requestKey]) || !dismissed.includes(key(machineId, kind, update?.available_version)))
        ? [{ view, machineId, kind, update, requestKey }] : [];
    });
  }));
  // One release card across machines; actions and installation state stay machine-scoped.
  const noticeGroups = $derived.by(() => {
    const groups = new Map<string, { kind: UpdateKind; notices: typeof notices }>();
    for (const notice of notices) {
      const groupKey = JSON.stringify([notice.kind, notice.update?.available_version
        ?? completed[notice.requestKey] ?? notice.update?.current_version ?? "unknown"]);
      const group = groups.get(groupKey);
      if (group) group.notices.push(notice);
      else groups.set(groupKey, { kind: notice.kind, notices: [notice] });
    }
    return Array.from(groups, ([groupKey, group]) => ({ groupKey, ...group }));
  });

  function dismissGroup(group: typeof noticeGroups[number]) {
    for (const { machineId, kind, update, requestKey } of group.notices) {
      const success = !update?.updating && !requests[requestKey] && !errors[requestKey]
        && !update?.error && !update?.available_version && completed[requestKey];
      if (success) delete completed[requestKey];
      else dismissed.push(key(machineId, kind, update?.available_version));
    }
  }

  // Only an observed installation followed by a verified new version is success.
  // Keep it in app-session memory so remounting the notice cannot dismiss it.
  $effect(() => {
    for (const view of store.machines) {
      const setup = store.servers[view.machine.id]?.info?.omp_setup;
      for (const kind of ["omp", "bridge"] as const) {
        const update = componentUpdate(setup, kind);
        const requestKey = key(view.machine.id, kind);
        if (!update) continue;
        if (update.updating) {
          if (!installing.has(requestKey)) installing.set(requestKey, update.current_version ?? null);
          if (completed[requestKey]) delete completed[requestKey];
        } else if (installing.has(requestKey)) {
          const previous = installing.get(requestKey);
          installing.delete(requestKey);
          if (!update.error && !update.available_version && update.current_version && update.current_version !== previous) {
            completed[requestKey] = update.current_version;
          }
        }
      }
    }
  });

  async function install(machineId: string, kind: UpdateKind) {
    const setup = store.servers[machineId]?.info?.omp_setup;
    const update = componentUpdate(setup, kind);
    const requestKey = key(machineId, kind);
    if (requests[requestKey] || update?.updating || update?.checking || !update?.can_update
      || setup?.install && !setup.install.error || store.machine(machineId)?.state.state !== "connected") return;
    requests[requestKey] = true;
    errors[requestKey] = "";
    delete completed[requestKey];
    try {
      await clientCall(machineId, { command: updateComponents[kind].install });
    } catch (cause) {
      errors[requestKey] = cause instanceof Error ? cause.message : "Could not start the update. Reconnect and retry.";
    } finally {
      requests[requestKey] = false;
    }
  }
</script>

{#snippet heading(kind: SoftwareKind | "desktop", title: string)}
  <span class="software-badge" aria-hidden="true">
    {#if kind === "omp"}<span class="pi-badge">π</span>
    {:else}
      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
        {#if kind === "bridge"}<path d="M8 3v5m8-5v5M6 8h12v4a6 6 0 0 1-6 6v3m-6-9V8m12 4V8" />
        {:else if kind === "codex"}<path d="m4 6 6 6-6 6m9 0h7" />
        {:else if kind === "claude_code"}<path d="M12 3v18M3 12h18M5.6 5.6l12.8 12.8m0-12.8L5.6 18.4" />
        {:else}<path d="M4 20V4l16 16V4" />{/if}
      </svg>
    {/if}
  </span>
  <div class="update-heading"><strong>{title}</strong></div>
{/snippet}

{#snippet versionChange(current: string | null | undefined, target?: string | null)}
  <div class="version version-change"><span>{current ?? "Version unknown"}</span>{#if target}<span class="version-arrow" aria-label="to">→</span><span class="target-version">{target}</span>{/if}</div>
{/snippet}

{#snippet arrowIcon()}
  <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 19V5m-6 6 6-6 6 6" /></svg>
{/snippet}

{#snippet successMessage(message: string)}
  <div class="success" role="status"><span class="success-check" aria-hidden="true">✓</span> {message}</div>
{/snippet}

{#if notices.length || providerGroups.length || desktopUpdates.visible}
  <aside class="update-toasts" aria-label="Software updates">
    {#each noticeGroups as group (group.groupKey)}
      {@const kind = group.kind}
      {@const confirmationsOnly = group.notices.every(({ update, requestKey }) =>
        !update?.updating && !requests[requestKey] && !errors[requestKey] && !update?.error
        && !update?.available_version && !!completed[requestKey])}
      <div class="update-toast">
        {@render heading(kind, `${label(kind)} update`)}
        {#each group.notices as { view, machineId, update, requestKey } (requestKey)}
      {@const setup = store.servers[machineId]?.info?.omp_setup}
      {@const connected = view.state.state === "connected"}
      {@const busy = !!(update?.updating || requests[requestKey])}
      {@const failure = errors[requestKey] || update?.error}
      {@const success = !busy && !failure && !update?.available_version ? completed[requestKey] : undefined}
      <div class="machine-update" role={failure ? "alert" : "status"}>
        <div class="update-copy">
          <span class="machine-name">{store.machineLabel(machineId)}</span>
          {#if !success}
            {@render versionChange(update?.current_version, update?.available_version)}
          {/if}
          {#if busy}
            <div class="progress" aria-live="polite">
              {#if update?.phase === "downloading"}
                <OmpProgress active /> Downloading…
              {:else}
                <OmpProgress active />
                {update?.phase === "installing" ? "Installing…" : update?.phase === "verifying" ? "Verifying…" : "Preparing update…"}
              {/if}
            </div>
          {:else if failure}
            <div class="failure">{failure}</div>
          {:else if success}
            {@render successMessage("Updated successfully")}
            <div class="version">Version {success} installed.</div>
          {/if}
          {#if !success}
            {#if !connected}<div class="muted">Offline. Reconnect to update.</div>
            {:else if !update?.can_update && !busy}<div class="muted">{kind === "omp" ? "This executable must be updated externally." : "This bridge release cannot be installed."}</div>{/if}
          {/if}
          {#if !success && !busy && update?.can_update}
            <button class="btn primary update-action" type="button" disabled={!connected || update.checking || !!(setup?.install && !setup.install.error)} aria-label={`${failure ? "Retry" : "Install"} ${label(kind)} update on ${store.machineLabel(machineId)}`} data-tooltip={failure ? "Retry update" : "Install update"} onclick={() => install(machineId, kind)}>
              {@render arrowIcon()}
            </button>
          {/if}
        </div>
      </div>
        {/each}
        <button class="btn ghost sm icon dismiss" type="button" aria-label={`Dismiss ${label(kind)} update notification`} data-tooltip={confirmationsOnly ? "Close confirmation" : "Dismiss update"} onclick={() => dismissGroup(group)}>×</button>
      </div>
    {/each}
    {#each providerGroups as group (group.key)}
      {@const label = updateComponents[group.kind].label}
      <section class="update-toast" aria-label={`${label} update${group.sdkVersion ? `, SDK ${group.sdkVersion}` : ""}`}>
        {@render heading(group.kind, `${label} update`)}
        {#each group.rows as row (updateKey(row.machineId, group.kind, row.offerId))}
          {@const machine = store.machineLabel(row.machineId)}
          <div class="machine-update update-copy" class:provider-row={group.rows.length > 1}>
            <span class="machine-name">{machine}</span>
            {#if row.state === "succeeded"}
              {@render successMessage(`Updated to ${group.version}`)}
              {#if group.sdkVersion}<div class="version">SDK {group.sdkVersion} installed</div>{/if}
            {:else if group.version && row.state !== "failed"}
              {@render versionChange(row.current, group.sdkVersion && row.current === group.version ? null : group.version)}
              {#if group.sdkVersion}<div class="version sdk-version">SDK {group.sdkVersion} update</div>{/if}
            {/if}
            {#if row.progress}<div class="progress" role="status">{#if row.state === "busy"}<OmpProgress active />{/if}{row.progress}</div>{/if}
            {#if row.failure}<div class="failure" role="alert">{row.failure}</div>{/if}
            {#if row.reason}<div class="muted">{row.reason}</div>{/if}
            {#if row.state === "offer"}
              <button class="btn primary update-action" type="button" disabled={!row.ready} aria-label={`${row.failure ? "Retry" : "Update"} ${label} on ${machine}`}
                data-tooltip={row.failure ? "Retry update" : "Install update"} onclick={() => providerUpdates.install(row.machineId, group.kind, row.offerId)}>{@render arrowIcon()}</button>
            {/if}
            <button class="btn ghost sm icon" class:dismiss={group.rows.length === 1} class:row-dismiss={group.rows.length > 1} type="button" aria-label={`Dismiss ${label} update on ${machine}`} data-tooltip="Dismiss update"
              onclick={() => providerUpdates.dismiss(row.machineId, group.kind, row.offerId)}>×</button>
          </div>
        {/each}
      </section>
    {/each}
    {#if desktop && desktopUpdates.visible}
      {@const { offer, operation, recovery } = desktop}
      {@const failure = desktop.failure && (!desktop.failure.offer_id || !offer || desktop.failure.offer_id === offer.id) ? desktop.failure : null}
      {@const completion = desktopUpdates.completion}
      {@const busy = !!(operation || (offer && desktopUpdates.pending === offer.id))}
      {@const showOffer = (offer && !desktopUpdates.offerDismissed) || busy}
      <section class="update-toast update-copy" aria-label="Noli desktop update">
        {@render heading("desktop", "Noli update")}
        {#if recovery}
          <div class="machine-update">
            <div class="failure" role="alert">{recovery.message}</div>
            {#if recovery.backup_path}<div class="version">Backup: <code>{recovery.backup_path}</code></div>{/if}
            <div class="desktop-actions">
              <button class="btn sm" type="button" disabled={desktopUpdates.resolving} onclick={() => desktopUpdates.resolve(recovery.attempt_id)}>Dismiss</button>
              <a href={recovery.docs_url} onclick={(event) => openExternal(event, recovery.docs_url)}>Recovery instructions</a>
            </div>
          </div>
        {:else}
          {#if completion}
            <div class="machine-update">
              {@render successMessage(`Updated to ${completion.version}`)}
              <button class="btn ghost sm icon" class:dismiss={!showOffer} class:inline-dismiss={showOffer} type="button" aria-label="Dismiss Noli update confirmation" data-tooltip="Close confirmation" onclick={() => desktopUpdates.dismissCompletion(completion.version)}>×</button>
            </div>
          {/if}
          {#if showOffer}
            <div class="machine-update">
              {@render versionChange(desktop.current_version, operation?.version ?? offer?.version)}
              {#if offer && !busy}
                <button class="btn ghost sm icon dismiss" type="button" aria-label="Dismiss Noli desktop update" data-tooltip="Dismiss update" onclick={() => { linkError = null; desktopUpdates.dismissOffer(offer.id); }}>×</button>
              {/if}
              {#if busy}
                <div class="progress" role="status"><OmpProgress active />{desktopProgress(operation)}</div>
                {#if operation?.phase === "downloading"}
                  {#if operation.total_bytes}<progress aria-label="Download progress" value={operation.downloaded_bytes} max={operation.total_bytes}></progress>{/if}
                  <div class="version download-size">{formatSize(operation.downloaded_bytes)}{operation.total_bytes ? ` of ${formatSize(operation.total_bytes)}` : " downloaded"}</div>
                {/if}
              {:else if offer}
                {#if failure}<div class="failure" role="alert">{failure.message}</div>{/if}
                {#if !offer.self_install}
                  <div class="muted">{desktop.install.kind === "self" ? "This release cannot be installed automatically. Download it from GitHub." : desktop.install.reason}</div>
                {:else if desktop.install.kind === "self" && desktop.install.requires_admin}
                  <div class="muted">macOS will ask for an administrator password to replace Noli.</div>
                {/if}
                <div class="desktop-actions">
                  {#if offer.self_install}
                    {#if !failure || failure.retryable}
                      <button class="btn primary sm" type="button" disabled={!!desktopUpdates.pending} onclick={() => desktopUpdates.install(offer.id)}>{failure ? "Retry update" : "Update and relaunch"}</button>
                    {/if}
                  {:else}
                    <a class="btn sm" href={offer.release_url} onclick={(event) => openExternal(event, offer.release_url)}>Download</a>
                  {/if}
                  <a href={offer.release_url} onclick={(event) => openExternal(event, offer.release_url)}>Release notes</a>
                </div>
              {/if}
            </div>
          {:else if !offer && (desktop.check_error || desktop.checking || desktopUpdates.checking || failure || desktopUpdates.error)}
            <div class="machine-update">
              {#if desktop.checking || desktopUpdates.checking}<div class="progress" role="status"><OmpProgress active />Checking for updates…</div>
              {:else}
                {#if failure || desktop.check_error}<div class="failure" role="alert">{failure?.message ?? desktop.check_error?.message}</div>{/if}
                <div class="desktop-actions"><button class="btn sm" type="button" onclick={() => desktopUpdates.check()}>Check again</button></div>
              {/if}
            </div>
          {/if}
        {/if}
        {#if desktopUpdates.error || linkError}<div class="failure" role="alert">{desktopUpdates.error ?? linkError}</div>{/if}
      </section>
    {/if}
  </aside>
{/if}

<style>
  /* overflow-y clips descendants' paint, so the scroll box extends past the cards by --shadow's reach
     (28px blur, 8px drop) and is offset back; otherwise the shadows end at a dark rectangular edge. */
  .update-toasts { position: fixed; top: 28px; right: -12px; z-index: 100; display: flex; flex-direction: column; align-items: flex-end; gap: 8px; width: max-content; max-width: min(356px, calc(100vw + 24px)); max-height: calc(100dvh - 44px); padding: 20px 28px 36px; overflow-y: auto; pointer-events: none; }
  .update-toast { position: relative; width: 216px; max-width: 100%; box-sizing: border-box; padding: 16px 10px; border: 1px solid var(--border); border-radius: 12px; background: var(--panel-raised); box-shadow: var(--shadow); pointer-events: auto; animation: toast-in 160ms ease-out; }
  .machine-update + .machine-update { margin-top: 12px; padding-top: 12px; border-top: 1px solid var(--border); }
  .update-copy { min-width: 0; text-align: center; font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .software-badge { position: absolute; top: 9px; left: 9px; display: flex; align-items: center; justify-content: center; width: 20px; height: 20px; border-radius: 6px; background: var(--accent-soft); color: var(--accent); }
  .pi-badge { font-family: var(--font); font-size: 15px; line-height: 1; font-weight: 600; }
  .update-heading { display: flex; align-items: center; justify-content: center; padding-inline: 22px; text-align: center; }
  .update-heading strong { color: var(--text); font-size: var(--fs-md); font-weight: 600; line-height: 1.4; }
  .machine-name { color: var(--muted); font-size: var(--fs-xs); line-height: 1.4; }
  .version, .muted { color: var(--muted); font-size: var(--fs-xs); margin-top: 8px; line-height: 1.5; }
  .version-change { display: flex; align-items: center; justify-content: center; flex-wrap: wrap; gap: 9px; margin-top: 12px; font-variant-numeric: tabular-nums; }
  .version-arrow { color: var(--faint); }
  .target-version { color: var(--text); font-weight: 500; }
  .progress { display: flex; justify-content: center; align-items: center; gap: 7px; margin-top: 12px; }
  .failure { color: var(--bad); margin-top: 12px; font-size: var(--fs-xs); line-height: 1.5; }
  .success { display: flex; align-items: center; justify-content: center; gap: 7px; color: var(--ok); margin-top: 14px; font-weight: 600; }
  .success-check { display: inline-flex; align-items: center; justify-content: center; flex-shrink: 0; width: 22px; height: 22px; background: var(--ok-soft); border-radius: 50%; }
  .update-copy .update-action { display: flex; align-items: center; justify-content: center; width: 36px; height: 36px; margin: 14px auto 0; padding: 0; border-radius: 50%; }
  .dismiss { position: absolute; top: 6px; right: 6px; }
  .provider-row { position: relative; }
  .row-dismiss { position: absolute; top: 0; right: -4px; }
  .provider-row + .provider-row .row-dismiss { top: 12px; }
  .sdk-version, .download-size { margin-top: 4px; }
  .desktop-actions { display: flex; flex-direction: column; align-items: center; gap: 8px; margin-top: 14px; }
  .desktop-actions a:not(.btn) { color: var(--accent); font-size: var(--fs-xs); text-decoration: underline; text-underline-offset: 0.15em; }
  .inline-dismiss { margin-top: 4px; }
  progress { width: 100%; height: 5px; margin-top: 8px; accent-color: var(--accent); }
  .update-toast :is(button, a):focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  @keyframes toast-in { from { opacity: 0; transform: translateY(-6px); } to { opacity: 1; transform: none; } }
  @media (prefers-reduced-motion: reduce) { .update-toast { animation: none; } }
</style>
