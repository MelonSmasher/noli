<script lang="ts">
  import { store } from "$lib/store.svelte";
  import { subagents } from "$lib/subagents.svelte";
  import { agentStatus, isActive } from "@melonsmasher/noli-presentation/timeline";
  import Icon from "./Icon.svelte";
  import OpenInEditor from "./OpenInEditor.svelte";
  import SubagentLineage from "./SubagentLineage.svelte";
  import { surfaceVisibility } from "$lib/surface";
  const visible = surfaceVisibility();

  // `onagents` opens the full overview; the dock button itself opens the
  // lineage popover, whose footer reaches the overview.
  let { terminalOpen = $bindable(false), onchanges, onagents }: {
    terminalOpen?: boolean;
    onchanges: () => void; onagents: () => void;
  } = $props();

  const badgeId = $props.id();
  const changesBadgeId = `${badgeId}-changes`;
  const lineageId = `${badgeId}-lineage`;
  let agentsButton = $state<HTMLButtonElement | null>(null);
  const open = $derived(store.open);
  const thread = $derived(store.openSummary);
  const isGit = $derived(store.workspaceGit?.is_git ?? !!thread?.git);
  const changes = $derived(isGit ? open?.workspace?.changes.length ?? null : null);
  const project = $derived(open && thread?.project_id ? store.servers[open.machineId]?.projects[thread.project_id] ?? null : null);
  const agents = $derived(subagents.agents);
  const active = $derived(agents.filter(agent => isActive(agentStatus(agent, subagents.rootLive))).length);
  const waiting = $derived(agents.filter(agent => agentStatus(agent, subagents.rootLive) === "waiting_user").length);
  // Root and child conversations each mount a dock; only the visible one owns the popover.
  const lineageOpen = $derived(visible() && subagents.lineageOpen && !!agentsButton && !agentsButton.closest("[hidden]"));
  $effect(() => { if (!agents.length) subagents.lineageOpen = false; });
</script>

{#if open && thread && !store.viewingSuperseded}
  <div class="session-dock" role="group" aria-label="Session tools">
    <OpenInEditor machineId={open.machineId} path={thread.workspace.path} />
    <button class="tool" type="button" data-tooltip={terminalOpen ? "Hide terminal" : "Show terminal"} aria-label={terminalOpen ? "Hide terminal" : "Show terminal"} aria-pressed={terminalOpen} aria-controls="workspace-terminal" disabled={!store.isConnected(open.machineId) || store.openReadOnly} onclick={() => (terminalOpen = !terminalOpen)}><Icon name="terminal" size={16} /></button>
    <button class="tool" type="button" data-tooltip={store.openOffline ? "Machine offline" : isGit ? `Show changes · ${changes ?? "…"}` : "Not a Git workspace"} aria-label="Show changes" aria-describedby={isGit ? changesBadgeId : undefined} aria-controls="workspace-changes" disabled={!isGit || store.openReadOnly || store.openOffline} onclick={onchanges}>
      <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9.5 1.75H3.75a1 1 0 0 0-1 1v10.5a1 1 0 0 0 1 1h8.5a1 1 0 0 0 1-1V5.5zM9.5 1.75V5.5h3.75M5.5 8h5M8 5.5v5M5.5 12h5" /></svg>
      {#if isGit}<span id={changesBadgeId} class="badge" class:active={changes !== null && changes > 0}>{changes ?? "—"}<span class="sr-only">{changes === null ? " changed-file count unavailable" : ` changed ${changes === 1 ? "file" : "files"}`}</span></span>{/if}
    </button>
    {#if project}
      <!-- The repository's forge mark when known (GitHub or GitLab); otherwise the generic Tasks glyph. -->
      <button class="tool tasks-tool" type="button" data-tooltip={`Tasks for ${project.name}`} aria-label={`Tasks for ${project.name}`} aria-pressed={store.view === "tasks"} onclick={() => { store.tasksProject = { machineId: open.machineId, projectId: project.id }; store.view = "tasks"; }}><Icon name={project.repository?.forge ?? "tasks"} size={16} /></button>
    {/if}
    {#if agents.length}
      <button bind:this={agentsButton} class="tool agents" class:attention={waiting > 0} type="button" data-tooltip={waiting ? `${waiting} waiting · ${active} running` : "Agents (⌥/Alt+A)"} aria-label="Show agent lineage" aria-describedby={badgeId} aria-expanded={lineageOpen} aria-controls={lineageId} onclick={() => { subagents.lineageOpen = !subagents.lineageOpen; }}>
        <Icon name="ghost" size={16} /><span id={badgeId} class="badge" data-animation-cadence="attention" class:active={active > 0}>{active}<span class="sr-only"> active agents{waiting ? `, ${waiting} waiting on you` : ""}</span></span>
      </button>
    {/if}
  </div>
  {#if lineageOpen && agentsButton}
    <SubagentLineage id={lineageId} anchor={agentsButton} onclose={() => { subagents.lineageOpen = false; }} onoverview={onagents} />
  {/if}
{/if}

<style>
  .session-dock { position: relative; z-index: 2; display: flex; align-items: center; width: fit-content; max-width: calc(100% - 28px); margin: -1px auto 0; padding: 4px 6px 5px; border: 1px solid var(--dock-outline, var(--composer-border)); border-top: 0; border-radius: 0 0 15px 15px; background: var(--composer-bg); transition: border-color 140ms ease; }
  /* Cover the composer's bottom edge only where its surface continues into the toolbar. */
  .session-dock::before { content: ""; position: absolute; inset: 0 0 auto; height: 1px; background: var(--composer-bg); pointer-events: none; }
  .tool { display: inline-flex; align-items: center; justify-content: center; gap: 5px; min-width: 34px; height: 30px; padding: 0 8px; border: 0; border-radius: 7px; background: transparent; color: var(--muted); }
  .tool:hover:not(:disabled) { background: var(--panel-hover); color: var(--text); }
  .tool[aria-pressed="true"] { background: var(--accent-soft); color: var(--accent); }
  .tool:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .tool:disabled { opacity: .45; cursor: default; }
  .badge { display: inline-flex; align-items: center; justify-content: center; min-width: 16px; height: 16px; padding: 0 4px; border-radius: 5px; background: var(--panel-hover); color: var(--muted); font: 10px/1 var(--mono); font-variant-numeric: tabular-nums; }
  .badge.active { background: var(--accent-soft); color: var(--accent); }
  .tool.attention, .tool.attention .badge { color: var(--warn); }
  .tool.attention .badge { background: color-mix(in srgb, var(--warn) 12%, var(--bg)); animation: attention-glow 7.8s ease-in-out infinite; }
  /* A 2.8-second pulse followed by five seconds at the resting glow. */
  @keyframes attention-glow { 0%, 35.897436%, 100% { box-shadow: 0 0 3px color-mix(in srgb, var(--warn) 25%, transparent); } 17.948718% { box-shadow: 0 0 5px color-mix(in srgb, var(--warn) 65%, transparent), 0 0 12px color-mix(in srgb, var(--warn) 40%, transparent); } }
  @media (prefers-reduced-motion: reduce) { .tool.attention .badge { animation: none; box-shadow: 0 0 5px color-mix(in srgb, var(--warn) 35%, transparent); } }
  .sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; border: 0; }
</style>
