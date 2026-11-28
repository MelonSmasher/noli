<script module lang="ts">
  // Memory only: reopening the app offers dismissed, uninstalled releases again.
  let dismissed = $state<string[]>([]);
  let completed = $state<Record<string, string>>({});
  const installing = new Map<string, string | null>();
</script>

<script lang="ts">
  import { clientCall } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import OmpProgress from "./OmpProgress.svelte";

  let requests = $state<Record<string, boolean>>({});
  let errors = $state<Record<string, string>>({});
  type UpdateKind = "omp" | "bridge";
  const label = (kind: UpdateKind) => kind === "omp" ? "OMP" : "Bridge";
  const key = (machineId: string, kind: UpdateKind, version?: string | null) => JSON.stringify([machineId, kind, version ?? "unknown"]);
  const notices = $derived(store.machines.flatMap((view) => {
    const machineId = view.machine.id;
    const setup = store.servers[machineId]?.info?.omp_setup;
    return (["omp", "bridge"] as const).flatMap((kind) => {
      const update = kind === "omp" ? setup?.update : setup?.bridge_update;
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
        const update = kind === "omp" ? setup?.update : setup?.bridge_update;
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
    const update = kind === "omp" ? setup?.update : setup?.bridge_update;
    const requestKey = key(machineId, kind);
    if (requests[requestKey] || update?.updating || update?.checking || !update?.can_update
      || setup?.install && !setup.install.error || store.machine(machineId)?.state.state !== "connected") return;
    requests[requestKey] = true;
    errors[requestKey] = "";
    delete completed[requestKey];
    try {
      await clientCall(machineId, { command: kind === "omp" ? "omp.update" : "bridge.update" });
    } catch (cause) {
      errors[requestKey] = cause instanceof Error ? cause.message : "Could not start the update. Reconnect and retry.";
    } finally {
      requests[requestKey] = false;
    }
  }
</script>

{#if notices.length}
  <aside class="update-toasts" aria-label="Software updates">
    {#each noticeGroups as group (group.groupKey)}
      {@const kind = group.kind}
      {@const confirmationsOnly = group.notices.every(({ update, requestKey }) =>
        !update?.updating && !requests[requestKey] && !errors[requestKey] && !update?.error
        && !update?.available_version && !!completed[requestKey])}
      <div class="update-toast">
        <span class="software-badge" aria-hidden="true">
          {#if kind === "omp"}<span class="pi-badge">π</span>
          {:else}<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M8 3v5m8-5v5M6 8h12v4a6 6 0 0 1-6 6v3m-6-9V8m12 4V8" /></svg>{/if}
        </span>
        <div class="update-heading"><strong>{label(kind)} update</strong></div>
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
            <div class="version version-change"><span>{update?.current_version ?? "Version unknown"}</span>{#if update?.available_version}<span class="version-arrow" aria-label="to">→</span><span class="target-version">{update.available_version}</span>{/if}</div>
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
            <div class="success"><span class="success-check" aria-hidden="true">✓</span> Updated successfully</div>
            <div class="version">Version {success} installed.</div>
          {/if}
          {#if !success}
            {#if !connected}<div class="muted">Offline · reconnect to update.</div>
            {:else if !update?.can_update && !busy}<div class="muted">{kind === "omp" ? "This executable must be updated externally." : "This bridge release cannot be installed."}</div>{/if}
          {/if}
          {#if !success && !busy && update?.can_update}
            <button class="btn primary update-action" type="button" disabled={!connected || update.checking || !!(setup?.install && !setup.install.error)} aria-label={`${failure ? "Retry" : "Install"} ${label(kind)} update on ${store.machineLabel(machineId)}`} data-tooltip={failure ? "Retry update" : "Install update"} onclick={() => install(machineId, kind)}>
              <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 19V5m-6 6 6-6 6 6" /></svg>
            </button>
          {/if}
        </div>
      </div>
        {/each}
        <button class="btn ghost sm icon dismiss" type="button" aria-label={`Dismiss ${label(kind)} update notification`} data-tooltip={confirmationsOnly ? "Close confirmation" : "Dismiss update"} onclick={() => dismissGroup(group)}>×</button>
      </div>
    {/each}
  </aside>
{/if}

<style>
  /* overflow-y clips descendants' paint, so the scroll box extends past the cards by --shadow's reach
     (28px blur, 8px drop) and is offset back; otherwise the shadows end at a dark rectangular edge. */
  .update-toasts { position: fixed; top: 28px; right: -12px; z-index: 100; display: flex; flex-direction: column; align-items: flex-end; gap: 8px; width: max-content; max-width: min(356px, calc(100vw + 24px)); max-height: calc(100dvh - 44px); padding: 20px 28px 36px; overflow-y: auto; pointer-events: none; }
  .update-toast { position: relative; width: 200px; max-width: 100%; box-sizing: border-box; padding: 16px 10px; border: 1px solid var(--border); border-radius: 12px; background: var(--panel-raised); box-shadow: var(--shadow); pointer-events: auto; animation: toast-in 160ms ease-out; }
  .machine-update + .machine-update { margin-top: 12px; padding-top: 12px; border-top: 1px solid var(--border); }
  .update-copy { min-width: 0; text-align: center; font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .software-badge { position: absolute; top: 9px; left: 9px; display: flex; align-items: center; justify-content: center; width: 20px; height: 20px; border-radius: 6px; background: var(--accent-soft); color: var(--accent); }
  .pi-badge { font-family: var(--font); font-size: 15px; line-height: 1; font-weight: 600; }
  .update-heading { display: flex; flex-direction: column; align-items: center; gap: 3px; padding-inline: 16px; }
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
  @keyframes toast-in { from { opacity: 0; transform: translateY(-6px); } to { opacity: 1; transform: none; } }
  @media (prefers-reduced-motion: reduce) { .update-toast { animation: none; } }
</style>
