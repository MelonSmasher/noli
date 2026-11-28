<script lang="ts">
  import Icon from "./Icon.svelte";
  import TerminalPane from "./TerminalPane.svelte";
  import { terminalAppearance } from "$lib/terminal-appearance.svelte";
  import { appearance } from "$lib/appearance.svelte";
  import { paletteFor } from "@melonsmasher/noli-presentation/themes";
  import { activeGroup, addGroup, closePane, cycleGroup, focusPane, initialLayout, paneCount, resizeSplit, setTitle, splitActive, type TerminalLayout } from "$lib/terminal-layout";

  let { machineId, threadId, visible, onHide, onExit, oninsert }: {
    machineId: string; threadId: string; visible: boolean; onHide: () => void; onExit: () => void; oninsert: () => void;
  } = $props();


  /** Each shell holds one server terminal; servers allow 16 in total. */
  const PANE_LIMIT = 16;
  const MIN_HEIGHT = 120;
  /** Room left for the conversation above a non-maximized panel. */
  const CONVERSATION_ROOM = 160;
  const KEY_STEP = 24;

  let panel: HTMLElement;
  let layout = $state<TerminalLayout>(initialLayout());
  let restarts = $state<Record<number, number>>({});
  let maximized = $state(false);
  /** Height of the space the panel shares with the conversation, tracked so limits follow window resizes. */
  let available = $state(0);
  const group = $derived(activeGroup(layout));
  const count = $derived(paneCount(layout));
  const full = $derived(count >= PANE_LIMIT);
  const maxHeight = $derived(Math.max(MIN_HEIGHT, available - CONVERSATION_ROOM));
  const height = $derived(maximized ? Math.max(MIN_HEIGHT, available) : Math.min(maxHeight, Math.max(MIN_HEIGHT, terminalAppearance.height)));

  /** The chosen theme's dark style, scoped to the terminal so it stays dark in light styles. */
  const palette = $derived(paletteFor(appearance.terminalVariant));
  const xtermTheme = $derived({ background: palette["--bg"], foreground: palette["--text"], cursor: palette["--text"], selectionBackground: palette["--border"] });
  $effect(() => { for (const [name, value] of Object.entries(palette)) panel.style.setProperty(name, value); });
  $effect(() => {
    const container = panel.parentElement;
    if (!container) return;
    const observer = new ResizeObserver(() => { available = container.clientHeight; });
    observer.observe(container);
    available = container.clientHeight;
    return () => observer.disconnect();
  });

  function label(paneId: number, title: string) {
    if (title) return title;
    let n = 0;
    for (const g of layout.groups) for (const pane of g.panes) { n += 1; if (pane.id === paneId) return `Terminal ${n}`; }
    return "Terminal";
  }
  function newTab() { if (!full) layout = addGroup(layout); }
  function split() { if (!full) layout = splitActive(layout); }
  function close(paneId: number) {
    layout = closePane(layout, paneId);
    if (layout.groups.length === 0) onExit();
  }
  function restartActive() {
    if (group) restarts = { ...restarts, [group.active]: (restarts[group.active] ?? 0) + 1 };
  }
  function setHeight(value: number) {
    maximized = false;
    terminalAppearance.setHeight(Math.min(maxHeight, Math.max(MIN_HEIGHT, value)));
  }

  function dragHeight(event: PointerEvent) {
    if (event.button !== 0) return;
    const target = event.currentTarget as HTMLElement;
    const startY = event.clientY, startHeight = height;
    target.setPointerCapture(event.pointerId);
    const move = (e: PointerEvent) => setHeight(startHeight + startY - e.clientY);
    const stop = () => { target.removeEventListener("pointermove", move); target.removeEventListener("pointerup", stop); target.removeEventListener("pointercancel", stop); };
    target.addEventListener("pointermove", move); target.addEventListener("pointerup", stop); target.addEventListener("pointercancel", stop);
  }
  function heightKey(event: KeyboardEvent) {
    if (event.key === "ArrowUp" || event.key === "ArrowDown") {
      event.preventDefault();
      setHeight(height + (event.key === "ArrowUp" ? KEY_STEP : -KEY_STEP));
    } else if (event.key === "Home" || event.key === "End") {
      event.preventDefault();
      setHeight(event.key === "Home" ? maxHeight : MIN_HEIGHT);
    }
  }

  function dragDivider(event: PointerEvent, groupId: number, divider: number) {
    if (event.button !== 0) return;
    const target = event.currentTarget as HTMLElement;
    const width = target.parentElement?.clientWidth ?? 0;
    if (!width) return;
    let lastX = event.clientX;
    target.setPointerCapture(event.pointerId);
    const move = (e: PointerEvent) => { layout = resizeSplit(layout, groupId, divider, (e.clientX - lastX) / width); lastX = e.clientX; };
    const stop = () => { target.removeEventListener("pointermove", move); target.removeEventListener("pointerup", stop); target.removeEventListener("pointercancel", stop); };
    target.addEventListener("pointermove", move); target.addEventListener("pointerup", stop); target.addEventListener("pointercancel", stop);
  }
  function dividerKey(event: KeyboardEvent, groupId: number, divider: number) {
    if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
    event.preventDefault();
    layout = resizeSplit(layout, groupId, divider, event.key === "ArrowLeft" ? -0.05 : 0.05);
  }

  /** VS Code's tab shortcuts, while focus is inside the panel. */
  function panelKey(event: KeyboardEvent) {
    const mod = event.metaKey || event.ctrlKey;
    if (mod && event.shiftKey && !event.altKey && event.code === "Backquote") { event.preventDefault(); event.stopPropagation(); newTab(); }
    else if (mod && !event.shiftKey && !event.altKey && event.code === "Backslash") { event.preventDefault(); split(); }
    else if (mod && event.shiftKey && !event.altKey && (event.code === "BracketLeft" || event.code === "BracketRight")) {
      event.preventDefault();
      layout = cycleGroup(layout, event.code === "BracketRight" ? 1 : -1);
    }
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<section id="workspace-terminal" class="terminal-panel" class:maximized bind:this={panel} hidden={!visible} style:height="{height}px" aria-label="Workspace terminal" onkeydown={panelKey}>
  <button class="resize-handle" aria-label="Resize terminal" data-tooltip="Resize · double-click to maximize" onpointerdown={dragHeight} ondblclick={() => (maximized = !maximized)} onkeydown={heightKey}></button>
  <div class="terminal-head">
    <span class="terminal-label"><Icon name="terminal" size={13} />Terminal</span>
    <span class="spacer"></span>
    <button class="btn ghost sm icon" data-tooltip={full ? `Close a terminal first (limit ${PANE_LIMIT})` : "New terminal"} aria-label="New terminal" disabled={full} onclick={newTab}><Icon name="plus" size={13} /></button>
    <button class="btn ghost sm icon" data-tooltip={full ? `Close a terminal first (limit ${PANE_LIMIT})` : "Split terminal"} aria-label="Split terminal" disabled={full} onclick={split}><Icon name="split" size={13} /></button>
    <button class="btn ghost sm icon" data-tooltip="Restart terminal" aria-label="Restart terminal" disabled={!group} onclick={restartActive}><Icon name="refresh" size={13} /></button>
    <button class="btn ghost sm icon" data-tooltip={maximized ? "Restore panel size" : "Maximize panel size"} aria-label={maximized ? "Restore panel size" : "Maximize panel size"} aria-pressed={maximized} onclick={() => (maximized = !maximized)}><Icon name={maximized ? "minimize" : "maximize"} size={13} /></button>
    <button class="btn ghost sm icon" data-tooltip="Hide terminal" aria-label="Hide terminal panel" onclick={onHide}><Icon name="x" size={13} /></button>
  </div>
  <div class="terminal-main">
    <div class="terminal-groups">
      {#each layout.groups as g (g.id)}
        <div class="terminal-group" hidden={g.id !== layout.active}>
          {#each g.panes as pane, index (pane.id)}
            {#if index > 0}
              <button class="split-divider" aria-label="Resize split" onpointerdown={(e) => dragDivider(e, g.id, index - 1)} onkeydown={(e) => dividerKey(e, g.id, index - 1)}></button>
            {/if}
            <div class="terminal-slot" class:focused={g.panes.length > 1 && pane.id === g.active} style:flex-grow={g.sizes[index]}>
              <TerminalPane {machineId} {threadId} theme={xtermTheme} visible={visible && g.id === layout.active} active={g.id === layout.active && pane.id === g.active} restart={restarts[pane.id] ?? 0}
                onTitle={(title) => (layout = setTitle(layout, pane.id, title))}
                onExit={() => close(pane.id)}
                oninsert={() => { maximized = false; oninsert(); }}
                onFocus={() => (layout = focusPane(layout, pane.id))} />
            </div>
          {/each}
        </div>
      {/each}
    </div>
    {#if count > 1}
    <div class="terminal-tabs" role="tablist" aria-label="Terminals" aria-orientation="vertical">
      {#each layout.groups as g (g.id)}
        {#each g.panes as pane, index (pane.id)}
          <div class="terminal-tab" class:selected={g.id === layout.active && (g.panes.length === 1 || pane.id === g.active)} class:in-split={g.panes.length > 1}>
            <button class="tab-hit" role="tab" aria-selected={g.id === layout.active && pane.id === g.active} onclick={() => (layout = focusPane(layout, pane.id))}>
              {#if g.panes.length > 1}<span class="tree" aria-hidden="true">{index === 0 ? "┌" : index === g.panes.length - 1 ? "└" : "├"}</span>{/if}
              <Icon name="terminal" size={13} />
              <span class="tab-label">{label(pane.id, pane.title)}</span>
            </button>
            <button class="tab-close" aria-label="Kill terminal {label(pane.id, pane.title)}" data-tooltip="Kill terminal" onclick={() => close(pane.id)}><Icon name="x" size={11} /></button>
          </div>
        {/each}
      {/each}
    </div>
    {/if}
  </div>
</section>

<style>
  .terminal-panel { position: relative; flex-shrink: 0; min-height: 120px; display: flex; flex-direction: column; background: var(--bg); color: var(--text); color-scheme: dark; border-top: 1px solid var(--border); overflow: hidden; animation: reveal 140ms ease-out; }
  .terminal-panel[hidden] { display: none; }
  .resize-handle { position: absolute; top: 0; left: 0; width: 100%; height: 7px; border: 0; padding: 0; background: transparent; cursor: ns-resize; touch-action: none; z-index: 2; transition: background-color 120ms ease; }
  .resize-handle:hover, .resize-handle:active { background: color-mix(in srgb, var(--accent) 55%, transparent); }
  .resize-handle:focus-visible { background: var(--accent); outline: none; }
  .terminal-head { display: flex; align-items: center; gap: 2px; flex-shrink: 0; padding: 5px 8px 5px 12px; border-bottom: 1px solid var(--border); color: var(--muted); font-size: var(--fs-sm); }
  .terminal-label { display: flex; align-items: center; gap: 7px; margin-right: 8px; }
  .terminal-main { flex: 1; min-height: 0; display: flex; }
  .terminal-groups { flex: 1; min-width: 0; display: flex; }
  .terminal-group { flex: 1; min-width: 0; display: flex; }
  .terminal-group[hidden] { display: none; }
  .terminal-slot { flex: 1 1 0; min-width: 0; display: flex; flex-direction: column; box-shadow: inset 0 2px 0 transparent; }
  .terminal-slot.focused { box-shadow: inset 0 2px 0 color-mix(in srgb, var(--accent) 70%, transparent); }
  .split-divider { flex: 0 0 5px; border: 0; padding: 0; margin: 0 -2px; background: transparent; cursor: ew-resize; touch-action: none; z-index: 1; position: relative; }
  .split-divider::before { content: ""; position: absolute; inset: 0 2px; background: var(--border); }
  .split-divider:hover::before, .split-divider:active::before, .split-divider:focus-visible::before { inset: 0 1px; background: var(--accent); }
  .split-divider:focus-visible { outline: none; }
  .terminal-tabs { flex: 0 0 172px; min-width: 0; overflow-y: auto; border-left: 1px solid var(--border); padding: 4px 0; background: var(--panel); }
  .terminal-tab { position: relative; display: flex; align-items: center; color: var(--muted); }
  .terminal-tab:hover { background: var(--panel-hover); color: var(--text); }
  .terminal-tab.selected { background: var(--panel-active); color: var(--text); }
  .terminal-tab.selected::before { content: ""; position: absolute; left: 0; top: 0; bottom: 0; width: 2px; background: var(--accent); }
  .tab-hit { flex: 1; min-width: 0; display: flex; align-items: center; gap: 6px; height: 24px; padding: 0 4px 0 12px; border: 0; background: transparent; color: inherit; font: inherit; font-size: var(--fs-sm); text-align: left; cursor: pointer; }
  .tab-hit:focus-visible { outline: 1px solid var(--accent); outline-offset: -1px; }
  .tree { color: var(--faint); font-family: var(--mono); width: 10px; flex-shrink: 0; }
  .tab-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .tab-close { display: grid; place-items: center; width: 20px; height: 20px; margin-right: 4px; border: 0; border-radius: 4px; background: transparent; color: var(--muted); cursor: pointer; opacity: 0; }
  .terminal-tab:hover .tab-close, .terminal-tab.selected .tab-close, .tab-close:focus-visible { opacity: 1; }
  .tab-close:hover { background: var(--panel-hover); color: var(--text); }
  @keyframes reveal { from { opacity: 0; transform: translateY(10px); } to { opacity: 1; transform: translateY(0); } }
  .spacer { flex: 1; }
  @media (prefers-reduced-motion: reduce) { .terminal-panel { animation: none; } .resize-handle { transition: none; } }
  @media (max-width: 760px) { .terminal-tabs { flex-basis: 120px; } }
</style>
