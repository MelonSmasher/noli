<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { Terminal, type ITheme } from "@xterm/xterm";
  import { FitAddon } from "@xterm/addon-fit";
  import "@xterm/xterm/css/xterm.css";
  import { EchoPredictor, TerminalSession, type TerminalHost } from "@melonsmasher/noli-presentation/terminal";
  import { PredictionOverlay, shellMarks, xtermScreen } from "@melonsmasher/noli-presentation/xterm";
  import { clientCall } from "$lib/api";
  import { streamRouter } from "$lib/stream-router";
  import { terminalAppearance } from "$lib/terminal-appearance.svelte";
  import { store } from "$lib/store.svelte";
  import { insertContext } from "$lib/context-actions";

  /** The desktop transport: Tauri IPC calls and the shared stream router. */
  const terminalHost: TerminalHost = {
    call: clientCall, open: streamRouter.open, close: streamRouter.close,
    setTimeout: (run, ms) => setTimeout(run, ms),
    clearTimeout: (handle) => clearTimeout(handle as number),
    now: () => performance.now(),
  };

  /** One shell in the terminal panel: its own server terminal, xterm and predictive echo. */
  let { machineId, threadId, theme, visible, active, restart, onTitle, onExit, onFocus, oninsert }: {
    machineId: string; threadId: string; theme: ITheme;
    /** Laid out on screen: its tab is selected and the panel is open. */
    visible: boolean;
    /** The focused pane of the selected tab. */
    active: boolean;
    /** Bumped to restart this shell. */
    restart: number;
    onTitle: (title: string) => void; onExit: () => void; onFocus: () => void; oninsert: () => void;
  } = $props();
  let host: HTMLDivElement;
  let terminal: Terminal | undefined;
  let fit: FitAddon | undefined;
  let error = $state("");
  let reconnecting = $state(false);
  let warning = $state("");
  /** The live session's predictor and its repaint, which also reschedules or cancels the timing tick. */
  let prediction: { echo: EchoPredictor; paint: () => void } | undefined;
  let currentSession: TerminalSession | undefined;
  let menu: HTMLDivElement;
  let selectionContext = $state<{ text: string; terminalId: string; scopeKey: string; session: TerminalSession } | null>(null);
  let menuPosition = $state({ x: 0, y: 0 });
  let captureError = $state("");
  let capturing = $state(false);

  $effect(() => { if (terminal) terminal.options.theme = theme; });
  $effect(() => {
    if (!visible) return;
    const focus = active;
    const frame = requestAnimationFrame(() => { fit?.fit(); if (focus) terminal?.focus(); });
    return () => cancelAnimationFrame(frame);
  });
  $effect(() => {
    const fontFamily = terminalAppearance.fontFamily;
    let cancelled = false;
    // Refit after loading: xterm's initial fallback metrics may differ from the web font.
    void document.fonts.load(`13px ${fontFamily}`).then(() => {
      if (cancelled || !terminal) return;
      terminal.options.fontFamily = fontFamily;
      if (host.clientWidth && host.clientHeight) fit?.fit();
      terminal.refresh(0, terminal.rows - 1);
    });
    return () => { cancelled = true; };
  });
  $effect(() => {
    const mode = terminalAppearance.prediction;
    if (!prediction) return;
    prediction.echo.setMode(mode);
    prediction.paint();
  });

  onMount(() => {
    // Predictive echo draws decorations, a proposed API; nothing speculative is written to the buffer.
    terminal = new Terminal({ cursorBlink: true, fontSize: 13, fontFamily: terminalAppearance.fontFamily, scrollback: 5000, allowProposedApi: true, theme: untrack(() => theme) });
    fit = new FitAddon();
    terminal.loadAddon(fit);
    terminal.open(host);
    const title = terminal.onTitleChange((value) => onTitle(value));
    const context = (event: MouseEvent) => {
      const text = terminal?.getSelection();
      const session = currentSession;
      if (!text || !session?.terminalId || capturing) return;
      event.preventDefault(); event.stopPropagation();
      selectionContext = { text, terminalId: session.terminalId, scopeKey: store.composerKey, session };
      menuPosition = { x: event.clientX, y: event.clientY };
      void tick().then(() => {
        menu.showPopover();
        const bounds = menu.getBoundingClientRect();
        menuPosition = { x: Math.max(8, Math.min(event.clientX, innerWidth - bounds.width - 8)), y: Math.max(8, Math.min(event.clientY, innerHeight - bounds.height - 8)) };
        menu.querySelector<HTMLButtonElement>('button')?.focus();
      });
    };
    const outside = (event: PointerEvent) => { if (menu && !menu.contains(event.target as Node)) closeMenu(false); };
    host.addEventListener('contextmenu', context, true);
    document.addEventListener('pointerdown', outside);
    const focus = () => onFocus();
    host.addEventListener("focusin", focus);
    // Hidden tabs have no size; only refit while laid out.
    const resize = new ResizeObserver(() => { if (host.clientWidth && host.clientHeight) fit?.fit(); });
    resize.observe(host);
    if (host.clientWidth && host.clientHeight) fit.fit();
    return () => { title.dispose(); host.removeEventListener('contextmenu', context, true); document.removeEventListener('pointerdown', outside); host.removeEventListener("focusin", focus); resize.disconnect(); terminal?.dispose(); terminal = undefined; fit = undefined; };
  });
  $effect(() => {
    restart;
    closeMenu(false);
    error = "";
    reconnecting = false;
    warning = "";
    terminal?.reset();
    const term = terminal;
    const screen = term ? xtermScreen(term) : undefined;
    const overlay = term ? new PredictionOverlay(term) : undefined;
    const echo = new EchoPredictor(untrack(() => terminalAppearance.prediction), () => performance.now());
    let tick: ReturnType<typeof setTimeout> | undefined;
    let legacy = false;
    const paint = () => {
      clearTimeout(tick);
      if (!screen || !overlay || legacy) return;
      overlay.render(echo.overlay(screen));
      const next = echo.nextTick();
      if (next !== null) tick = setTimeout(() => { echo.tick(screen); paint(); }, next);
    };
    const current = { echo, paint };
    prediction = current;
    const session = new TerminalSession(machineId, threadId, term?.cols ?? 80, term?.rows ?? 24,
      (data) => new Promise<void>((resolve) => {
        if (!term) { resolve(); return; }
        term.write(data, () => {
          if (screen && !legacy) { echo.outputParsed(screen); paint(); }
          resolve();
        });
      }),
      (state) => {
        error = state.error; warning = state.warning; reconnecting = state.reconnecting;
        if (state.exited) { echo.reset(); paint(); onExit(); }
      },
      terminalHost,
      {
        // The replayed output carries its own marks.
        reset: () => { term?.reset(); screen?.reset(); echo.inputEnded(); echo.reset(); paint(); },
        inputQueued: (text, end) => {
          if (!screen || legacy) return;
          // Binary input (a mouse report) may be bound to anything: it ends the line editor's turn.
          if (text === null) echo.inputEnded();
          else echo.typed(text, end, screen);
          paint();
        },
        outputFence: (bytes, discipline, data) => echo.outputFence(bytes, discipline, data),
        inputState: (state) => { if (screen && !legacy) { echo.inputState(state, screen); paint(); } },
        rtt: (ms) => echo.writeRtt(ms),
        legacy: () => { legacy = true; echo.reset(); overlay?.clear(); clearTimeout(tick); },
      },
      untrack(() => terminalAppearance.shellIntegration));
    // Raw-mode prompts are predicted only between the shell's own marks.
    const marks = term ? shellMarks(term, () => session.shellMark, (kind) => {
      if (!screen || legacy) return;
      if (kind === "input") echo.inputStarted(screen);
      else echo.inputEnded();
      paint();
    }) : undefined;
    currentSession = session;
    const encoder = new TextEncoder();
    term?.attachCustomKeyEventHandler((event) => {
      if (event.type === "keydown" && event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "c") {
        event.preventDefault();
        echo.inputEnded(); echo.reset(); paint();
        void session.interrupt();
        return false;
      }
      return true;
    });
    const input = term?.onData((data) => session.input(encoder.encode(data), data));
    const binary = term?.onBinary((data) => session.input(Uint8Array.from(data, (byte) => byte.charCodeAt(0) & 0xff)));
    const resize = term?.onResize(({ cols, rows }) => { echo.reset(); paint(); session.resize(cols, rows); });
    void session.start();
    return () => {
      input?.dispose(); binary?.dispose(); resize?.dispose(); marks?.dispose(); screen?.dispose(); session.dispose();
      clearTimeout(tick); overlay?.clear();
      if (prediction === current) prediction = undefined;
      if (currentSession === session) currentSession = undefined;
    };
  });

  function closeMenu(focus = true) {
    menu?.hidePopover();
    selectionContext = null;
    if (focus) terminal?.focus();
  }
  function menuKeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); closeMenu(); }
    else if (['ArrowUp', 'ArrowDown', 'Home', 'End'].includes(event.key)) { event.preventDefault(); menu.querySelector<HTMLButtonElement>('button')?.focus(); }
  }
  async function captureSelection() {
    const selected = selectionContext;
    if (!selected || capturing) return;
    const { text, terminalId, scopeKey: originScopeKey } = selected;
    closeMenu();
    if (selected.session !== currentSession || terminalId !== currentSession?.terminalId || originScopeKey !== store.composerKey) { captureError = "The terminal or conversation changed. Select the output again."; return; }
    capturing = true; captureError = "";
    try {
      await insertContext({ version: 1, kind: "terminal", label: "Terminal output", mode: "captured", capturedAt: Date.now(),
        source: { machineId, threadId, itemId: terminalId }, text: `Terminal: ${terminalId}\nMachine: ${machineId}\nThread: ${threadId}\n\n${text}` }, originScopeKey);
      if (originScopeKey === store.composerKey && selected.session === currentSession) oninsert();
    } catch (cause) { captureError = cause instanceof Error ? cause.message : String(cause); }
    finally { capturing = false; }
  }
</script>

<div class="terminal-pane" class:active>
  {#if reconnecting}<div class="terminal-status" role="status">Reconnecting…</div>{/if}
  {#if error}<div class="terminal-error" role="alert">{error}</div>{/if}
  {#if warning}<div class="terminal-warning" role="status">{warning}</div>{/if}
  {#if captureError}<div class="terminal-error" role="alert">{captureError}</div>{/if}
  <div bind:this={menu} class="terminal-menu menu-surface" popover="manual" role="menu" tabindex="-1" aria-label="Terminal selection actions" style:left={`${menuPosition.x}px`} style:top={`${menuPosition.y}px`} onkeydown={menuKeydown}>
    <button class="menu-option" role="menuitem" type="button" disabled={capturing || !selectionContext} onclick={captureSelection}>Attach selected output to message</button>
  </div>
  <div class="terminal-body"><div class="terminal-host" bind:this={host}></div></div>
</div>

<style>
  .terminal-pane { position: relative; display: flex; flex-direction: column; height: 100%; min-width: 0; min-height: 0; }
  .terminal-body { flex: 1; min-height: 0; min-width: 0; padding: 6px 10px; overflow: hidden; }
  .terminal-host { height: 100%; width: 100%; overflow: hidden; }
  .terminal-status { color: var(--muted); padding: 4px 10px; font-size: var(--fs-xs); }
  .terminal-error { color: var(--bad); padding: 6px 10px; font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .terminal-warning { color: var(--warn); padding: 6px 10px; font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .terminal-menu { position: fixed; margin: 0; padding: 4px; border: 1px solid var(--border); border-radius: 8px; }
</style>
