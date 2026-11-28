<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { store } from "$lib/store.svelte";
  import { subagents } from "$lib/subagents.svelte";
  import { agentTitle } from "@melonsmasher/noli-presentation/timeline";
  import ProjectBadge from "./ProjectBadge.svelte";
  import { PROCESS_LABEL } from "$lib/labels";
  import { relativeTime } from "$lib/format";
  import {
    SETTLE_REASON_LABEL,
    connectionText,
    machineIcon,
  } from "$lib/sources";
  import Icon from "./Icon.svelte";
  import BackButton from "./BackButton.svelte";
  import { tick } from "svelte";
  import ProgressLine from "./loading/ProgressLine.svelte";

  // Changes overlays the conversation or the agent view beneath it; Back closes it and returns there.
  let { agentsOpen = false, childSelected = false, changesOpen = false, onconversation, onagents, onclosechanges }: {
    agentsOpen?: boolean;
    childSelected?: boolean;
    changesOpen?: boolean;
    onconversation: () => void;
    onagents: () => void;
    onclosechanges: () => void;
  } = $props();
  const beneath = $derived(agentsOpen ? "overview" : "conversation");
  const selectedAgent = $derived(childSelected ? subagents.selected : null);
  const siblings = $derived.by(() => {
    if (!selectedAgent) return [];
    const byId = new Map(subagents.all.map(agent => [agent.id, agent]));
    const parentOf = (agent: typeof selectedAgent) => agent?.parent_id && agent.parent_id !== agent.id && byId.has(agent.parent_id) ? agent.parent_id : null;
    return [...byId.values()].filter(agent => agent.kind !== "main" && parentOf(agent) === parentOf(selectedAgent));
  });
  const siblingIndex = $derived(siblings.findIndex(agent => agent.id === selectedAgent?.id));


  const thread = $derived(store.openSummary);
  const machineId = $derived(store.open?.machineId ?? null);
  const live = $derived(store.live);
  const project = $derived(machineId && thread?.project_id ? (store.project(machineId, thread.project_id) ?? null) : null);
  const projectName = $derived(project?.name ?? (thread?.project_id == null ? "No project" : "Project"));
  const git = $derived(thread?.git ?? null);
  const readOnly = $derived(store.openReadOnly);
  const pendingFinish = $derived(thread?.pending_finish ?? null);
  const finishLabel = $derived(pendingFinish?.action === "archive" ? "Archive after completion" : "Settle after completion");
  const cancellingFinish = $derived(machineId && thread ? store.isThreadFinishCancelling(machineId, thread.id) : false);
  const cancelFinishReason = $derived(
    store.closing ? "The app is closing" :
    readOnly ? "Archived threads are read-only" :
    store.viewingSuperseded ? "Earlier conversations are read-only" :
    !machineId || !store.isConnected(machineId) ? "This machine is not connected" :
    cancellingFinish ? "Cancelling the deferred finish…" : null,
  );
  $effect(() => {
    if (machineId) return store.watchSettings(machineId);
  });

  // The conversation list (bindings) once a thread has a binding, again
  // after each branch.
  $effect(() => {
    const open = store.open;
    if (open && open.snapshot.thread.binding_id && open.tree === null) void store.loadTree();
  });

  let now = $state(Date.now());
  $effect(() => {
    if (!thread?.settlement.settled || !thread.settlement.settled_ms) return;
    now = Date.now();
    const t = window.setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(t);
  });

  let titleButton = $state<HTMLButtonElement | null>(null);
  async function cancelFinish(event: MouseEvent) {
    const open = store.open;
    const pending = open?.snapshot.thread.pending_finish;
    if (!open || !pending || cancelFinishReason !== null) return;
    const button = event.currentTarget as HTMLButtonElement;
    const restoreFocus = document.activeElement === button;
    await store.cancelThreadFinish(open.machineId, open.id, pending.request_id);
    await tick();
    // Keep keyboard focus after the chip disappears or a failed cancellation
    // re-enables its button, without taking it back from another control.
    if (restoreFocus && store.open === open && (!document.activeElement || document.activeElement === document.body)) {
      if (button.isConnected && !button.disabled) button.focus();
      else if (!button.isConnected) titleButton?.focus();
    }
  }


</script>

{#snippet deviceCrumb(id: string)}
  {@const view = store.machine(id)}
  <span class="device-crumb" class:offline={view && view.state.state !== "connected"}
    data-tooltip={view ? `${view.machine.label}: ${connectionText(view)}` : "Device information unavailable"}
    data-tauri-drag-region>
    <span class="device-icon" data-tauri-drag-region><Icon name={view ? machineIcon(view.machine, store.servers[id]?.info) : "server"} size={15} /></span>
    <span class="device-name">{view?.machine.label ?? "Device"}</span>
  </span>
  <span class="crumb-separator" aria-hidden="true">/</span>
{/snippet}


{#if thread && live}
  <header class="thread-head" data-tauri-drag-region>
    <div class="line1" data-tauri-drag-region>
      {#if changesOpen}
        <BackButton to={beneath} onclick={onclosechanges} />
      {:else if agentsOpen}
        <BackButton to="conversation" onclick={onconversation} />
      {:else if childSelected}
        <BackButton to="Agents" label="Agents" onclick={onagents} />
      {/if}
      <nav class="breadcrumbs" aria-label="Thread navigation">
        {#if selectedAgent && !changesOpen}
          <button bind:this={titleButton} class="crumb title" type="button" onclick={onconversation}>{thread.title || "Untitled"}</button>
          <span class="crumb-separator" aria-hidden="true">/</span>
          <button class="crumb agent-workspace" type="button" onclick={onagents}>Agents</button>
          <span class="crumb-separator" aria-hidden="true">/</span>
          <span class="agent-crumb selected-agent" aria-current="page">{agentTitle(selectedAgent)}</span>
        {:else}
        {#if machineId}{@render deviceCrumb(machineId)}{/if}
        <span class="project-crumb" data-tooltip={project ? `${projectName} · ${project.path}` : projectName} data-tauri-drag-region>
          {#if machineId}
            <ProjectBadge {project} {machineId} fallbackId={thread.project_id} size="chip" dragRegion />
          {/if}
          <span class="project-name">{projectName}</span>
        </span>
        <span class="crumb-separator" aria-hidden="true">/</span>
        <button bind:this={titleButton} class="crumb title" type="button" onclick={onconversation}
          aria-current={!agentsOpen && !childSelected && !changesOpen ? "page" : undefined}
          data-tooltip={agentsOpen || childSelected || changesOpen ? "Back to conversation" : undefined}>
          {thread.title || "Untitled"}
        </button>
        {#if agentsOpen}
          <span class="crumb-separator" aria-hidden="true">/</span>
          <button class="crumb agent-workspace" type="button" onclick={onagents}
            aria-current={!changesOpen ? "page" : undefined}
            data-tooltip={changesOpen ? "Back to overview (⌥/Alt+A)" : "Subagent overview"}>
            <Icon name="ghost" size={14} /><span>Agents</span>
          </button>
        {/if}
        {#if changesOpen}
          <span class="crumb-separator" aria-hidden="true">/</span>
          <span class="agent-crumb" aria-current="page">Changes</span>
        {/if}
        {/if}
      </nav>

      {#if thread.state === "draft"}<span class="chip">Draft</span>{/if}
      {#if thread.settlement.settled}
        <span class="chip" data-tooltip={thread.settlement.settled_ms ? `Settled ${relativeTime(thread.settlement.settled_ms, now)} ago` : "Settled"}>
          <Icon name="settle" size={11} /><span>Settled{thread.settlement.reason ? ` · ${SETTLE_REASON_LABEL[thread.settlement.reason]}` : ""}</span>
        </span>
      {/if}
      {#if readOnly}<span class="chip warn"><Icon name="archive" size={11} /><span>Archived</span></span>{/if}
      {#if (store.open?.tree?.bindings.length ?? 0) > 1}
        <label class="conversation" data-tooltip="Conversation history">
          <select use:styledSelect class="select"
            value={store.open?.view?.bindingId ?? thread.binding_id ?? ""}
            onchange={(e) => store.viewBinding(e.currentTarget.value || null)}
          >
            {#each store.open?.tree?.bindings ?? [] as b, i (b.binding_id)}
              <option value={b.binding_id}>
                {b.binding_id === thread.binding_id ? "Current conversation" : `Earlier conversation ${i + 1}${b.state === "lost" ? " (lost)" : ""}`}
              </option>
            {/each}
          </select>
        </label>
      {/if}

      <span class="spacer" data-tauri-drag-region></span>
      {#if selectedAgent && !agentsOpen && !changesOpen}
        <div class="sibling-pager" role="group" aria-label="Sibling agents">
          <button type="button" aria-label="Previous agent" data-tooltip="Previous agent (Alt+[)" disabled={siblings.length < 2} onclick={() => subagents.sibling(-1)}>‹</button>
          <span aria-live="polite">{siblingIndex + 1} of {siblings.length}</span>
          <button type="button" aria-label="Next agent" data-tooltip="Next agent (Alt+])" disabled={siblings.length < 2} onclick={() => subagents.sibling(1)}>›</button>
        </div>
      {/if}
      {#if thread.activity === "needs_input" || live.process === "failed"}
        <span class="process {live.process}" data-tooltip={live.process_detail ?? PROCESS_LABEL[live.process]}>{thread.activity === "needs_input" ? "Needs input" : "Failed"}</span>
      {/if}
    </div>
    {#if pendingFinish}
      <div class="line-finish">
        <div class="pending-finish">
          <span class="finish-label" role="status" aria-live="polite" data-tooltip="Waiting for pending work">
            <Icon name={pendingFinish.action === "archive" ? "archive" : "settle"} size={12} />
            <span>{finishLabel}</span>
          </span>
          <button
            class="finish-cancel"
            type="button"
            disabled={cancelFinishReason !== null}
            aria-label={`Cancel ${finishLabel.toLowerCase()}`}
            aria-busy={cancellingFinish}
            data-tooltip={cancelFinishReason ?? "Cancel deferred finish"}
            onclick={cancelFinish}
          >{cancellingFinish ? "Cancelling…" : "Cancel"}</button>
        </div>
      </div>
    {/if}


    {#if git?.fetch_error}
      <div class="line-git">
        {#if git}
          {#if git.fetch_error}
            <span class="git-item bad" data-tooltip={git.fetch_error}><Icon name="warn" size={11} />Fetch failed</span>
          {/if}
        {/if}


      </div>
    {/if}

  </header>
{:else if store.opening && !store.pendingChat}
  {@const opening = store.opening}
  {@const summary = store.openingSummary}
  {@const pendingProject = summary?.project_id ? store.project(opening.machineId, summary.project_id) ?? null : null}
  <header class="thread-head loading-head" data-tauri-drag-region aria-busy={!opening.error && store.isConnected(opening.machineId)}>
    <div class="line1" data-tauri-drag-region>
      <nav class="breadcrumbs" aria-label="Thread navigation">
        {@render deviceCrumb(opening.machineId)}
        <span class="project-crumb" data-tooltip={pendingProject ? `${pendingProject.name} · ${pendingProject.path}` : "No project"} data-tauri-drag-region>
          <ProjectBadge project={pendingProject} machineId={opening.machineId} fallbackId={summary?.project_id ?? null} size="chip" dragRegion />
          <span class="project-name">{pendingProject?.name ?? (summary && summary.project_id == null ? "No project" : "Project")}</span>
        </span>
        <span class="crumb-separator" aria-hidden="true">/</span>
        <span class="crumb title" aria-current="page" data-tooltip={summary?.title || "Untitled"}>{summary?.title || "Untitled"}</span>
      </nav>
      <span class="spacer" data-tauri-drag-region></span>
    </div>
    {#if !opening.error && store.isConnected(opening.machineId)}<ProgressLine label={`Opening ${summary?.title || "thread"}`} slow={store.machine(opening.machineId)?.machine.transport.kind !== "local" ? `Still opening on ${store.machineLabel(opening.machineId)}` : null} />{/if}
  </header>
{:else if store.pendingChat}
  {@const chat = store.pendingChat}
  {@const host = store.machine(chat.machineId)}
  <header class="thread-head loading-head" data-tauri-drag-region>
    <div class="line1" data-tauri-drag-region>
      <nav class="breadcrumbs" aria-label="Thread navigation">
        <span class="device-crumb" data-tooltip={store.machineLabel(chat.machineId)}>
          <span class="device-icon"><Icon name={host ? machineIcon(host.machine, store.servers[chat.machineId]?.info) : "server"} size={15} /></span>
          <span class="device-name">{host?.machine.transport.kind === "local" ? "Local" : store.machineLabel(chat.machineId)}</span>
        </span>
        <span class="crumb-separator" aria-hidden="true">/</span>
        <span class="project-crumb" data-tauri-drag-region>
          <ProjectBadge project={chat.projectId ? store.project(chat.machineId, chat.projectId) ?? null : null} machineId={chat.machineId} fallbackId={null} size="chip" dragRegion />
          <span class="project-name">{chat.projectId ? store.project(chat.machineId, chat.projectId)?.name ?? "Project" : "No project"}</span>
        </span>
        <span class="crumb-separator" aria-hidden="true">/</span>
        <span class="crumb title" aria-current="page">{chat.setup?.title ?? "New thread"}</span>
      </nav>
    </div>
    {#if chat.sending && chat.setup && !chat.setup.error}<ProgressLine label={chat.setup.steps.find(step => step.phase === chat.setup?.phase)?.title ?? "Setting up thread"} />{/if}
  </header>
{/if}

<style>
  .loading-head { position: relative; }
  .line-finish { display: flex; align-items: center; padding: 0 16px 6px; }
  .pending-finish { display: inline-flex; align-items: center; flex-wrap: wrap; gap: 4px 10px; min-width: 0; padding: 2px 4px 2px 8px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); color: var(--text-2); font-size: var(--fs-xs); }
  .finish-label { display: inline-flex; align-items: center; gap: 6px; }
  .finish-cancel { padding: 1px 6px; border: 0; border-radius: 4px; background: transparent; color: var(--accent); font-size: var(--fs-xs); }
  .finish-cancel:hover:not(:disabled) { background: var(--panel-hover); }
  .finish-cancel:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .finish-cancel:disabled { color: var(--muted); cursor: default; }
  .breadcrumbs { display: flex; align-items: center; gap: 8px; flex: 0 1 auto; min-width: 0; overflow: hidden; font-size: var(--fs-sm); }
  .device-crumb, .project-crumb { display: inline-flex; align-items: center; gap: 7px; color: var(--text-2); min-width: 18px; flex: 0 2 auto; max-width: 150px; }
  .device-icon { display: inline-flex; align-items: center; justify-content: center; width: 18px; height: 18px; flex-shrink: 0; color: var(--muted); }
  .device-crumb.offline .device-icon { color: var(--warn); }
  .device-name, .project-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .crumb-separator { color: var(--faint); flex-shrink: 0; font-weight: 400; }
  .crumb { display: inline-flex; align-items: center; gap: 6px; padding: 4px 6px; border: 1px solid transparent; border-radius: var(--radius-sm); background: transparent; color: var(--accent); font-size: var(--fs-sm); min-width: 0; }
  .crumb:not([aria-current="page"]) { text-decoration: underline; text-decoration-color: color-mix(in srgb, var(--accent) 45%, transparent); text-underline-offset: 3px; cursor: pointer; }
  .crumb[aria-current="page"] { color: var(--text); }
  .crumb:hover { border-color: var(--border); background: var(--panel-hover); }
  .crumb:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .agent-workspace { flex-shrink: 0; white-space: nowrap; }
  .agent-crumb { min-width: 0; max-width: 180px; flex: 0 0 auto; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text); font-size: var(--fs-sm); font-weight: 600; }
  .selected-agent { max-width: 360px; flex-shrink: 1; }
  .sibling-pager { display: flex; align-items: center; gap: 5px; color: var(--muted); font-size: var(--fs-xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
  .sibling-pager button { width: 25px; height: 26px; padding: 0; border: 1px solid transparent; border-radius: var(--radius-sm); background: transparent; color: var(--text-2); font-size: var(--fs-lg); cursor: pointer; }
  .sibling-pager button:hover:not(:disabled) { border-color: var(--border); background: var(--panel-hover); }
  .sibling-pager button:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .sibling-pager button:disabled { color: var(--faint); cursor: default; }
  .thread-head {
    display: flex;
    flex-direction: column;
    background: var(--bg);
    min-width: 0;
    flex-shrink: 0;
  }
  .line1 {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    min-height: var(--titlebar-h);
    padding: 0 16px;
  }
  .line1 > :global(*) { flex-shrink: 0; }
  .line1 > .breadcrumbs { flex-shrink: 1; min-width: 0; }
  @media (max-width: 1000px) {
    .line1 { gap: 6px; padding: 0 12px; }
    .line-finish { padding: 0 12px 6px; }
    .line1 .chip { max-width: 100px; overflow: hidden; white-space: nowrap; }
    .conversation select, .conversation :global(.styled-select-trigger) { max-width: 130px; }
  }
  .spacer {
    flex: 1;
  }
  .line-git {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px 12px;
    min-width: 0;
    font-size: var(--fs-xs);
    color: var(--text-2);
    padding: 0 16px 6px;
  }
  .git-item {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }
  .git-item.faint {
    color: var(--faint);
  }
  .git-item.bad {
    color: var(--bad);
  }
  .conversation select, .conversation :global(.styled-select-trigger) {
    font-size: var(--fs-xs);
    max-width: 220px;
  }
  .title { display: block; flex: 0 1 auto; max-width: 420px; font-size: var(--fs-sm); font-weight: 400; text-align: left; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  @media (max-width: 760px) {
    .breadcrumbs { gap: 4px; }
    .device-crumb, .project-crumb { gap: 5px; max-width: 100px; }
    .title { font-size: var(--fs-sm); }
    .agent-workspace { font-size: var(--fs-xs); }
    .crumb { padding: 4px; }
    .agent-crumb { max-width: 100px; }
  }
  @media (max-width: 540px) {
    .device-name, .project-name { display: none; }
    .device-crumb, .project-crumb { flex-shrink: 0; }
  }
  .process {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--fs-xs);
    color: var(--muted);
  }
  .process.failed {
    color: var(--bad);
  }
</style>
