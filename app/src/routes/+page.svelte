<script lang="ts">
  import { onMount, tick } from "svelte";
  import { isTauri } from "@tauri-apps/api/core";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { THIS_DEVICE, store } from "$lib/store.svelte";
  import { clientCall } from "$lib/api";
  import Sidebar from "$lib/components/Sidebar.svelte";
  import ThreadView from "$lib/components/ThreadView.svelte";
  import ThreadHeader from "$lib/components/ThreadHeader.svelte";
  import ChangesView from "$lib/components/ChangesView.svelte";
  import Toasts from "$lib/components/Toasts.svelte";
  import SettingsView from "$lib/components/settings/SettingsView.svelte";
  import UsageView from "$lib/components/UsageView.svelte";
  import TasksView from "$lib/components/issues/TasksView.svelte";
  import OmpSetupDialog from "$lib/components/OmpSetupDialog.svelte";
  import DeleteThreadDialog from "$lib/components/DeleteThreadDialog.svelte";
  import SoftwareUpdateNotice from "$lib/components/SoftwareUpdateNotice.svelte";
  import StatusBar from "$lib/components/StatusBar.svelte";
  import TerminalPanel from "$lib/components/TerminalPanel.svelte";
  import AgentHub from "$lib/components/AgentHub.svelte";
  import ChildThread from "$lib/components/ChildThread.svelte";
  import { subagents } from "$lib/subagents.svelte";
  import SessionDock from "$lib/components/SessionDock.svelte";
  import { deviceIcons } from "$lib/deviceIcons.svelte";
  import { editors } from "$lib/editors.svelte";
  import { composerPreferences } from "$lib/composer-preferences.svelte";
  import PageHeader from "$lib/components/PageHeader.svelte";
  import NoliLogo from "$lib/components/brand/NoliLogo.svelte";
  import { appearance } from "$lib/appearance.svelte";
  import { togglePage, focusNavButton } from "$lib/components/AppNav.svelte";
  import { SETTINGS_SECTIONS } from "$lib/settings-sections";
  import { isSnoozed } from "$lib/snooze";
  import { startupText } from "$lib/sources";
  import { toasts } from "$lib/toasts.svelte";
  import { CONTEXT_SOURCE_EVENT } from "$lib/context-navigation";
  import { SHOW_CHANGES_EVENT, changesAvailable } from "$lib/changes-navigation.svelte";
  import type { ContextReference } from "@melonsmasher/noli-presentation/composer";
  onMount(() => {
    const reveal = async (event: Event) => {
      const reference = (event as CustomEvent<ContextReference>).detail;
      if (reference.source.machineId !== store.open?.machineId || reference.source.threadId !== store.open?.id) return;
      store.view = "inbox"; changesOpen = false;
      if (reference.kind === "terminal") { terminalOpen = true; return; }
      if (reference.source.agentId || reference.kind === "agent") {
        subagents.open(reference.source.agentId ?? reference.source.itemId ?? null);
      } else subagents.open(null);
    };
    window.addEventListener(CONTEXT_SOURCE_EVENT, reveal);
    window.addEventListener(SHOW_CHANGES_EVENT, showChanges);
    return () => { window.removeEventListener(CONTEXT_SOURCE_EVENT, reveal); window.removeEventListener(SHOW_CHANGES_EVENT, showChanges); };
  });

  let changesOpen = $state(false);
  let sidebarOpen = $state(true);
  let viewportWidth = $state(typeof window === "undefined" ? 1024 : window.innerWidth);
  let preferredSidebarWidth = $state(268);
  const sidebarMax = $derived(Math.max(240, Math.min(480, viewportWidth - 360)));
  const sidebarWidth = $derived(Math.max(240, Math.min(sidebarMax, preferredSidebarWidth)));
  let sidebarDrag = $state<{ pointerId: number; startX: number; startWidth: number } | null>(null);
  function saveSidebarWidth() {
    try { localStorage.setItem("noli.sidebar.width", JSON.stringify(preferredSidebarWidth)); }
    catch { /* The width still applies for this session. */ }
  }
  function startSidebarResize(event: PointerEvent) {
    if (event.button !== 0 || sidebarDrag) return;
    const target = event.currentTarget as HTMLElement;
    target.setPointerCapture(event.pointerId);
    event.preventDefault();
    target.focus({ preventScroll: true });
    sidebarDrag = { pointerId: event.pointerId, startX: event.clientX, startWidth: sidebarWidth };
  }
  function moveSidebarResize(event: PointerEvent) {
    if (sidebarDrag?.pointerId !== event.pointerId) return;
    preferredSidebarWidth = Math.max(240, Math.min(sidebarMax, sidebarDrag.startWidth + event.clientX - sidebarDrag.startX));
  }
  function stopSidebarResize(event: PointerEvent) {
    if (sidebarDrag?.pointerId !== event.pointerId) return;
    sidebarDrag = null;
    const target = event.currentTarget as HTMLElement;
    if (target.hasPointerCapture(event.pointerId)) target.releasePointerCapture(event.pointerId);
    saveSidebarWidth();
  }
  function sidebarResizeKey(event: KeyboardEvent) {
    let width: number;
    switch (event.key) {
      case "ArrowLeft": width = sidebarWidth - (event.shiftKey ? 48 : 16); break;
      case "ArrowRight": width = sidebarWidth + (event.shiftKey ? 48 : 16); break;
      case "Home": width = 240; break;
      case "End": width = sidebarMax; break;
      default: return;
    }
    event.preventDefault();
    preferredSidebarWidth = Math.max(240, Math.min(sidebarMax, width));
    saveSidebarWidth();
  }
  onMount(() => {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem("noli.sidebar.width") ?? "null");
      if (typeof saved === "number" && Number.isFinite(saved)) preferredSidebarWidth = Math.max(240, Math.min(480, saved));
    } catch { /* Missing or invalid storage uses the default width. */ }
  });
  const isMac = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform);
  let macFullscreen = $state(false);
  let newThreadFor = $state<string | null>(null);
  onMount(() => {
    const chooseProject = () => { store.view = "inbox"; sidebarOpen = true; newThreadFor = "change"; };
    window.addEventListener("noli:choose-project", chooseProject);
    return () => window.removeEventListener("noli:choose-project", chooseProject);
  });
  let threadView = $state<ThreadView | null>(null);
  let terminalOpen = $state(false);
  let terminalMounted = $state(false);
  const agentsOpen = $derived(subagents.overviewOpen);
  const selectedAgentId = $derived(subagents.selectedId);
  const selectedAgent = $derived(subagents.selected);
  let childThread = $state<ChildThread | null>(null);
  subagents.connect(() => store.view === "inbox" && !changesOpen);
  function openAgents() {
    if (!store.open || store.viewingSuperseded) return;
    store.view = "inbox";
    changesOpen = false;
    subagents.showOverview();
  }
  async function closeAgents() {
    subagents.open(null);
    await tick();
    document.querySelector<HTMLElement>('.conversation-slot [role="textbox"]')?.focus();
  }
  function showChanges() {
    if (!changesAvailable()) return;
    changesOpen = true;
  }
  async function closeChanges() {
    changesOpen = false;
    await tick();
    Array.from(document.querySelectorAll<HTMLButtonElement>('.session-dock [aria-label="Show changes"]')).find(button => !button.closest('[hidden]'))?.focus();
  }
  async function returnToComposer() {
    store.view = "inbox";
    changesOpen = false; subagents.open(null); terminalOpen = false;
    await tick();
    document.querySelector<HTMLElement>('.conversation-slot [role="textbox"][aria-label="Message"]')?.focus();
  }
  $effect(() => {
    store.viewKey;
    subagents.open(null);
    // Page choice belongs to navigation; roster/file selection belongs to a
    // thread. Keyed views remount with the newly selected thread's context.
    // A selection still loading keeps them: they return once it is installed.
    if (!store.selectedKey || store.viewingSuperseded) {
      subagents.closeOverview();
      changesOpen = false;
    }
  });
  $effect(() => {
    store.open?.key;
    terminalOpen = false;
    terminalMounted = false;
  });
  $effect(() => { if (terminalOpen) terminalMounted = true; });
  let checkedLocalOmp = $state(false);
  let checkedStartupChat = $state(false);
  let startupComplete = $state(false);
  let retryingStartup = $state(false);
  $effect(() => { if (store.startupReady) startupComplete = true; });
  async function retryStartup() {
    if (retryingStartup) return;
    retryingStartup = true;
    try { await store.retryStartup(); }
    catch (error) { store.bootError = error instanceof Error ? error.message : String(error); }
    finally { retryingStartup = false; }
  }


  $effect(() => {
    if (!startupComplete || checkedStartupChat || store.closing) return;
    if (store.open || store.opening || store.pendingChat || store.view !== "inbox") {
      checkedStartupChat = true;
      return;
    }
    if (!store.isConnected(THIS_DEVICE)) return;
    if (!store.inboxesReady) return;
    if (store.inbox.some(({ thread }) => !thread.settlement.settled && !isSnoozed(thread, Date.now()))) { checkedStartupChat = true; return; }
    checkedStartupChat = true;
    newThreadFor = "global";
  });

  $effect(() => {
    if (!startupComplete || checkedLocalOmp) return;
    const local = store.machines.find((view) => view.machine.transport.kind === "local");
    if (!local || local.state.state !== "connected") return;
    const info = store.servers[local.machine.id]?.info;
    if (!info) return;
    checkedLocalOmp = true;
    const omp = info.agents.find((agent) => agent.id === "omp");
    if (!omp || omp.state === "not_installed" || omp.state === "error" || info.omp_setup?.install) {
      store.ompSetup = { machineId: local.machine.id };
    } else {
      void store.readSettings(local.machine.id).then(settings => clientCall(local.machine.id, { command: "omp.control", profile: settings.omp?.default_profile ?? "default", request: { action: "workflow", workflow: "onboarding.status", parameters: {}, confirmed: false } })).then(({ result }) => {
        if (result.kind === "workflow" && (result.data as { completion?: boolean }).completion === false && !store.ompSetup) store.ompSetup = { machineId: local.machine.id };
      }).catch(() => { /* Runtime preparation and import also run on the server. */ });
    }
  });

  onMount(() => {
    void store.boot();
    const stopIconPreferences = store.watchPreferences(THIS_DEVICE);
    const stopIcons = deviceIcons.init({
      snapshot: () => store.preferences[THIS_DEVICE],
      ready: () => store.preferencesCurrent(THIS_DEVICE),
      machines: () => store.machines,
      info: id => store.servers[id]?.info,
      save: async (scope, edits) => await store.applyPreferences(THIS_DEVICE, scope, edits, "Machine icon") === "ok",
      unavailable: () => toasts.error("Connect to this device and load its preferences before changing machine icons.", "Machine icon"),
    });
    const stopEditors = editors.init();
    const stopComposerPreferences = composerPreferences.init();
    return () => { stopIcons(); stopIconPreferences(); stopEditors(); stopComposerPreferences(); }
  });

  onMount(() => {
    if (!isTauri() || !isMac) return;

    const window = getCurrentWindow();
    let disposed = false;
    let revision = 0;
    let unlisten: (() => void) | undefined;
    const syncFullscreen = async () => {
      const current = ++revision;
      try {
        const fullscreen = await window.isFullscreen();
        if (!disposed && current === revision) macFullscreen = fullscreen;
      } catch (error) {
        console.error("Could not read window fullscreen state", error);
      }
    };

    void window.onResized(() => void syncFullscreen()).then((stop) => {
      if (disposed) stop();
      else {
        unlisten = stop;
        void syncFullscreen();
      }
    }).catch((error) => console.error("Could not watch window fullscreen state", error));

    return () => {
      disposed = true;
      unlisten?.();
    };
  });
  const settingsSection = $derived(SETTINGS_SECTIONS.find(section => section.id === store.settingsSection) ?? SETTINGS_SECTIONS[0]!);
  const tasksTarget = $derived(store.tasksProject ?? (store.open && store.openSummary?.project_id ? { machineId: store.open.machineId, projectId: store.openSummary.project_id } : null));
  const tasksProject = $derived(tasksTarget ? store.servers[tasksTarget.machineId]?.projects[tasksTarget.projectId] : null);
  async function leavePage() {
    const page = store.view;
    store.view = "inbox";
    await tick();
    if (page === "settings" || page === "usage") focusNavButton(page);
    else if (page === "tasks") {
      const button = document.querySelector<HTMLButtonElement>(".tasks-tool");
      if (button && !button.closest("[hidden]")) button.focus({ preventScroll: true });
      else store.focusComposer();
    }
  }


  function onkeydown(event: KeyboardEvent) {
    if (!startupComplete) return;
    if (document.querySelector("dialog[open]")) return;
    const mod = event.metaKey || event.ctrlKey;
    const key = event.key.toLowerCase();
    // Option+A produces “å” on macOS; use the physical key as well as the key value.
    if (event.altKey && !mod && !event.shiftKey && (event.code === "KeyA" || key === "a")) {
      if (event.defaultPrevented || event.isComposing || store.view !== "inbox" || !store.open) return;
      event.preventDefault();
      if (!event.repeat) openAgents();
      return;
    }
    if (event.altKey && !mod && !event.shiftKey && selectedAgentId && store.view === "inbox" && !changesOpen && !event.defaultPrevented && !event.isComposing) {
      if (event.key === "ArrowUp") { event.preventDefault(); subagents.parent(); return; }
      if (event.code === "BracketLeft" || event.code === "BracketRight") { event.preventDefault(); subagents.sibling(event.code === "BracketLeft" ? -1 : 1); return; }
    }
    if (mod && !event.altKey && !event.shiftKey && (key === "s" || key === "u" || key === "r" || key === "d")) {
      const open = store.open;
      if (event.defaultPrevented || event.isComposing || store.view !== "inbox" || !open || store.openReadOnly || document.querySelector("dialog[open]")) return;
      event.preventDefault();
      // A held shortcut must not act on the next thread after selection advances.
      if (!event.repeat) {
        if (key === "s") void store.settleThread(open.machineId, open.id);
        else if (key === "u") void store.unsettleThread(open.machineId, open.id);
        else if (key === "r") void store.archiveThread(open.machineId, open.id);
        else void store.deleteThread(open.machineId, open.id);
      }
      return;
    }
    if (mod && !event.altKey && !event.shiftKey && key === "t") {
      if (event.defaultPrevented || event.isComposing) return;
      event.preventDefault();
      if (event.repeat) return;
      store.view = "inbox";
      sidebarOpen = true;
      newThreadFor = "global";
      return;
    }
    if (mod && event.key === "`") {
      if (store.view === "inbox" && store.open && !store.openReadOnly) {
        event.preventDefault();
        terminalOpen = !terminalOpen;
      }
      return;
    }
    if (mod && event.key === "Enter") {
      if (event.target instanceof Element && event.target.closest(".xterm")) return;
      if (store.open && !agentsOpen && !changesOpen && store.view === "inbox") {
        event.preventDefault();
        if (selectedAgentId) childThread?.sendFromShortcut();
        else threadView?.sendFromShortcut(event);
      }
      return;
    }
    if (mod && event.key === "\\") {
      if (event.defaultPrevented || event.isComposing || store.view !== "inbox") return;
      event.preventDefault();
      if (!event.repeat) { if (changesOpen) void closeChanges(); else showChanges(); }
      return;
    }
    if (event.key === "Escape") {
      if (store.view === "inbox" && selectedAgentId && !agentsOpen && !changesOpen && !event.defaultPrevented && !event.isComposing && !(event.target instanceof HTMLInputElement)) {
        event.preventDefault();
        openAgents();
        return;
      }
      if (store.view !== "inbox" && !event.defaultPrevented && !event.isComposing && !(event.target instanceof HTMLInputElement)) {
        event.preventDefault();
        void leavePage();
      }
      newThreadFor = null;
    }
    if (mod && event.key === ",") {
      event.preventDefault();
      void togglePage("settings");
    }
  }
</script>

<svelte:window {onkeydown} bind:innerWidth={viewportWidth} />

{#snippet sessionTools()}
  <SessionDock bind:terminalOpen onchanges={showChanges} onagents={openAgents} />
{/snippet}

{#if !startupComplete}
  <div class="startup-screen" aria-busy={!store.startupError}>
    <div class="startup-drag-region" data-tauri-drag-region></div>
    {#if store.startupError}
      <div class="boot-error" role="alert">
        <h3>Noli could not start</h3>
        <p class="mono">{store.startupError}</p>
        <button class="btn primary" type="button" disabled={retryingStartup} onclick={() => { void retryStartup(); }}>Retry</button>
      </div>
    {:else}
      <div class="startup-loading" role="status">
        <NoliLogo variant="wordmark" size={64} working={store.anyAgentRunning} themeKey={`${appearance.theme.id}/${appearance.variant.label}`} />
        <p>{startupText(store.startupStage)}</p>
      </div>
    {/if}
  </div>
{:else}
<div class="app-frame">
<div class="app-window" class:resizing-sidebar={sidebarDrag !== null} style:--sidebar-w="{sidebarWidth}px">
<div class="window-chrome" class:settings-chrome={store.view === "settings"} class:sidebar-visible={store.view === "settings" || sidebarOpen}>
  <header class="titlebar" class:mac-windowed={isMac && !macFullscreen} data-tauri-drag-region>
  {#if store.view !== "settings"}
    <button class="sidebar-toggle" type="button" data-tooltip={sidebarOpen ? "Collapse sidebar" : "Expand sidebar"} aria-label={sidebarOpen ? "Collapse sidebar" : "Expand sidebar"} aria-expanded={sidebarOpen} aria-controls="inbox-sidebar" onclick={() => (sidebarOpen = !sidebarOpen)}>
      <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><rect x="2" y="2.5" width="12" height="11" rx="2" /><path d="M6 2.5v11" /></svg>
    </button>
  {:else}
    <span class="sidebar-toggle-space" aria-hidden="true" data-tauri-drag-region></span>
  {/if}
  <span class="brand" data-tauri-drag-region><NoliLogo variant="wordmark" size={22} working={store.anyAgentRunning} themeKey={`${appearance.theme.id}/${appearance.variant.label}`} /></span>
  </header>
  <div class="workspace-titlebar" data-tauri-drag-region>
    {#if store.view === "inbox"}
      <ThreadHeader {agentsOpen} childSelected={selectedAgentId !== null} {changesOpen} onconversation={() => { changesOpen = false; void closeAgents(); }} onagents={openAgents} onclosechanges={() => { void closeChanges(); }} />
    {:else if store.view === "settings"}
      <PageHeader crumbs={["Settings", settingsSection.label]} breadcrumbOnly onback={() => { void leavePage(); }} />
    {:else if store.view === "usage"}
      <PageHeader crumbs={["Metrics"]} onback={() => { void leavePage(); }} />
    {:else if store.view === "tasks"}
      <PageHeader crumbs={["Tasks", tasksProject?.name ?? "Project"]} onback={() => { void leavePage(); }} />
    {/if}
  </div>
</div>
{#if store.view === "settings" || sidebarOpen}
  <!-- A focusable, adjustable separator implements the ARIA window-splitter pattern. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
  <div class="sidebar-resizer" class:usage-resizer={store.view === "usage"} class:settings-resizer={store.view === "settings"} role="separator" tabindex="0"
    aria-label="Resize sidebar" aria-orientation="vertical" aria-valuemin={240} aria-valuemax={sidebarMax} aria-valuenow={sidebarWidth}
    data-tooltip="Resize sidebar"
    onpointerdown={startSidebarResize} onpointermove={moveSidebarResize} onpointerup={stopSidebarResize}
    onpointercancel={stopSidebarResize} onlostpointercapture={stopSidebarResize} onkeydown={sidebarResizeKey}></div>
{/if}
<div class="shell" class:usage-active={store.view === "usage"}>
  <!-- Settings hides the inbox sidebar rather than unmounting it: Back then only shows it again (the sidebar holds its rows while hidden). -->
  <div id="inbox-sidebar" class="sidebar-slot" hidden={!sidebarOpen || store.view === "settings"}><Sidebar bind:newThreadFor shown={sidebarOpen && store.view !== "settings"} /></div>
  <div class="workspace">
    {#each store.machines.filter((machine) => machine.machine.transport.kind === "local") as machine (machine.machine.id)}
      {#if store.servers[machine.machine.id]?.info?.agents.some((agent) => agent.id === "omp" && agent.state === "not_installed")}
        <div class="setup-required" role="status">
          <span>OMP is needed to run agents on {store.machineLabel(machine.machine.id)}.</span>
          <button class="btn sm" type="button" onclick={() => (store.ompSetup = { machineId: machine.machine.id })}>Set up OMP</button>
        </div>
      {/if}
    {/each}
    <div class="workspace-content">
      {#if store.view === "settings"}<SettingsView />{/if}
      {#if store.view === "usage"}<UsageView />{/if}
      {#if store.view === "tasks"}<TasksView />{/if}
      {#if store.view === "inbox" && changesOpen && store.open}
        {#key store.viewKey}<ChangesView onclose={() => { void closeChanges(); }} oninsert={() => { void returnToComposer(); }} />{/key}
      {/if}
      <!-- Root and child renderers stay mounted behind Settings/Metrics and the overview;
           each surface suspends presentation and polling while covered. -->
      <div class="conversation-content" hidden={store.view !== "inbox" || (changesOpen && !!store.open)}>
      <div class="conversation-slot" hidden={(agentsOpen || !!selectedAgentId) && !!store.open}><ThreadView bind:this={threadView} sessionDock={sessionTools} visible={store.view === "inbox" && !((changesOpen || agentsOpen || !!selectedAgentId) && store.open)} /></div>
      {#if selectedAgentId && store.open}
        <div class="conversation-slot" hidden={agentsOpen}><ChildThread bind:this={childThread} sessionDock={sessionTools} visible={store.view === "inbox" && !changesOpen && !agentsOpen} /></div>
      {/if}
      {#if agentsOpen && store.open}
        {#key store.viewKey}<AgentHub visible={store.view === "inbox" && !changesOpen} onclose={() => subagents.closeOverview()} />{/key}
      {/if}
      </div>
    </div>
    {#if store.open && terminalMounted && !store.openReadOnly}
      {#key store.open.key}
        <TerminalPanel machineId={store.open.machineId} threadId={store.open.id} visible={terminalOpen && store.view === "inbox"} onHide={() => terminalOpen = false} onExit={() => { terminalOpen = false; terminalMounted = false; }} oninsert={() => { void returnToComposer(); }} />
      {/key}
    {/if}
    <!-- Hide without unmounting: bar state survives auxiliary pages. -->
    <div class="status-bar-slot" hidden={store.view !== "inbox"}><StatusBar agentsOpen={agentsOpen || !!selectedAgentId} {selectedAgent} childSelected={selectedAgentId !== null} /></div>
  </div>
</div>
</div>
</div>
{/if}
<SoftwareUpdateNotice />
<Toasts />
<DeleteThreadDialog />
{#each store.ompSetup ? [store.ompSetup.machineId] : [] as machineId (machineId)}
  <OmpSetupDialog {machineId} onclose={() => (store.ompSetup = null)} />
{/each}

<style>
  .startup-screen { position: relative; display: grid; place-items: center; width: 100%; height: 100dvh; background: var(--bg); color: var(--muted); }
  .startup-drag-region { position: absolute; top: 0; left: 0; right: 0; height: var(--titlebar-h); }
  .startup-loading { position: relative; display: grid; justify-items: center; }
  .startup-loading p { position: absolute; top: 100%; margin: 18px 0 0; width: max-content; font-size: var(--fs-sm); }
  .conversation-content { display: flex; flex: 1; min-width: 0; min-height: 0; }
  .conversation-content[hidden] { display: none; }
  .conversation-slot { display: flex; flex: 1; min-width: 0; min-height: 0; }
  .conversation-slot[hidden] { display: none; }
  .app-frame { display: flex; height: 100dvh; width: 100%; }
  .app-window { position: relative; display: flex; flex-direction: column; flex: 1; min-width: 0; height: 100%; }
  .window-chrome { display: flex; flex-shrink: 0; background: var(--bg); }
  .workspace-titlebar { flex: 1; min-width: 0; }
  .window-chrome.sidebar-visible .titlebar { width: var(--sidebar-w); border-right: 1px solid var(--border); }
  .window-chrome:not(.sidebar-visible) .titlebar { background: transparent; }
  .window-chrome:not(.sidebar-visible) .brand { display: none; }
  .setup-required { display: flex; align-items: center; flex-wrap: wrap; gap: 10px; padding: 10px 16px; background: var(--panel); border-bottom: 1px solid var(--border); font-size: var(--fs-sm); }
  .setup-required span { flex: 1; min-width: 180px; }
  .titlebar {
    display: flex;
    align-items: center;
    min-height: var(--titlebar-h);
    padding-left: 12px;
    gap: 8px;
    padding-right: 12px;
    flex-shrink: 0;
    background: var(--panel);
    position: relative;
    user-select: none;
    -webkit-user-select: none;
  }
  /* Only windowed macOS needs breathing room after the traffic lights. */
  .titlebar.mac-windowed { padding-left: 104px; }
  .sidebar-toggle { display: inline-flex; align-items: center; justify-content: center; width: 28px; height: 28px; padding: 0; color: var(--muted); background: transparent; border: 0; border-radius: var(--radius-sm); }
  .sidebar-toggle:hover { color: var(--text); background: var(--panel-hover); }
  .sidebar-toggle-space { width: 28px; height: 28px; flex-shrink: 0; }
  .sidebar-slot { flex-shrink: 0; height: 100%; }
  .sidebar-slot[hidden] { display: none; }
  .sidebar-resizer { position: absolute; left: calc(var(--sidebar-w) - 4px); top: var(--titlebar-h); bottom: 0; width: 8px; cursor: col-resize; touch-action: none; z-index: 20; outline: none; }
  .sidebar-resizer::after { content: ""; position: absolute; inset: 0 3px; background: var(--accent); opacity: 0; }
  .sidebar-resizer:hover::after, .sidebar-resizer:focus-visible::after, .resizing-sidebar .sidebar-resizer::after { opacity: 1; }
  .resizing-sidebar, .resizing-sidebar :global(*) { cursor: col-resize !important; user-select: none !important; -webkit-user-select: none !important; }
  .brand { display: inline-flex; align-items: center; }
  .brand :global(.noli-logo) { pointer-events: none; }
  /* Menus can extend outside their pane; html/body own window-edge clipping. */
  .shell {
    display: flex;
    flex: 1;
    min-height: 0;
    width: 100%;
  }
  .workspace { position: relative; display: flex; flex-direction: column; flex: 1; min-width: 0; min-height: 0; }
  .workspace::after { content: ""; position: absolute; inset: 0; z-index: 100; pointer-events: none; border-radius: var(--radius); opacity: 0; box-shadow: inset 0 0 0 2px color-mix(in srgb, var(--accent) 55%, transparent), inset 0 0 28px color-mix(in srgb, var(--accent) 22%, transparent); transition: opacity 140ms ease; }
  .workspace:global(.dragging-images)::after { opacity: 1; }
  @media (prefers-reduced-motion: reduce) { .workspace::after { transition: none; } }
  .workspace-content { display: flex; flex: 1; min-height: 0; }
  .status-bar-slot { flex-shrink: 0; }
  .status-bar-slot[hidden] { display: none; }
  @media (max-width: 640px) {
    .sidebar-resizer.settings-resizer, .settings-chrome .sidebar-toggle-space, .settings-chrome .brand { display: none; }
    .window-chrome.settings-chrome .titlebar:not(.mac-windowed) { display: none; }
    .window-chrome.settings-chrome .titlebar.mac-windowed { width: 82px; padding: 0; }
  }
  @media (max-width: 760px) {
    .sidebar-resizer.usage-resizer { display: none; }
    .shell.usage-active { flex-direction: column; }
    .usage-active .sidebar-slot { width: 100%; height: min(30dvh, 240px); border-bottom: 1px solid var(--border); }
    .usage-active .sidebar-slot :global(.sidebar-frame) { width: 100%; min-width: 0; border-right: 0; }
  }
  .workspace :global(.settings) { flex: 1; min-height: 0; }
  .boot-error {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    width: 100%;
    color: var(--muted);
  }
  .boot-error h3 {
    margin: 0;
    color: var(--text);
  }
  .boot-error p {
    margin: 0;
    max-width: 520px;
    text-align: center;
    overflow-wrap: anywhere;
  }
</style>
