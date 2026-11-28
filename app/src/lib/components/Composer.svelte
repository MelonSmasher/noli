<script module lang="ts">
  // Session-scoped: navigating away consumes the notice even before its timeout.
  const shownAutoDecisions = new Set<string>();
</script>

<script lang="ts">
  import { onMount, tick } from "svelte";
  import { dictation } from "$lib/dictation.svelte";
  import { escapeLayerOpen } from "$lib/escape-layers";
  import { composerPreferences } from "$lib/composer-preferences.svelte";
  import { resolveDelivery, queueMoveTarget, endQueueEdit, queuePreview, QUEUE_PAGE_ROWS, type ComposerDelivery, type QueueDraft } from "$lib/composer-queue";
  import { slide } from "svelte/transition";
  import type { CommandOption, QueuedMessage } from "@melonsmasher/noli-contracts";
  import { imageUrl, slashCommands, composerTrigger, fileReferenceSource, referenceSearchScore, contextDisplayText, type ContextReference } from "@melonsmasher/noli-presentation/composer";
  import { attachDraftFiles } from "$lib/draft-attachments";
  import { clipboardImageFiles, readNativeClipboardImage } from "$lib/clipboard-images";
  import { store } from "$lib/store.svelte";
  import SessionControls from "./SessionControls.svelte";
  import Icon from "./Icon.svelte";
  import { editors } from "$lib/editors.svelte";
  import { editorSlashCommands } from "$lib/editors";
  import InputDock, { takesComposerText } from "./InputDock.svelte";
  import SettlingBanner from "./SettlingBanner.svelte";
  import TodoDock from "./TodoDock.svelte";
  import ThreadOpenDock from "./ThreadOpenDock.svelte";
  import ComposerInput from "./ComposerInput.svelte";
  import { captureThreadReference, threadCandidates, type ThreadCandidate } from "$lib/thread-picker";
  import { clientCall, UiError } from "$lib/api";
  import ContextPicker from "./ContextPicker.svelte";
  import { CONTEXT_FILE_EVENT } from "$lib/context-navigation";
  import type { ComposerDraft } from "$lib/composer-drafts";
  import type { ImageAttachment } from "@melonsmasher/noli-contracts";
  import { reconcileContextImages, removeContextImage, validateContextImages } from "$lib/context-attachments";
  import { dockRevealBlocker, dockShows, provideInputDockReveal, type DockReveal, type DockTarget } from "$lib/input-dock";
  const retainedImages = new WeakMap<ComposerDraft, ImageAttachment[]>();
  function retainImages(target: ComposerDraft) {
    const inventory = retainedImages.get(target) ?? [];
    for (const image of target.images) if (!inventory.includes(image)) inventory.push(image);
    retainedImages.set(target, inventory);
    return inventory;
  }
  $effect(() => { draft.images; retainImages(draft); });
  let contextPicker = $state<ContextPicker | null>(null);
  onMount(() => {
    if (child) return;
    const openFile = (event: Event) => contextPicker?.openContextFile((event as CustomEvent<ContextReference>).detail);
    window.addEventListener(CONTEXT_FILE_EVENT, openFile);
    return () => window.removeEventListener(CONTEXT_FILE_EVENT, openFile);
  });
  import { flattenTodos } from "@melonsmasher/noli-presentation/timeline";
  import type { Snippet } from "svelte";
  import type { ChildComposer } from "$lib/child-conversation";
  let { child = null, sessionDock, onSend }: { child?: ChildComposer | null; sessionDock?: Snippet; onSend?: () => void } = $props();

  const resetKey = $derived(store.composerKey);
  const autoDecision = $derived(!child && store.open && !store.open.view ? store.openSummary?.presentation?.auto_model ?? null : null);
  const autoDecisionKey = $derived(autoDecision ? `${resetKey}:${autoDecision.selected_ms}` : null);
  let visibleAutoDecisionKey = $state<string | null>(null);
  const showAutoDecision = $derived(autoDecisionKey !== null && visibleAutoDecisionKey === autoDecisionKey);
  $effect(() => {
    const key = autoDecisionKey;
    visibleAutoDecisionKey = null;
    if (!key || shownAutoDecisions.has(key)) return;
    shownAutoDecisions.add(key);
    visibleAutoDecisionKey = key;
    const timer = window.setTimeout(() => {
      visibleAutoDecisionKey = null;
    }, 4000);
    return () => window.clearTimeout(timer);
  });
  function decisionLabel(value: string): string {
    const label = value.replace(/[_-]/g, " ");
    return label.charAt(0).toUpperCase() + label.slice(1);
  }
  const draft = $derived(store.composerDraft(resetKey));
  const text = $derived(child ? child.text : draft.text);
  let sending = $state(false);
  let textarea = $state<ReturnType<typeof ComposerInput> | null>(null);
  let composerElement: HTMLDivElement;
  let workspaceElement = $state<Element | null>(null);
  let slashIndex = $state(0);
  let cursor = $state(0);
  let dismissedTrigger = $state("");
  let filePaths = $state<string[]>([]);
  let fileLoading = $state(false);
  let fileError = $state("");
  let fileTruncated = $state(false);
  let threadLoading = $state(false);
  let threadError = $state("");
  let threadRequest = 0;
  onMount(() => () => { threadRequest++; });
  const images = $derived(draft.images);
  const attachmentError = $derived(draft.attachmentError);
  let dismissedError = $state<{ draft: typeof draft; message: string } | null>(null);
  const storageError = $derived(draft.error && !(dismissedError?.draft === draft && dismissedError.message === draft.error) ? draft.error : null);
  $effect(() => {
    if (dismissedError && (dismissedError.draft !== draft || dismissedError.message !== draft.error)) dismissedError = null;
  });
  let imageInput = $state<HTMLInputElement>();
  const reading = $derived(draft.reading > 0);
  let draggingImages = $state(false);
  let speechPhase = $state<"idle" | "starting" | "recording" | "transcribing">("idle");
  let speechError = $state("");
  let speechId = "";
  let speechHeld: "hotkey" | "button" | "pointer" | null = null;
  let speechPointer: number | null = null;
  let speechStopRequested = false;
  let speechMaySend = false;
  let speechOrigin: { draft: typeof draft; key: string; start: number; end: number; base: string; version: number; edited: boolean; inserted: boolean; imagesVersion: number; inputId: string | null; delivery: ComposerDelivery; autoSend: boolean } | null = null;
  const speechReady = $derived(!!dictation.status?.enabled && !!dictation.status?.active_model && !child && !store.closing);
  const speechLabel = $derived(speechPhase === "recording" ? (dictation.preferences.mode === "push" ? "Release to finish dictation" : "Stop dictation") : speechPhase === "starting" ? "Starting microphone…" : speechPhase === "transcribing" ? "Transcribing…" : !dictation.status?.enabled ? "Enable dictation in Settings" : !speechReady ? "Speech model is not ready" : `${dictation.preferences.mode === "push" ? "Hold to dictate" : "Start dictation"} · ${dictation.shortcutLabel}`);

  async function startSpeech(held: typeof speechHeld = null) {
    if (!speechReady || speechPhase !== "idle" || !textarea || draft.loading || sending) return;
    const id = crypto.randomUUID();
    speechId = id;
    speechHeld = held;
    speechStopRequested = false;
    speechMaySend = false;
    speechError = "";
    speechOrigin = { draft, key: resetKey, start: textarea.selectionStart(), end: textarea.selectionEnd(), base: draft.text, version: draft.textVersion, edited: false, inserted: false, imagesVersion: draft.imagesVersion, inputId: input?.request_id ?? null, delivery: effectiveDelivery, autoSend: dictation.preferences.autoSend };
    speechPhase = "starting";
    window.dispatchEvent(new CustomEvent("noli:dictation-recording", { detail: true }));
    try {
      await dictation.start(id);
      if (speechId !== id) return;
      speechPhase = "recording";
      if (speechStopRequested) void stopSpeech(speechMaySend);
    } catch (error) {
      if (speechId !== id) return;
      speechError = String(error);
      speechPhase = "idle";
      speechOrigin = null;
      window.dispatchEvent(new CustomEvent("noli:dictation-recording", { detail: false }));
    }
  }

  function applySpeech(text: string, final = false): boolean {
    const origin = speechOrigin;
    if (!origin || store.closing) return false;
    if (origin.draft.textVersion !== origin.version) origin.edited = true;
    // Once the user edits a provisional transcript, it is their text. Do not
    // overwrite it or append another copy of the full final transcript.
    if (origin.edited && origin.inserted) return false;
    if (origin.edited && !final) return false;
    const insertion = text.trim();
    if (!insertion && !origin.inserted) return false;
    const current = origin.edited ? origin.draft.text : origin.base;
    const start = origin.edited ? current.length : origin.start;
    const end = origin.edited ? current.length : origin.end;
    const prefix = current.slice(0, start);
    const suffix = current.slice(end);
    const added = insertion ? (prefix && !/\s$/.test(prefix) ? " " : "") + insertion + (suffix && !/^\s|^[.,!?;:]/.test(suffix) ? " " : "") : "";
    store.setComposerText(origin.draft, insertion ? prefix + added + suffix : origin.base);
    origin.version = origin.draft.textVersion;
    origin.inserted = !!insertion;
    if (draft === origin.draft && resetKey === origin.key && textarea) {
      // Reflect the caret only when it still follows dictation. Do not steal
      // focus from controls while recognition is running.
      if (final) textarea.focus();
      if (textarea.focused()) {
        const version = origin.version;
        void tick().then(() => {
          if (draft === origin.draft && origin.draft.textVersion === version && textarea?.focused()) {
            textarea?.setSelectionRange(start + added.length, start + added.length);
          }
        });
      }
    }
    return !origin.edited;
  }

  async function stopSpeech(explicit = true) {
    speechHeld = null;
    speechPointer = null;
    speechMaySend = explicit && (speechPhase === "starting" ? (!speechStopRequested || speechMaySend) : true);
    if (speechPhase === "starting") { speechStopRequested = true; return; }
    if (speechPhase !== "recording") return;
    const id = speechId;
    const origin = speechOrigin;
    const allowSend = speechMaySend;
    speechPhase = "transcribing";
    window.dispatchEvent(new CustomEvent("noli:dictation-recording", { detail: false }));
    try {
      const result = await dictation.stop(id);
      if (speechId !== id || !origin || store.closing) return;
      const unchanged = applySpeech(result.text, true);
      if (!result.text.trim()) return;
      if (allowSend && speechMaySend && origin.autoSend && dictation.preferences.autoSend && unchanged && origin.draft.imagesVersion === origin.imagesVersion && draft === origin.draft && resetKey === origin.key && (input?.request_id ?? null) === origin.inputId && effectiveDelivery === origin.delivery && document.hasFocus() && !composerElement.closest("[hidden]")) {
        const insertedVersion = origin.draft.textVersion;
        const eligible = () => speechId === id && speechMaySend && dictation.preferences.autoSend && dictation.status?.enabled === true && draft === origin.draft && resetKey === origin.key && origin.draft.textVersion === insertedVersion && origin.draft.imagesVersion === origin.imagesVersion && (input?.request_id ?? null) === origin.inputId && effectiveDelivery === origin.delivery && document.hasFocus() && !composerElement.closest("[hidden]") && store.view === "inbox" && !store.openReadOnly;
        speechPhase = "idle";
        if (answering && store.can("answer_input")) await submitAnswer(eligible);
        else if (!input && !editing && (!running || effectiveDelivery !== "steer" || canSteer)) await send(eligible);
      }
    } catch (error) {
      if (speechId === id) speechError = String(error);
    } finally {
      if (speechId === id) { speechPhase = "idle"; speechOrigin = null; }
    }
  }

  function cancelSpeech(keepText = false) {
    if (speechPhase === "idle" && !speechOrigin) return;
    const id = speechId;
    const origin = speechOrigin;
    if (!keepText && origin?.inserted && !origin.edited && origin.draft.textVersion === origin.version) {
      store.setComposerText(origin.draft, origin.base);
    }
    speechId = "";
    speechHeld = null;
    speechPointer = null;
    speechMaySend = false;
    speechPhase = "idle";
    speechOrigin = null;
    window.dispatchEvent(new CustomEvent("noli:dictation-recording", { detail: false }));
    void dictation.cancel(id).catch(error => { speechError = String(error); });
  }

  function toggleSpeech() {
    if (speechPhase === "recording" || speechPhase === "starting") void stopSpeech();
    else if (speechPhase === "idle") void startSpeech();
  }

  function speechPointerDown(event: PointerEvent) {
    if (dictation.preferences.mode !== "push" || event.button !== 0 || speechPhase !== "idle") return;
    event.preventDefault();
    event.currentTarget instanceof HTMLElement && event.currentTarget.setPointerCapture(event.pointerId);
    speechPointer = event.pointerId;
    void startSpeech("pointer");
  }

  function speechPointerUp(event: PointerEvent, explicit = true) {
    if (speechHeld !== "pointer" || speechPointer !== event.pointerId) return;
    event.preventDefault();
    void stopSpeech(explicit);
  }

  function speechButtonKey(event: KeyboardEvent, pressed: boolean) {
    if (dictation.preferences.mode !== "push" || !["Space", "Enter"].includes(event.code)) return;
    event.preventDefault();
    if (pressed && !event.repeat) void startSpeech("button");
    else if (!pressed && speechHeld === "button") void stopSpeech();
  }

  onMount(() => {
    if (child) return;
    void dictation.init();
    const unsubscribe = dictation.onTranscript((id, text, error) => {
      if (id !== speechId || (speechPhase !== "starting" && speechPhase !== "recording")) return;
      if (error) speechError = `Live transcription failed: ${error}. Stop recording to retry final transcription.`;
      else applySpeech(text);
    });
    const visible = () => !composerElement.closest("[hidden]") && composerElement.getClientRects().length > 0;
    const down = (event: KeyboardEvent) => {
      if (!visible() || event.isComposing) return;
      // An open overlay (escape-layers) or an earlier handler owns this Escape; dictation keeps going.
      if (event.key === "Escape" && (event.defaultPrevented || escapeLayerOpen())) return;
      if (event.key === "Escape" && (speechPhase !== "idle" || speechOrigin)) { event.preventDefault(); event.stopImmediatePropagation(); cancelSpeech(); return; }
      if (!dictation.matchesHotkey(event) || !speechReady || event.target instanceof HTMLInputElement || event.target instanceof HTMLSelectElement) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      if (event.repeat) return;
      if (dictation.preferences.mode === "push") { if (!speechHeld) void startSpeech("hotkey"); }
      else toggleSpeech();
    };
    const up = (event: KeyboardEvent) => {
      if (speechHeld === "hotkey" && dictation.releaseHotkey(event)) { event.preventDefault(); void stopSpeech(); }
    };
    const blur = () => { speechMaySend = false; if (speechPhase === "recording" || speechPhase === "starting") void stopSpeech(false); };
    window.addEventListener("keydown", down, true);
    window.addEventListener("keyup", up, true);
    window.addEventListener("blur", blur);
    return () => {
      unsubscribe();
      window.removeEventListener("keydown", down, true);
      window.removeEventListener("keyup", up, true);
      window.removeEventListener("blur", blur);
      cancelSpeech();
    };
  });

  $effect(() => { if (speechPhase !== "idle" && (!dictation.status?.enabled || store.closing)) cancelSpeech(); });
  $effect(() => { if (speechOrigin && resetKey !== speechOrigin.key) { speechMaySend = false; if (speechPhase === "starting" || speechPhase === "recording") void stopSpeech(false); } });
  $effect(() => { if (speechOrigin && (store.view !== "inbox" || store.openReadOnly || !dictation.status?.enabled || store.closing)) { speechMaySend = false; if (speechPhase === "starting" || speechPhase === "recording") void stopSpeech(false); } });

  const live = $derived(child ? null : store.live);
  const running = $derived(child ? child.running : store.openRunning);
  const todos = $derived(flattenTodos(!child && !store.open?.view && !store.openReadOnly ? live?.session?.todo_phases ?? [] : []));
  async function dismissTasks(bindingId: string, tasks: { phase: string; text: string }[]) {
    const open = store.open;
    if (!open) return;
    await store.dismissTasks(open.machineId, open.id, bindingId, tasks);
  }
  const ompMissing = $derived(!!store.composerMachineId && !!store.servers[store.composerMachineId]?.info?.agents.some((agent) => agent.id === "omp" && agent.state === "not_installed"));
  /** The open thread's machine is offline: its cached transcript is shown; drafting works, sending does not. */
  const offline = $derived(!child && store.openOffline);
  const canInterrupt = $derived(!child && store.can("interrupt"));
  const canSteer = $derived(child ? !child.blocked : store.can("steer"));
  const canFollowUp = $derived(child ? !child.followUpReason : store.can("follow_up"));
  let editing = $state<{ id: string; revision: number | null; key: string; draft: ComposerDraft; stash: QueueDraft } | null>(null);
  let modifierHeld = $state(false);
  const mac = /Mac|iPhone|iPad/.test(navigator.platform);
  onMount(() => {
    const modifier = (event: KeyboardEvent) => { modifierHeld = mac ? event.metaKey : event.ctrlKey; };
    const blur = () => { modifierHeld = false; };
    window.addEventListener("keydown", modifier, true);
    window.addEventListener("keyup", modifier, true);
    window.addEventListener("blur", blur);
    return () => { window.removeEventListener("keydown", modifier, true); window.removeEventListener("keyup", modifier, true); window.removeEventListener("blur", blur); };
  });
  const effectiveDelivery = $derived(resolveDelivery(running, composerPreferences.followUpBehavior, modifierHeld, canSteer));
  const serverQueue = $derived(child ? { revision: 0, items: [], held: null } : store.queued);
  const queueCount = $derived(serverQueue.items.length);
  const queueListId = $props.id();
  let queueExpanded = $state(true);
  // Only a prefix of the queue is mounted; paging grows it one explicit action at a time.
  let queueLimit = $state(QUEUE_PAGE_ROWS);
  $effect(() => { resetKey; queueExpanded = true; queueLimit = QUEUE_PAGE_ROWS; });
  const visibleQueue = $derived(serverQueue.items.slice(0, queueLimit));
  const hiddenQueue = $derived(queueCount - visibleQueue.length);
  const nextHiddenId = $derived(serverQueue.items[visibleQueue.length]?.id ?? null);
  const queueAvailable = $derived(!child && !!store.open && !store.open.view && !store.openReadOnly && !offline && !store.closing);
  const showResume = $derived(!child && !editing && !running && !!serverQueue.held && !text.trim() && images.length === 0);
  const showStop = $derived(!child && !editing && running && !sending && !text.trim() && images.length === 0);
  const sendLabel = $derived(
    child ? child.busy ? "Sending…" : child.parked ? "Run turn · revive child" : child.delivery === "follow_up" ? "Queue follow-up for child" : "Steer child"
    : sending ? "Sending…" : editing ? "Save queued message" : showResume ? "Resume queue" : !running ? "Send message" : effectiveDelivery === "steer" ? "Steer the running turn" : "Queue for after this turn",
  );

  // --- Docked prompt: dock-reveal.test.ts runs this region; keep it contiguous. ---
  // A waiting agent question docks onto the composer; its text is the answer. A
  // read-only timeline row may ask to see one queued forge approval: it is pinned
  // ahead of older prompts until it is answered or the thread changes.
  let pinned = $state<{ key: string; requestId: string } | null>(null);
  const input = $derived(child || editing ? null : (pinned?.key === store.composerKey ? store.liveInputFor(pinned.requestId) : null) ?? store.liveInput);
  let dock = $state<ReturnType<typeof InputDock> | null>(null);
  async function revealDock(target: DockTarget): Promise<DockReveal> {
    const blocked = dockRevealBlocker(target, { open: store.open, child: !!child, editing: !!editing, queued: store.liveInputFor(target.requestId) });
    if (blocked) return { ok: false, reason: blocked };
    const key = store.composerKey;
    pinned = { key, requestId: target.requestId };
    await tick();
    // The thread, queue or editor may have changed while the dock re-rendered.
    if (store.composerKey !== key || store.open?.machineId !== target.machineId || store.open.id !== target.threadId) return { ok: false, reason: "The thread changed before its approval could be shown." };
    if (!dock || !dockShows(input, target)) return { ok: false, reason: "This approval is no longer waiting in the message dock." };
    return dock.reveal(target);
  }
  // A pin belongs to one visit of one thread; leaving drops it.
  $effect(() => { if (pinned && pinned.key !== store.composerKey) pinned = null; });
  $effect(() => provideInputDockReveal(revealDock));
  // --- End docked prompt. ---
  const answering = $derived(!!input && takesComposerText(input));
  const canSubmitEmpty = $derived(input?.prompt.kind === "select" || input?.prompt.kind === "editor" || input?.prompt.kind === "text");
  const placeholder = $derived(
    child ? child.parked ? `Message ${child.name} to start a new turn…` : child.delivery === "follow_up" ? `Follow up with ${child.name}…` : `Steer ${child.name}…` :
    input?.prompt.kind === "select" && input.prompt.custom ? "Type your own answer, or leave blank to use the selected option"
    : input?.prompt.kind === "text" ? (input.prompt.placeholder ?? "Type your answer")
    : input?.prompt.kind === "editor" ? "Type your answer"
    : editing ? "Edit queued message…" : running ? effectiveDelivery === "steer" ? "Steer the running turn…" : "Queue for after this turn…" : "Ask for changes, explore an idea, or attach images…",
  );
  let seededRequest = "";
  $effect(() => {
    // Editor prompts may carry a draft; offer it once, without clobbering typed text.
    if (input?.prompt.kind !== "editor" || seededRequest === input.request_id) return;
    seededRequest = input.request_id;
    if (input.prompt.prefill && !draft.text) store.setComposerText(draft, input.prompt.prefill);
  });

  async function submitAnswer(eligible?: () => boolean) {
    if (!input || !dock || sending || (eligible && !eligible())) return;
    if (!eligible) cancelSpeech(true);
    const kind = input.prompt.kind;
    const value = text.trim();
    const typed = !!value || kind !== "select";
    const submittedDraft = draft;
    const textVersion = draft.textVersion;
    sending = true;
    const ok = typed ? await dock.submitText(kind === "editor" ? text : value) : await dock.submitSelected();
    sending = false;
    if (ok && typed && submittedDraft.textVersion === textVersion) store.setComposerText(submittedDraft, "");
    textarea?.focus();
  }

  let draggingQueue = $state<string | null>(null);
  let queueDropBefore = $state<string | null | undefined>(undefined);

  function endEdit(reason: "save" | "cancel" | "gone") {
    const edit = editing;
    if (!edit) return;
    const restored = endQueueEdit(edit.stash, { text: edit.draft.text, images: [...edit.draft.images] }, reason);
    editing = null;
    store.setComposerText(edit.draft, restored.text);
    store.setComposerImages(edit.draft, restored.images);
  }

  async function editQueued(message: QueuedMessage) {
    if (!queueAvailable || sending || reading || draft.loading) return;
    cancelSpeech(true);
    if (editing) endEdit("cancel");
    editing = { id: message.id, revision: store.queuedPending(message.id) ? null : serverQueue.revision, key: resetKey, draft, stash: { text: draft.text, images: [...draft.images] } };
    queueExpanded = true;
    store.setComposerText(draft, message.context_source ?? contextDisplayText(message.text));
    store.setComposerImages(draft, [...(message.images ?? [])]);
    await tick(); textarea?.focus(); textarea?.setSelectionRange(0, 0);
  }

  $effect(() => {
    const edit = editing;
    if (!edit) return;
    if (edit.key !== resetKey) endEdit("cancel");
    else if (!serverQueue.items.some(message => message.id === edit.id)) endEdit("gone");
  });
  onMount(() => () => { if (editing) endEdit("cancel"); });

  async function queueAction(command: "queued.remove" | "queued.move" | "queued.steer" | "queued.resume", id?: string, before?: string | null) {
    if (!queueAvailable || (command === "queued.steer" && (!running || !canSteer))) return;
    const target = draft;
    try { await store.queuedCommand(command, id, before); }
    catch (error) { target.attachmentError = error instanceof Error ? error.message : String(error); }
  }

  function moveQueued(id: string, destination: number) {
    const before = queueMoveTarget(serverQueue.items.map(message => message.id), id, destination);
    if (before === undefined) return;
    // A row moved down past the page stays mounted so its handle keeps focus.
    if (destination >= queueLimit) queueLimit = destination + 1;
    void queueAction("queued.move", id, before);
  }

  async function showMoreQueued(event: MouseEvent) {
    const first = nextHiddenId, focused = event.currentTarget === document.activeElement;
    queueLimit = visibleQueue.length + QUEUE_PAGE_ROWS;
    if (!focused || first === null || queueLimit < queueCount) return;
    // The control unmounts with the last page, so keyboard focus moves to the first revealed row.
    await tick();
    composerElement.querySelector<HTMLElement>(`[data-queued-id="${CSS.escape(first)}"] .q-grip`)?.focus();
  }

  function startQueueDrag(event: PointerEvent, id: string) {
    if (event.button !== 0 || !queueAvailable) return;
    event.preventDefault();
    const handle = event.currentTarget as HTMLButtonElement;
    handle.focus(); handle.setPointerCapture(event.pointerId);
    draggingQueue = id; queueDropBefore = undefined;
    const move = (pointer: PointerEvent) => {
      const rows = [...composerElement.querySelectorAll<HTMLElement>("[data-queued-id]")].filter(row => row.dataset.queuedId !== id);
      // Below the last mounted row means the end of the shown page, ahead of any unmounted rows.
      queueDropBefore = rows.find(row => pointer.clientY < row.getBoundingClientRect().top + row.getBoundingClientRect().height / 2)?.dataset.queuedId ?? nextHiddenId;
    };
    const finish = (pointer: PointerEvent) => {
      if (pointer.type === "pointerup" && queueDropBefore !== undefined) void queueAction("queued.move", id, queueDropBefore);
      draggingQueue = null; queueDropBefore = undefined;
      handle.removeEventListener("pointermove", move); handle.removeEventListener("pointerup", finish); handle.removeEventListener("pointercancel", finish); handle.removeEventListener("lostpointercapture", finish);
    };
    handle.addEventListener("pointermove", move); handle.addEventListener("pointerup", finish); handle.addEventListener("pointercancel", finish); handle.addEventListener("lostpointercapture", finish);
  }

  const trigger = $derived(!child ? composerTrigger(text, cursor) : null);
  const triggerKey = $derived(trigger ? `${resetKey}:${trigger.kind}:${trigger.start}` : "");
  const menuTrigger = $derived(triggerKey !== dismissedTrigger ? trigger : null);
  const slashActive = $derived(menuTrigger?.kind === "slash" || menuTrigger?.kind === "skill");
  const slashMatches = $derived.by((): CommandOption[] => {
    if (!slashActive || !menuTrigger) return [];
    const query = menuTrigger.query.replace(/^skill:/i, "");
    return slashCommands(store.open?.commands, editorSlashCommands(editors.available(store.open?.machineId !== "local", store.open ? store.servers[store.open.machineId]?.info?.terminal_editors : [])))
      .map(command => ({ command, score: referenceSearchScore(query, command.name.replace(/^skill:/, ""), command.description ?? "") }))
      .filter(({ command, score }) => score > 0 && (!(menuTrigger.kind === "skill" || menuTrigger.query.startsWith("skill:")) || command.source === "skill"))
      .sort((a, b) => b.score - a.score || a.command.name.localeCompare(b.command.name))
      .slice(0, 12).map(({ command }) => command);
  });
  const threadMatches = $derived(menuTrigger?.kind === "thread" ? threadCandidates(store.machines, store.servers, store.open ? { machineId: store.open.machineId, threadId: store.open.id } : null, menuTrigger.query) : []);
  const threadServersLoading = $derived(menuTrigger?.kind === "thread" && store.machines.some(({ machine, state }) => state.state === "connected" && (!store.servers[machine.id]?.synced || !store.servers[machine.id]?.infoReady) && !store.servers[machine.id]?.loadingError));
  const threadServerError = $derived(menuTrigger?.kind === "thread" ? store.machines.filter(({ state }) => state.state === "connected").map(({ machine }) => store.servers[machine.id]?.loadingError).filter(Boolean).join(" · ") : "");
  const menuCount = $derived(menuTrigger?.kind === "thread" ? threadLoading ? 0 : threadMatches.length : menuTrigger?.kind === "file" ? filePaths.length : slashMatches.length);
  $effect(() => { if (slashActive) void store.loadCommands(); });
  $effect(() => {
    menuTrigger?.query; triggerKey;
    slashIndex = 0;
  });
  $effect(() => {
    menuTrigger?.query; triggerKey; resetKey; draft.textVersion;
    threadRequest++;
    threadLoading = false;
    threadError = "";
  });
  $effect(() => {
    slashIndex;
    void tick().then(() => composerElement?.querySelector('.slash [aria-selected="true"]')?.scrollIntoView({ block: "nearest" }));
  });
  $effect(() => {
    const open = store.open;
    const query = menuTrigger?.kind === "file" ? menuTrigger.query : null;
    const key = resetKey;
    filePaths = []; fileError = ""; fileTruncated = false; fileLoading = query !== null && !!open;
    if (query === null || !open) return;
    let cancelled = false;
    const timer = setTimeout(async () => {
      try {
        const response = await clientCall(open.machineId, { command: "workspace.search_files", thread_id: open.id, query });
        if (!cancelled && key === resetKey) { filePaths = response.result.paths; fileTruncated = response.result.truncated; }
      } catch (error) { if (!cancelled) fileError = String(error); }
      finally { if (!cancelled) fileLoading = false; }
    }, 120);
    return () => { cancelled = true; clearTimeout(timer); };
  });

  // Only transient controls reset on navigation; input belongs to its draft.
  $effect(() => {
    resetKey;
    draggingImages = false;
    cursor = 0;
    dismissedTrigger = "";
  });

  $effect(() => {
    if (child) return;
    const replacement = store.open?.editorText;
    if (replacement && replacement !== draft.editorReplacement) {
      store.setComposerText(draft, replacement.text);
      draft.editorReplacement = replacement;
    }
  });
  function setText(value: string) {
    if (store.closing) return;
    if (child) { child.setText(value); return; }
    const target = draft, before = target.text, version = target.imagesVersion;
    const selected = [...target.images], available = [...retainImages(target)];
    store.setComposerText(target, value);
    const textVersion = target.textVersion;
    target.reading++;
    void reconcileContextImages(before, value, selected, available).then(result => {
      if (target.textVersion === textVersion && target.imagesVersion === version) { store.setComposerImages(target, result.images); target.attachmentError = ""; }
    }).catch(error => { if (target.textVersion === textVersion) target.attachmentError = String(error); }).finally(() => { target.reading--; });
  }
  async function removeImage(image: ImageAttachment) {
    const target = draft, before = target.text, version = target.imagesVersion;
    retainImages(target); target.reading++;
    try {
      const next = await removeContextImage(before, image);
      if (target.text === before && target.imagesVersion === version) { store.setComposerText(target, next); store.setComposerImages(target, target.images.filter(selected => selected !== image)); }
    } catch (error) { target.attachmentError = String(error); }
    finally { target.reading--; }
  }

  async function send(eligible?: () => boolean, delivery = effectiveDelivery) {
    if (child) {
      if (!child.sendReason && !child.busy) { child.send(); onSend?.(); }
      return;
    }
    if (offline || sending || store.pendingChat?.switching || reading || store.closing || (eligible && !eligible())) return;
    if (showResume) { await queueAction("queued.resume"); return; }
    const edit = editing;
    if (!eligible) cancelSpeech(true);
    const submittedDraft = draft;
    const submittedKey = resetKey;
    sending = true;
    if (!(await store.composerDraftReady(submittedDraft)) || draft !== submittedDraft || resetKey !== submittedKey || (edit && editing !== edit) || store.closing || (eligible && !eligible())) {
      sending = false;
      return;
    }
    const body = submittedDraft.text.trim();
    const submittedImages = submittedDraft.images;
    try { await validateContextImages(body, submittedImages); }
    catch (error) { submittedDraft.attachmentError = String(error); sending = false; return; }
    if (draft !== submittedDraft || resetKey !== submittedKey || (edit && editing !== edit) || store.closing || submittedDraft.text.trim() !== body || submittedDraft.images !== submittedImages) { sending = false; return; }
    if (!body && submittedImages.length === 0) { sending = false; return; }
    const editorReplacement = submittedDraft.editorReplacement;
    const textVersion = submittedDraft.textVersion;
    const imagesVersion = submittedDraft.imagesVersion;
    const pending = store.pendingChat;
    let ok = false;
    try {
      if (edit) {
        await store.editQueued(edit.id, body, submittedImages, edit.revision);
        ok = true;
      } else {
        const request = store.send(body, delivery, submittedImages);
        if (submittedDraft.textVersion !== textVersion || submittedDraft.imagesVersion !== imagesVersion) {
          sending = false;
          onSend?.();
          textarea?.focus();
        }
        ok = await request;
        if (!ok && delivery === "queue") submittedDraft.attachmentError = "The message could not be queued. Your draft has been kept.";
      }
    } catch (error) {
      submittedDraft.attachmentError = error instanceof Error ? error.message : String(error);
      if (edit && editing === edit && error instanceof UiError && error.code === "queued.gone") endEdit("gone");
    }
    if (pending && !store.pendingChat && store.open?.machineId === pending.machineId && store.open.id === pending.threadId) await tick();
    sending = false;
    if (edit) {
      if (ok && editing === edit) endEdit("save");
      if (draft === submittedDraft) textarea?.focus();
      return;
    }
    if (ok) {
      if (resetKey === submittedKey) onSend?.();
      if (submittedDraft.imagesVersion === imagesVersion) store.setComposerImages(submittedDraft, []);
      if (submittedDraft.textVersion === textVersion && submittedDraft.editorReplacement === editorReplacement) store.setComposerText(submittedDraft, "");
      if (draft === submittedDraft) textarea?.focus();
    }
  }

  function attach(files: File[]) {
    if (child) return;
    if (reading || sending || store.closing) return;
    attachDraftFiles(draft, files);
  }


  function paste(event: ClipboardEvent) {
    if (child) return;
    const files = clipboardImageFiles(event.clipboardData);
    if (files.length === 0) {
      // Keep the browser's text insertion. Linux WebKit can omit clipboard
      // images from DataTransfer even though GTK can read the same clipboard.
      if (!reading && !sending && !store.closing) attachDraftFiles(draft, readNativeClipboardImage);
      return;
    }
    event.preventDefault();
    const pastedText = event.clipboardData?.getData("text/plain");
    if (pastedText && textarea) {
      const start = textarea.selectionStart();
      const end = textarea.selectionEnd();
      store.setComposerText(draft, text.slice(0, start) + pastedText + text.slice(end));
    }
    void attach(files);
  }

  $effect(() => {
    workspaceElement?.classList.toggle("dragging-images", draggingImages);
  });

  // The composer owns attachment state; listen on its workspace so timeline,
  // changes browser and empty-space drops take the same path as the paperclip.
  onMount(() => {
    if (child) return;
    const workspace = composerElement.closest(".workspace");
    if (!workspace) return;
    workspaceElement = workspace;
    const over = (event: Event) => { if (!composerElement.closest("[hidden]")) dragOver(event as DragEvent); };
    const dropped = (event: Event) => { if (!composerElement.closest("[hidden]")) drop(event as DragEvent); };
    const leave = (event: Event) => {
      const next = (event as DragEvent).relatedTarget;
      if (!(next instanceof Node) || !workspace.contains(next)) draggingImages = false;
    };
    workspace.addEventListener("dragover", over);
    workspace.addEventListener("dragleave", leave);
    workspace.addEventListener("drop", dropped);
    return () => {
      workspace.classList.remove("dragging-images");
      workspace.removeEventListener("dragover", over);
      workspace.removeEventListener("dragleave", leave);
      workspace.removeEventListener("drop", dropped);
    };
  });

  function dragOver(event: DragEvent) {
    if (!event.dataTransfer?.types.includes("Files")) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = reading || sending || store.closing ? "none" : "copy";
    draggingImages = !reading && !sending && !store.closing;
  }

  function drop(event: DragEvent) {
    draggingImages = false;
    const files = Array.from(event.dataTransfer?.files ?? []);
    if (files.length === 0) return;
    event.preventDefault();
    void attach(files);
  }

  async function acceptReference(source: string) {
    if (!menuTrigger) return;
    const start = menuTrigger.start;
    setText(text.slice(0, start) + source + " " + text.slice(menuTrigger.end));
    const position = start + source.length + 1;
    cursor = position;
    await tick();
    textarea?.focus();
    textarea?.setSelectionRange(position, position);
  }
  function acceptSlash(command: CommandOption) { void acceptReference(`/${command.name}`); }

  async function acceptThread(candidate: ThreadCandidate) {
    if (menuTrigger?.kind !== "thread" || threadLoading || sending || draft.loading || store.closing) return;
    const target = draft, key = resetKey, base = text, version = draft.textVersion, view = store.view;
    const selectedTrigger = menuTrigger, selectedKey = triggerKey, request = ++threadRequest;
    const current = () => {
      const machine = store.machine(candidate.machineId), server = store.servers[candidate.machineId];
      const source = server?.threads[candidate.thread.id];
      return request === threadRequest && draft === target && resetKey === key && store.view === view && target.textVersion === version && text === base && !store.closing && !sending
        && menuTrigger?.kind === "thread" && triggerKey === selectedKey && menuTrigger.start === selectedTrigger.start && menuTrigger.end === selectedTrigger.end && menuTrigger.query === selectedTrigger.query
        && machine?.state.state === "connected" && machine.state.server.server_id === candidate.serverId && server?.synced === true && server.infoReady && server.info?.server_id === candidate.serverId && server.generation === candidate.generation
        && !!source && source.binding_id === candidate.thread.binding_id && source.state !== "archived" && !source.settlement.settled
        && !(store.open?.machineId === candidate.machineId && store.open.id === candidate.thread.id);
    };
    threadLoading = true; threadError = ""; target.reading++;
    try {
      const source = await captureThreadReference(candidate, async (machineId, command) => (await clientCall(machineId, command)).result, current);
      if (!current()) return;
      const position = selectedTrigger.start + source.length + 1;
      setText(base.slice(0, selectedTrigger.start) + source + " " + base.slice(selectedTrigger.end));
      cursor = position;
      const insertedVersion = target.textVersion;
      await tick();
      if (draft === target && resetKey === key && target.textVersion === insertedVersion && !store.closing) {
        textarea?.focus(); textarea?.setSelectionRange(position, position);
      }
    } catch (cause) {
      if (current()) threadError = cause instanceof Error ? cause.message : String(cause);
    } finally {
      target.reading--;
      if (request === threadRequest) threadLoading = false;
    }
  }

  function onkeydown(event: KeyboardEvent) {
    if (event.isComposing) return;
    const modifier = mac ? event.metaKey : event.ctrlKey;
    if (!child && !input && event.key === "Enter" && modifier && event.shiftKey) {
      event.preventDefault(); event.stopPropagation();
      if (!event.repeat && running && canSteer && serverQueue.items[0]) void queueAction("queued.steer", serverQueue.items[0].id);
      return;
    }
    if (!child && editing && event.key === "Escape") { event.preventDefault(); endEdit("cancel"); return; }
    if (!child && !input && event.altKey && event.key === "ArrowUp" && textarea?.selectionStart() === 0 && textarea.selectionEnd() === 0) {
      event.preventDefault(); event.stopPropagation();
      const newest = serverQueue.items.reduce<QueuedMessage | undefined>((latest, message) => !latest || message.created_ms >= latest.created_ms ? message : latest, undefined);
      if (newest) void editQueued(newest);
      return;
    }
    if (menuTrigger && event.key === "Escape") { event.preventDefault(); dismissedTrigger = triggerKey; return; }
    if (menuTrigger?.kind === "thread" && threadLoading && (event.key === "Enter" || event.key === "Tab")) { event.preventDefault(); return; }
    if (menuCount > 0) {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        slashIndex = (slashIndex + (event.key === "ArrowDown" ? 1 : -1) + menuCount) % menuCount;
        return;
      }
      if (event.key === "Tab" || (event.key === "Enter" && !event.shiftKey)) {
        event.preventDefault();
        if (menuTrigger?.kind === "file") void acceptReference(fileReferenceSource(filePaths[slashIndex]!));
        else if (menuTrigger?.kind === "thread" && threadMatches[slashIndex]) void acceptThread(threadMatches[slashIndex]!);
        else if (slashMatches[slashIndex]) acceptSlash(slashMatches[slashIndex]!);
        return;
      }
    }
    if (input && dock && !text && dock.key(event)) {
      event.preventDefault();
      return;
    }
    if (!child && event.key === "ArrowUp" && !event.altKey && !text && !input && !editing) {
      const previous = store.timeline.findLast((item) =>
        (item.body.kind === "prompt" || item.body.kind === "user_message") && !!item.body.text,
      );
      if (previous && (previous.body.kind === "prompt" || previous.body.kind === "user_message")) {
        event.preventDefault();
        store.setComposerText(draft, contextDisplayText(previous.body.text));
        return;
      }
    }
    if (event.key === "Enter" && (input?.prompt.kind === "editor" ? event.metaKey || event.ctrlKey : !event.shiftKey)) {
      event.preventDefault();
      event.stopPropagation();
      if (answering || (input?.prompt.kind === "select" && !text.trim())) void submitAnswer();
      else if (!event.repeat) {
        if (!child && !input && !editing && !event.ctrlKey && !event.metaKey && !event.altKey && !text.trim() && images.length === 0 && !reading && !draft.loading && running && canSteer && serverQueue.items[0]) {
          void queueAction("queued.steer", serverQueue.items[0].id);
        } else void send(undefined, resolveDelivery(running, composerPreferences.followUpBehavior, modifier, canSteer));
      }
    }
  }

  export function focus() {
    textarea?.focus();
  }

  export function sendFromShortcut(event?: KeyboardEvent) {
    if (!child && event?.shiftKey) {
      if (!event.repeat && running && canSteer && serverQueue.items[0]) void queueAction("queued.steer", serverQueue.items[0].id);
      return;
    }
    if (answering || (input?.prompt.kind === "select" && !text.trim())) void submitAnswer();
    else void send();
  }
</script>

<div class="composer conversation-column" bind:this={composerElement}>
  {#if child}
    {#if child.blocked}<div class="notice-dock"><span role="status">{child.blocked}</span></div>{/if}
  {:else}
  {#if offline && store.open}
    {@const machineId = store.open.machineId}
    <div transition:slide={{ duration: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : 160 }}>
      <section class="notice-dock setup-dock" aria-label="Machine offline" role="status">
        <div class="notice-row">
          <span class="offline-notice"><Icon name="cloud-off" size={14} />{store.machineLabel(machineId)} is offline. You can draft, but sending waits until it reconnects.</span>
          <button class="btn sm" type="button" onclick={() => store.reconnectMachine(machineId)}>Reconnect</button>
        </div>
      </section>
    </div>
  {:else if ompMissing && store.composerMachineId}
    <div transition:slide={{ duration: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : 160 }}>
      <section class="notice-dock setup-dock" aria-label="OMP setup" role="status">
        <div class="notice-row">
          <span>OMP is not installed on this machine. You can keep editing this draft, but agent messages cannot be sent.</span>
          <button class="btn sm" type="button" onclick={() => { if (store.composerMachineId) store.ompSetup = { machineId: store.composerMachineId }; }}>Set up OMP</button>
        </div>
      </section>
    </div>
  {/if}
  {#if !child && store.open && store.openSummary?.pending_thread_open}
    <ThreadOpenDock proposal={store.openSummary.pending_thread_open} machineId={store.open.machineId} threadId={store.open.id} />
  {/if}
  {#if store.open && !store.open.view && store.open.notices.length > 0}
    <div transition:slide={{ duration: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : 160 }}>
      <section class="notice-dock" aria-label="Agent notices">
        {#each store.open.notices as notice, index (notice)}
          <div class="notice-row" class:warning={notice.level === "warning"} class:failure={notice.level === "error"}>
            <span role={notice.level === "error" ? "alert" : "status"}>{notice.message}</span>
            <button class="btn ghost sm" type="button" aria-label={`Dismiss agent notice ${index + 1}`} onclick={() => { store.open?.notices.splice(index, 1); }}>Dismiss</button>
          </div>
        {/each}
      </section>
    </div>
  {/if}
  {#if autoDecision && showAutoDecision}
    <div transition:slide={{ duration: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : 160 }}>
      <section class="notice-dock" aria-label="Auto Inference selection" data-testid="auto-model-decision">
        <div class="notice-row">
          <span class="auto-decision-line" role="status"><strong>Auto Inference chose {autoDecision.model.split("/").at(-1)} · {decisionLabel(autoDecision.thinking)} effort.</strong> {autoDecision.reason}</span>
          <button class="btn ghost sm" type="button" aria-label="Dismiss Auto Inference selection" onclick={() => { visibleAutoDecisionKey = null; }}>Dismiss</button>
        </div>
      </section>
    </div>
  {/if}
  {#if !child}<SettlingBanner />{/if}
  {#if !child && (serverQueue.held || queueCount)}
    <div class="queue-expansion">
      <section class="queue" aria-label={`${queueCount} queued message${queueCount === 1 ? "" : "s"}`}>
        <button class="queue-toggle" type="button" aria-label={queueExpanded ? "Collapse queued messages" : "Expand queued messages"} aria-expanded={queueExpanded} aria-controls={queueExpanded ? queueListId : undefined} onpointerdown={(event) => event.preventDefault()} onclick={() => { queueExpanded = !queueExpanded; }}>
          <Icon name="list-plus" size={15} /><span class="queue-title">Queued</span>
          <span class="queue-count" aria-live="polite" aria-atomic="true">{queueCount}</span>
          <span class="queue-caret" class:expanded={queueExpanded}><Icon name="chevron" size={14} /></span>
        </button>
        {#if serverQueue.held}
          <div class="queue-held" role="status">
            <span>Queue held after {serverQueue.held === "restarted" ? "a server restart" : serverQueue.held === "stopped" ? "the agent was stopped" : "a failed turn"}.</span>
            <button class="btn ghost sm" type="button" disabled={!queueAvailable} onclick={() => queueAction("queued.resume")}><Icon name="play" />Resume</button>
          </div>
        {/if}
        {#if queueExpanded}
          <ol class="queue-list" id={queueListId}>
            {#each visibleQueue as message, index (message.id)}
              <li class="queued server-queued" class:editing={editing?.id === message.id} class:dragging={draggingQueue === message.id} class:drop-before={draggingQueue !== null && queueDropBefore === message.id} aria-current={editing?.id === message.id ? "true" : undefined} aria-busy={store.queuedPending(message.id)} data-queued-id={message.id}>
                <button class="q-remove q-grip" type="button" aria-label={`Reorder queued message ${index + 1}`} aria-keyshortcuts="ArrowUp ArrowDown" data-tooltip="Drag to reorder · Arrow Up / Down" disabled={!queueAvailable} onpointerdown={(event) => startQueueDrag(event, message.id)} onkeydown={(event) => { if (event.key === "ArrowUp" || event.key === "ArrowDown") { event.preventDefault(); moveQueued(message.id, index + (event.key === "ArrowUp" ? -1 : 1)); } }}><Icon name="grip" /></button>
                {#if message.images?.length}<div class="q-images">{#each message.images as image}<img src={imageUrl(image)} alt={image.name} loading="lazy" decoding="async" />{/each}</div>{/if}
                <div class="q-text">{queuePreview(message.context_source ?? message.text)}</div>
                {#if store.queuedPending(message.id)}<span class="q-saving" role="status">Saving…</span>{/if}
                {#if editing?.id === message.id}
                  <button class="btn ghost sm" type="button" aria-label="Cancel editing queued message" disabled={sending} onclick={() => endEdit("cancel")}>Cancel</button>
                {:else}
                  <button class="q-remove" type="button" aria-label="Edit queued message" data-tooltip="Edit in the composer" disabled={!queueAvailable || sending || reading || draft.loading} onclick={() => editQueued(message)}><Icon name="pencil" /></button>
                {/if}
                <button class="q-send-now" type="button" aria-label="Send queued message now" data-tooltip={!running ? "There is no running turn to steer" : "Send as a steer to the running turn"} disabled={!queueAvailable || !running || !canSteer} onclick={() => queueAction("queued.steer", message.id)}><svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true"><path d="M5 20v-9a4 4 0 0 1 4-4h11m-5-5 5 5-5 5" /></svg><span>Send now</span></button>
                <button class="q-remove" type="button" aria-label="Remove queued message" data-tooltip="Remove from queue" disabled={!queueAvailable} onclick={() => queueAction("queued.remove", message.id)}><Icon name="x" /></button>
              </li>
            {/each}
          </ol>
          {#if hiddenQueue > 0}
            <button class="queue-more" class:drop-before={draggingQueue !== null && queueDropBefore === nextHiddenId} type="button" aria-label={`+${hiddenQueue} more queued messages, show ${Math.min(hiddenQueue, QUEUE_PAGE_ROWS)}`} aria-controls={queueListId} onpointerdown={(event) => event.preventDefault()} onclick={showMoreQueued}>+{hiddenQueue} more</button>
          {/if}
        {/if}
      </section>
    </div>
  {/if}
  {#if todos.length && store.openSummary?.binding_id && store.open}
    {#key resetKey}
      <div transition:slide={{ duration: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : 160 }}>
        <TodoDock tasks={todos} machineId={store.open.machineId} bindingId={store.openSummary.binding_id} presentation={store.openSummary.presentation ?? { dismissed_task_lists: [] }} ondismiss={dismissTasks} {offline} />
      </div>
    {/key}
  {/if}
  {#if input}
    <InputDock bind:this={dock} body={input} waiting={Math.max(0, store.liveInputCount - 1)} onresolved={() => textarea?.focus()} />
  {/if}

  {#if storageError || attachmentError}
    <div class="error-expansion" transition:slide={{ duration: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : 160 }}>
      <section class="error-dock" aria-label="Draft errors">
        {#if storageError}
          <div class="error-row">
            <span role="alert">{storageError}</span>
            <div class="error-actions">
              <button type="button" class="btn ghost sm" disabled={draft.loading || draft.saving} onclick={() => store.retryComposerDraft(draft)}>Retry saving</button>
              <button type="button" class="btn ghost sm" onclick={() => { dismissedError = { draft, message: storageError! }; }}>Dismiss</button>
            </div>
          </div>
        {/if}
        {#if attachmentError}
          <div class="error-row">
            <span role="alert">{attachmentError}</span>
            <button type="button" class="btn ghost sm" onclick={() => { draft.attachmentError = ""; }}>Dismiss</button>
          </div>
        {/if}
      </section>
    </div>
  {/if}
  {/if}

  <div class="box" class:running class:answering class:dragging-images={draggingImages}>
    {#if slashMatches.length > 0}
      <ul class="slash menu-surface" role="listbox" aria-label={menuTrigger?.kind === "skill" ? "Skills" : "Slash commands"}>
        {#each slashMatches as c, i (c.name)}
          <li
            role="option"
            aria-selected={i === slashIndex}
            class:selected={i === slashIndex}
          >
            <button class:menu-option={c.source !== "skill"} class:skill-option={c.source === "skill"} class:selected={i === slashIndex} type="button" onmousedown={(event) => event.preventDefault()} onclick={() => acceptSlash(c)} onmouseenter={() => (slashIndex = i)}>
              <span class="slash-name" class:mono={c.source !== "skill"}>{#if c.source === "skill"}{#if menuTrigger?.kind === "slash"}<span class="skill-prefix">/skill:</span>{/if}{c.name.replace(/^skill:/, "")}{:else}/{c.name}{/if}</span>
              {#if c.hint && c.source !== "skill"}<span class="mono slash-hint">{c.hint}</span>{/if}
              {#if c.description}<span class="slash-desc">{c.description}</span>{/if}
              {#if c.source !== "skill"}<span class="slash-src">{c.source}</span>{/if}
            </button>
          </li>
        {/each}
      </ul>
    {:else if slashActive && store.open?.commandsLoading}
      <div class="slash loading muted menu-surface">Loading commands…</div>
    {:else if slashActive}
      <div class="slash loading muted menu-surface">No matching commands or enabled skills.</div>
    {:else if menuTrigger?.kind === "file"}
      <div class="slash menu-surface">
        {#if !store.open}<div class="loading muted">Open a thread to reference its workspace files.</div>
        {:else if fileLoading}<div class="loading muted">Searching workspace files…</div>
        {:else if fileError}<div class="loading" role="alert">{fileError}</div>
        {:else if !filePaths.length}<div class="loading muted">No matching workspace files.</div>
        {:else}
          <ul role="listbox" aria-label="Workspace files">
            {#each filePaths as path, i (path)}
              <li role="option" aria-selected={i === slashIndex}>
                <button class="menu-option" class:selected={i === slashIndex} type="button" onmouseenter={() => slashIndex = i} onclick={() => acceptReference(fileReferenceSource(path))}>
                  <span class="mono">▤ {path}</span>
                </button>
              </li>
            {/each}
          </ul>
          {#if fileTruncated}<div class="loading muted">More files available — refine your search.</div>{/if}
        {/if}
      </div>
    {:else if menuTrigger?.kind === "thread"}
      <div class="slash menu-surface">
        {#if threadLoading}<div class="loading muted" role="status">Capturing thread context…</div>
        {:else}
          {#if threadError || threadServerError}<div class="loading" role="alert">{threadError || threadServerError}</div>{/if}
          {#if threadServersLoading}<div class="loading muted" role="status">Loading connected threads…</div>{/if}
          {#if threadMatches.length}
            <ul role="listbox" aria-label="Threads across connected devices">
              {#each threadMatches as candidate, i (candidate.key)}
                <li role="option" aria-selected={i === slashIndex}>
                  <button class="menu-option" class:selected={i === slashIndex} type="button" onmouseenter={() => slashIndex = i} onclick={() => void acceptThread(candidate)}>
                    <span class="slash-name"># {candidate.thread.title || "Untitled"}</span>
                    <span class="slash-desc">{candidate.device} · {candidate.status}{candidate.snoozed ? " · Snoozed" : ""}</span>
                  </button>
                </li>
              {/each}
            </ul>
          {:else if !threadServersLoading}<div class="loading muted">No matching threads.</div>{/if}
        {/if}
      </div>
    {/if}

    {#if !child}<input class="image-input" bind:this={imageInput} type="file" multiple aria-label="Choose files" onchange={(event) => { void attach(Array.from(event.currentTarget.files ?? [])); event.currentTarget.value = ""; }} />{/if}
    {#if !child && images.length > 0}
      <div class="attachments" aria-label="Attached images">
        {#each images as image, index (image)}
          <div class="attachment">
            <a href={imageUrl(image)} target="_blank" rel="noreferrer" data-tooltip={image.name}><img src={imageUrl(image)} alt={image.name} /></a>
            <button type="button" aria-label={`Remove ${image.name}`} disabled={sending || reading || draft.loading} onclick={() => void removeImage(image)}>×</button>
          </div>
        {/each}
      </div>
    {/if}
    {#key resetKey}
    <ComposerInput bind:this={textarea} value={text} {placeholder} label={child ? `Message ${child.name}` : "Message"}
      disabled={store.closing || !!child?.blocked} oninput={setText} {onkeydown} onpaste={paste}
      oncaret={(position) => { cursor = position; }} />
    {/key}
    {#if speechError}<div class="speech-message" role="alert">{speechError}<button class="btn ghost sm" type="button" onclick={() => speechError = ""}>Dismiss</button></div>{/if}

    <div class="bar">
      <div class="left">
        {#if child}<span class="child-model">{child.model ?? "Model unavailable"}{child.effort ? ` · ${child.effort}` : ""}</span>{:else}<SessionControls />{/if}
      </div>
      <div class="right">
        {#if !child}
        <ContextPicker bind:this={contextPicker} />
        <button class="btn sm icon-button attachment-button" type="button" data-tooltip={reading ? "Attaching files…" : "Attach files"} aria-label={reading ? "Attaching files…" : "Attach files"} aria-busy={reading} disabled={reading || sending} onclick={() => imageInput?.click()}>
          {#if reading}
            <span class="spinner sm" aria-hidden="true"></span>
          {:else}
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m21 11-8.5 8.5a6 6 0 0 1-8.5-8.5l9-9a4 4 0 0 1 5.7 5.7l-9 9a2 2 0 0 1-2.8-2.8l8.5-8.5" /></svg>
          {/if}
        </button>
        {#if dictation.status?.enabled}
        <button class="btn sm icon-button microphone-button" class:recording={speechPhase === "recording"} type="button" data-tooltip={speechLabel} aria-label={speechLabel} aria-pressed={speechPhase === "recording"} aria-busy={speechPhase === "starting" || speechPhase === "transcribing"} disabled={speechPhase === "transcribing" || (speechPhase === "idle" && (!speechReady || sending || draft.loading))} onclick={() => { if (dictation.preferences.mode === "toggle") toggleSpeech(); }} onpointerdown={speechPointerDown} onpointerup={speechPointerUp} onpointercancel={(event) => speechPointerUp(event, false)} onlostpointercapture={(event) => speechPointerUp(event, false)} onkeydown={(event) => speechButtonKey(event, true)} onkeyup={(event) => speechButtonKey(event, false)} onblur={() => { if (speechHeld === "button") void stopSpeech(false); }}>
          {#if speechPhase === "transcribing" || speechPhase === "starting"}<span class="spinner sm" aria-hidden="true"></span>{:else}<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="9" y="2" width="6" height="12" rx="3" /><path d="M5 10v2a7 7 0 0 0 14 0v-2M12 19v3M8 22h8" /></svg>{/if}
        </button>
        {/if}
        {/if}
        {#if running && child}
          <!-- Children have no native queue promotion, so keep their delivery choice. -->
          <button
            class="btn sm child-delivery"
            type="button"
            aria-label={child.delivery === "steer" ? "Delivery: steer (interject into the current turn). Switch to follow-up" : "Delivery: follow-up (queue for after this turn). Switch to steer"}
            data-tooltip={child.delivery === "steer" ? "Switch to follow-up" : "Switch to steer"}
            disabled={child.delivery === "steer" ? !canFollowUp : !canSteer}
            onclick={() => child?.setDelivery(child.delivery === "steer" ? "follow_up" : "steer")}
          >
            {child.delivery === "steer" ? "Steer" : "Follow-up"}<Icon name="chevron" size={12} />
          </button>
        {/if}
        {#if answering || (input?.prompt.kind === "select" && !text.trim())}
          <button class="btn primary sm submit" type="button" aria-busy={sending} onclick={() => submitAnswer()} disabled={sending || (!canSubmitEmpty && !text.trim()) || !store.can("answer_input")}>
            {#if sending}<span class="spinner sm" aria-hidden="true"></span>{/if}Submit
          </button>
        {:else if showStop}
          <button class="btn danger sm icon-button" type="button" onclick={() => store.interrupt()} disabled={!canInterrupt} data-tooltip="Stop agent" aria-label="Stop the agent">
            <svg viewBox="0 0 24 24" aria-hidden="true"><rect x="6" y="6" width="12" height="12" rx="2" /></svg>
          </button>
        {:else}
          <button class="btn primary sm icon-button" type="button" data-tooltip={child?.sendReason ?? (offline ? `${store.machineLabel(store.open!.machineId)} is offline` : sendLabel)} aria-label={offline ? "Send unavailable: machine offline" : sendLabel} aria-busy={child?.busy ?? sending} onclick={() => send()} disabled={child ? !!child.sendReason || child.busy : offline || !!store.pendingChat?.switching || (!showResume && !text.trim() && images.length === 0) || sending || reading || draft.loading || store.closing}>
            {#if child?.busy ?? sending}<span class="spinner sm" aria-hidden="true"></span>{:else if !child && editing}<Icon name="check" />{:else if showResume}<Icon name="play" />{:else if !child && running}<Icon name={effectiveDelivery === "steer" ? "up" : "list-plus"} />{:else}<svg viewBox="0 0 24 24" aria-hidden="true"><path d="m22 2-7 20-4-9-9-4 20-7ZM22 2 11 13" /></svg>{/if}
          </button>
        {/if}
      </div>
    </div>
  </div>
  {@render sessionDock?.()}
</div>

<style>
  .queue-held { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 2px 0 6px; color: var(--muted); }
  .queued.server-queued { border-radius: 6px; border: 1px solid transparent; }
  .server-queued.editing { border-color: var(--accent); background: var(--accent-soft); }
  .server-queued.dragging { opacity: .45; }
  .server-queued.drop-before, .queue-more.drop-before { border-top-color: var(--accent); }
  .q-grip { touch-action: none; cursor: grab; }
  .q-grip:active { cursor: grabbing; }
  .q-images { display: flex; gap: 4px; flex-shrink: 0; }
  .q-images img { width: 22px; height: 22px; object-fit: cover; border-radius: 4px; }
  .child-model { color: var(--muted); font-size: var(--fs-sm); padding: 0 10px; overflow-wrap: anywhere; }
  .microphone-button.recording { color: var(--bad); background: var(--bad-soft); }
  .speech-message { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 4px 18px; color: var(--muted); font-size: var(--fs-sm); }
  .image-input { display: none; }
  .attachments { display: flex; flex-wrap: wrap; gap: 8px; padding: 14px 18px 0; }
  .attachment { position: relative; }
  .attachment img { width: 88px; height: 72px; object-fit: cover; border-radius: var(--radius); border: 1px solid var(--border); }
  .attachment button { position: absolute; top: -6px; right: -6px; width: 22px; height: 22px; border: 1px solid var(--border); border-radius: 50%; background: var(--panel); color: var(--text); }
  .error-dock, .queue, .notice-dock {
    margin: 0 14px -22px;
    padding: 12px 18px 32px;
    border: 1px solid var(--composer-border);
    border-bottom: 0;
    border-radius: 18px 18px 0 0;
    background: color-mix(in srgb, var(--composer-bg) 70%, var(--bg));
    font-size: var(--fs-sm);
  }
  .notice-dock { color: var(--text-2); max-height: min(32vh, 240px); overflow-y: auto; }
  .setup-dock, .notice-row.warning { color: var(--warn); }
  .offline-notice { display: inline-flex; align-items: center; gap: 8px; }
  .offline-notice :global(.icon) { flex-shrink: 0; }
  .notice-row.failure { color: var(--bad); }
  .notice-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
  .notice-row + .notice-row { margin-top: 8px; }
  .notice-row > span { min-width: 0; overflow-wrap: anywhere; white-space: pre-wrap; }
  .notice-row > button { flex-shrink: 0; }
  .auto-decision-line { flex: 1; overflow: hidden; text-overflow: ellipsis; }
  .notice-row > .auto-decision-line { white-space: nowrap; }
  .notice-row:has(.auto-decision-line) { flex-wrap: nowrap; }
  @media (max-width: 600px) { .notice-row { flex-wrap: wrap; } }
  .error-dock {
    color: var(--bad);
    font-size: var(--fs-sm);
  }
  .error-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
  .error-row + .error-row { margin-top: 8px; }
  .error-row > span { min-width: 0; overflow-wrap: anywhere; }
  .error-actions { display: flex; gap: 4px; flex-shrink: 0; }
  .error-row > button { flex-shrink: 0; }
  /* Sits directly on the thread background, aligned with the timeline column. */
  .composer {
    --dock-outline: var(--composer-border);
    padding-block: 4px 20px;
    flex-shrink: 0;
  }
  .composer:has(.box:focus-within),
  .composer:has(.box.running) { --dock-outline: var(--composer-border-focus); }
  .queue { padding: 4px 10px 26px; }
  .queue-toggle { display: flex; align-items: center; gap: 8px; width: 100%; min-height: 30px; padding: 3px 4px; border: 0; border-radius: 6px; background: transparent; color: var(--muted); font: inherit; text-align: left; }
  .queue-title { flex: 1; }
  .queue-caret { display: inline-flex; }
  .queue-caret.expanded { transform: rotate(180deg); }
  .queue-count { min-width: 18px; padding: 1px 5px; border-radius: 4px; background: var(--panel-hover); font-size: var(--fs-xs); text-align: center; }
  .queue-list { display: flex; flex-direction: column; gap: 2px; max-height: min(24vh, 128px); overflow-y: auto; list-style: none; margin: 0; padding: 0; }
  .queue-more { display: flex; align-items: center; width: 100%; min-height: 26px; margin-top: 2px; padding: 2px 6px; border: 1px solid transparent; border-radius: 5px; background: transparent; color: var(--muted); font: inherit; font-size: var(--fs-xs); text-align: left; }
  .queued { display: flex; align-items: center; gap: 6px; min-width: 0; min-height: 30px; padding: 2px; color: var(--text-2); }
  .q-text { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .q-saving { flex-shrink: 0; color: var(--muted); font-size: var(--fs-xs); }
  .q-remove, .q-send-now { flex-shrink: 0; display: inline-flex; align-items: center; justify-content: center; height: 26px; border: 0; border-radius: 5px; background: transparent; color: var(--muted); font: inherit; line-height: 1; padding: 0; }
  .q-remove { width: 26px; }
  .q-send-now { gap: 4px; padding: 0 5px; font-size: var(--fs-xs); }
  .q-remove:hover:not(:disabled), .q-send-now:hover:not(:disabled), .queue-toggle:hover, .queue-more:hover { background: var(--panel-hover); color: var(--text); }
  .q-remove:focus-visible, .q-send-now:focus-visible, .queue-toggle:focus-visible, .queue-more:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .q-send-now svg { fill: none; stroke: currentColor; stroke-width: 1.8; stroke-linecap: round; stroke-linejoin: round; }
  @media (pointer: coarse) { .q-remove, .q-send-now { min-width: 32px; height: 32px; } .queue-more { min-height: 32px; } }
  .box {
    position: relative;
    z-index: 1;
    border: 1px solid var(--composer-border);
    border-radius: 20px;
    background: var(--composer-bg);
    box-shadow: var(--composer-shadow);
    transition: border-color 140ms ease, box-shadow 140ms ease;
  }
  .bar .btn.submit {
    padding: 0 14px;
    font-weight: 600;
    gap: 6px;
  }
  .box:focus-within,
  .box.running {
    border-color: var(--composer-border-focus);
  }
  .bar {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    justify-content: space-between;
    padding: 4px 10px 10px 8px;
    gap: 10px;
  }
  .left,
  .right {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    min-width: 0;
  }
  .left {
    flex: 1 1 auto;
  }
  .right {
    margin-left: auto;
  }
  .bar :global(.btn) {
    min-height: 30px;
    padding: 0 10px;
    border-radius: 999px;
    font-family: var(--font);
    font-size: var(--fs-sm);
  }
  .bar .btn.icon-button {
    width: 32px;
    height: 32px;
    padding: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }
  .bar .right .btn.icon-button {
    background: color-mix(in srgb, var(--text) 6%, var(--composer-bg));
    border-color: var(--composer-border);
    color: var(--text-2);
  }
  .bar .right .btn.icon-button:hover:not(:disabled) {
    background: var(--panel-hover);
    border-color: var(--border-strong);
    color: var(--text);
  }
  .bar .right .btn.icon-button.primary,
  .bar .right .btn.child-delivery {
    color: var(--accent);
  }
  .bar .right .btn.icon-button.primary:hover:not(:disabled),
  .bar .right .btn.child-delivery:hover:not(:disabled) {
    background: var(--accent-soft);
    border-color: var(--accent);
    color: var(--accent);
  }
  .bar .right .btn.icon-button.danger { color: var(--bad); }
  .bar .right .btn.icon-button.danger:hover:not(:disabled),
  .bar .right .btn.icon-button.microphone-button.recording {
    background: var(--bad-soft);
    border-color: var(--bad);
    color: var(--bad);
  }
  .bar .right .btn.icon-button:disabled {
    opacity: 1;
    background: color-mix(in srgb, var(--text) 6%, var(--composer-bg));
    border-color: var(--composer-border);
    color: var(--faint);
  }
  .icon-button svg {
    width: 18px;
    height: 18px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.7;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .bar :global(.btn:focus-visible) {
    outline-color: var(--accent);
  }
  .slash {
    position: absolute;
    left: 8px;
    right: 8px;
    bottom: calc(100% + 6px);
    margin: 0;
    padding: 4px;
    list-style: none;
    z-index: 30;
    max-height: 280px;
    overflow-y: auto;
  }
  .slash ul { margin: 0; padding: 0; list-style: none; }
  .slash .loading { padding: 8px 12px; font-size: var(--fs-xs); }
  .slash .mono { overflow-wrap: anywhere; }
  .slash.loading {
    padding: 8px 12px;
    font-size: var(--fs-xs);
  }
  .slash li button {
    display: grid;
    grid-template-columns: auto auto 1fr auto;
    align-items: baseline;
    gap: 8px;
    width: 100%;
    padding: 5px 8px;
    border: 0;
    background: transparent;
    text-align: left;
    font-size: var(--fs-sm);
  }
  .slash li .skill-option { display: flex; align-items: center; padding-block: 6px; border-radius: 8px; font-size: 12px; }
  .slash li .skill-option.selected { background: color-mix(in srgb, var(--text) 9%, transparent); }
  .skill-option:focus-visible { outline: 2px solid var(--text); outline-offset: -2px; }
  .skill-option .slash-name { min-width: 0; max-width: 45%; flex-shrink: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text); font-weight: 500; }
  .skill-option .slash-desc { min-width: 0; flex: 1; }
  .skill-prefix { color: var(--text-2); }
  .slash-name {
    color: var(--accent);
    font-weight: 600;
  }
  .slash-hint {
    color: var(--faint);
    font-size: var(--fs-xs);
  }
  .slash-desc {
    color: var(--text-2);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .slash-src {
    font-size: 10px;
    color: var(--faint);
    text-transform: uppercase;
    letter-spacing: 0.05em;
  }
</style>
