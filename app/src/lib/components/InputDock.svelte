<script lang="ts" module>
  import type { TimelineBody } from "@melonsmasher/noli-contracts";

  export type InputBody = Extract<TimelineBody, { kind: "input" }>;

  const RECOMMENDED = " (Recommended)";

  /** OMP marks its default by suffixing the label; show it as a badge instead. */
  export function splitRecommended(label: string): { text: string; recommended: boolean } {
    return label.endsWith(RECOMMENDED)
      ? { text: label.slice(0, -RECOMMENDED.length), recommended: true }
      : { text: label, recommended: false };
  }

  /** Whether the composer's text is how this prompt is answered. */
  export function takesComposerText(body: InputBody): boolean {
    const p = body.prompt;
    return p.kind === "text" || p.kind === "editor" || (p.kind === "select" && !!p.custom);
  }
</script>

<script lang="ts">
  import { store } from "$lib/store.svelte";
  import type { InputAnswer } from "@melonsmasher/noli-contracts";
  import Icon from "./Icon.svelte";
  import AskQuestions from "./AskQuestions.svelte";
  import { askDraft, askDraftKey, forgetAskDraft, hasAskDraftInput } from "@melonsmasher/noli-presentation/timeline";
  import ForgeApproval from "./ForgeApproval.svelte";
  import ForgeGrants from "./ForgeGrants.svelte";
  import { approvalSubjectKey, approvalText, forgeReferenceText, forgeChange, forgeDecision, inputDecisionKey, type InputRoute } from "@melonsmasher/noli-presentation/forge";
  import { dockShows, type DockReveal, type DockTarget } from "$lib/input-dock";
  import { tick, untrack } from "svelte";

  let { body, route, unavailableReason, waiting = 0, onresolved }: { body: InputBody; route?: InputRoute; unavailableReason?: string; /** Other prompts queued behind this one. */ waiting?: number; onresolved?: () => void } = $props();
  let element: HTMLElement | undefined;
  let dismissButton: HTMLButtonElement | undefined;
  let keepAnswersButton = $state<HTMLButtonElement>();
  let discardKey = $state<string | null>(null);
  let sourceEpoch = 0;

  let pendingKey = $state<string | null>(null);
  let error = $state<{ key: string; message: string } | null>(null);
  let collapsed = $state(false);
  let selected = $state(0);
  const machineId = $derived(route?.machineId ?? store.open?.machineId);
  const scopeKey = $derived(route ? approvalSubjectKey(route.subject) : store.open?.id);
  const decisionKey = $derived(inputDecisionKey(machineId, scopeKey, body));
  const busy = $derived(pendingKey === decisionKey);
  // The composer may pin a queued prompt ahead of older ones; any live prompt of the open conversation can be answered.
  const queued = $derived(route ? null : store.liveInputFor(body.request_id));
  const current = $derived(body.state === "live" && (route ? route.available : !!queued && inputDecisionKey(store.open?.machineId, store.open?.id, queued) === decisionKey));
  const canAnswer = $derived(current && (route ? route.available : store.can("answer_input")));
  const disabled = $derived(!canAnswer || busy);
  const options = $derived(body.prompt.kind === "select" ? body.prompt.options : []);
  const source = $derived(machineId ? store.servers[machineId] : undefined);
  const sourceKey = $derived(JSON.stringify([machineId, scopeKey, source?.generation, source?.info?.server_id, machineId ? store.isConnected(machineId) : false]));
  const draftKey = $derived(askDraftKey(source?.info?.server_id, decisionKey));
  const activity = $derived.by(() => {
    decisionKey;
    sourceKey;
    store.open;
    store.open?.snapshot.thread.binding_id;
    const available = canAnswer && !route;
    return untrack(() => available ? store.inputActivitySender(body.request_id) : undefined);
  });
  let discardSource: typeof source;
  let discardSourceKey = "";
  let discardEpoch = 0;
  const answerUnavailable = $derived.by(() => {
    if (canAnswer) return null;
    if (body.state === "expired") return "This request expired.";
    if (body.state === "cancelled") return "This request was dismissed.";
    if (body.state === "answered") return "This request was already answered.";
    const owner = machineId ? store.machine(machineId) : undefined;
    if (owner && owner.state.state !== "connected") return `Reconnect ${owner.machine.label} to answer.`;
    if (unavailableReason) return unavailableReason;
    if (route) return "This request is not available for the current selection.";
    if (!store.open) return "Open this conversation to answer.";
    if (store.open.view) return "Return to the live conversation to answer.";
    if (store.open.snapshot.thread.state === "archived") return "Archived conversations cannot be answered.";
    if (!current) return "This is no longer the current question.";
    return "This conversation does not currently allow answers.";
  });

  // A connection or owner change invalidates local confirmation and late results, not drafts.
  $effect.pre(() => {
    sourceKey;
    void source;
    untrack(() => {
      sourceEpoch++;
      discardKey = null;
      pendingKey = null;
      error = null;
    });
  });

  // Select requests highlight a recommendation; AskQuestions owns form defaults and legacy drafts.
  $effect.pre(() => {
    decisionKey;
    const recommended = untrack(() => options.findIndex((o) => splitRecommended(o.label).recommended));
    selected = Math.max(recommended, 0);
    collapsed = false;
    discardKey = null;
  });

  const KIND_LABEL = { approval: "Approve tool", forge_approval: "Approve forge operation", forge_read_consent: "Permit CI content read", select: "Pick one", ask: "Questions", confirm: "Confirm", text: "Answer", editor: "Answer" } as const;
  // A forge approval names its exact change, as the request its timeline row describes.
  const title = $derived(body.prompt.kind === "forge_approval" ? forgeChange(body)?.request ?? body.title : body.title);

  /** Expands, scrolls to and focuses exactly `target`'s decision; used by read-only timeline rows that point here. */
  export async function reveal(target: DockTarget): Promise<DockReveal> {
    const gone: DockReveal = { ok: false, reason: "This approval is no longer waiting in the message dock." };
    if (!element?.isConnected || !dockShows(body, target)) return gone;
    collapsed = false;
    await tick();
    if (!element?.isConnected || !dockShows(body, target)) return gone;
    element.scrollIntoView({ block: "nearest" });
    // That operation's own decision control, never the header's deny shortcut or another operation's controls.
    const approval = element.querySelector<HTMLElement>(`.forge-approval[data-forge-operation="${CSS.escape(target.operationId)}"]`);
    const control = approval && ["button.primary:not(:disabled)", ".confirmation input:not(:disabled)"].map(selector => approval.querySelector<HTMLElement>(selector)).find(Boolean);
    (control ?? element).focus();
    return { ok: true };
  }

  async function answer(a: InputAnswer): Promise<boolean> {
    if (disabled) return false;
    if (body.prompt.kind === "forge_approval") {
      const binding = body.prompt.approval.approval.binding;
      if (a.kind !== "forge_approval" || a.answer.operation_id !== binding.operation_id || a.answer.digest !== binding.digest) return false;
    }
    const requestId = body.request_id;
    const key = decisionKey;
    const epoch = sourceEpoch;
    const capturedSource = source;
    const capturedSourceKey = sourceKey;
    const capturedDraftKey = draftKey;
    const isAsk = body.prompt.kind === "ask";
    const open = store.open;
    const returnFocus = element?.contains(document.activeElement);
    const resolved = onresolved;
    const send = route?.answer ?? ((request: string, value: InputAnswer) => store.answerInput(request, value));
    pendingKey = key;
    error = null;
    try {
      const ok = await send(requestId, a);
      if (epoch !== sourceEpoch || capturedSource !== source || capturedSourceKey !== sourceKey) return false;
      if (!ok && pendingKey === key && decisionKey === key) {
        pendingKey = null;
        error = { key, message: "The decision was not confirmed. Check the connection and try again." };
      }
      if (ok && isAsk) forgetAskDraft(capturedDraftKey);
      if (ok && returnFocus) {
        await tick();
        if (sourceEpoch === epoch && capturedSource === source && capturedSourceKey === sourceKey && store.open === open && pendingKey === key && (document.activeElement === document.body || (decisionKey === key && element?.contains(document.activeElement)))) resolved?.();
      }
      return ok;
    } catch (cause) {
      if (epoch === sourceEpoch && capturedSource === source && capturedSourceKey === sourceKey && pendingKey === key && decisionKey === key) {
        pendingKey = null;
        error = { key, message: cause instanceof Error ? cause.message : "The decision was not confirmed. Try again." };
      }
      return false;
    }
  }

  async function dismiss() {
    if (disabled) return;
    if (body.prompt.kind === "ask" && hasAskDraftInput(askDraft(draftKey, body.prompt.questions))) {
      const key = decisionKey;
      const epoch = sourceEpoch;
      const capturedSource = source;
      const capturedSourceKey = sourceKey;
      discardSource = capturedSource;
      discardSourceKey = capturedSourceKey;
      discardEpoch = epoch;
      discardKey = key;
      collapsed = false;
      await tick();
      if (discardKey === key && decisionKey === key && sourceEpoch === epoch && capturedSource === source && capturedSourceKey === sourceKey && !disabled) keepAnswersButton?.focus();
      return;
    }
    const decision = body.prompt.kind === "forge_approval" ? forgeDecision(body.prompt.approval, false, false, Date.now()) : { kind: "cancel" } as const;
    if (decision) void answer(decision);
  }

  async function keepAnswers() {
    const key = decisionKey;
    const epoch = sourceEpoch;
    const capturedSource = source;
    const capturedSourceKey = sourceKey;
    discardKey = null;
    await tick();
    if (decisionKey === key && sourceEpoch === epoch && capturedSource === source && capturedSourceKey === sourceKey && !disabled) dismissButton?.focus();
  }

  function discardAnswers() {
    if (discardKey !== decisionKey || discardSource !== source || discardSourceKey !== sourceKey || discardEpoch !== sourceEpoch || body.prompt.kind !== "ask") return;
    void answer({ kind: "cancel" });
  }

  /** Answers with the highlighted option. */
  export function submitSelected(): Promise<boolean> {
    const option = options[selected];
    return option ? answer({ kind: "value", value: option.label }) : Promise.resolve(false);
  }

  export function submitText(value: string): Promise<boolean> {
    return answer({ kind: "value", value });
  }

  /** Arrow keys and 1–9 from the composer; returns whether the key was used. */
  export function key(event: KeyboardEvent): boolean {
    if (options.length === 0 || collapsed) return false;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      const step = event.key === "ArrowDown" ? 1 : -1;
      selected = (selected + step + options.length) % options.length;
      return true;
    }
    const n = Number(event.key);
    if (Number.isInteger(n) && n >= 1 && n <= Math.min(options.length, 9) && !event.metaKey && !event.ctrlKey && !event.altKey) {
      selected = n - 1;
      void submitSelected();
      return true;
    }
    return false;
  }
</script>

<section bind:this={element} class="dock" class:collapsed class:standalone={!!route} tabindex="-1" aria-label={body.prompt.kind === "forge_approval" ? "Forge approval" : "Agent question"} aria-busy={busy}>
  <header>
    <span class="kind"><span class="pulse" aria-hidden="true"></span>{KIND_LABEL[body.prompt.kind]}{#if waiting > 0}<span class="queued" role="status">{waiting} more waiting</span>{/if}</span>
    <div class="head-actions">
      <button bind:this={dismissButton} class="icon-btn" type="button" data-tooltip={body.prompt.kind === "forge_approval" ? "Deny operation" : "Dismiss without answering"} aria-label={body.prompt.kind === "forge_approval" ? "Deny operation" : "Dismiss without answering"} {disabled} onclick={dismiss}><Icon name="x" size={13} /></button>
      <button class="icon-btn chevron" type="button" aria-expanded={!collapsed} aria-label={collapsed ? "Expand question" : "Collapse question"} onclick={() => (collapsed = !collapsed)}><Icon name="chevron" size={14} /></button>
    </div>
  </header>
  <h3 class="title">{title}</h3>
  {#if discardKey === decisionKey && body.prompt.kind === "ask"}
    <div class="discard-confirmation" role="group" aria-label="Discard answers?">
      <p>Discard answers?</p>
      <div class="choices">
        <button bind:this={keepAnswersButton} class="btn sm" type="button" {disabled} onclick={keepAnswers}>Keep answers</button>
        <button class="btn danger sm" type="button" {disabled} onclick={discardAnswers}>Discard answers</button>
      </div>
    </div>
  {/if}
  {#if collapsed && body.prompt.kind === "forge_approval"}<p class="unavailable"><bdi>{approvalText(body.prompt.approval.operation.identity.actor.login)}</bdi></p>{/if}

  {#if !collapsed}
    {#if body.prompt.kind === "ask"}
      {#key draftKey}
        <AskQuestions requestId={draftKey} questions={body.prompt.questions} disabled={disabled || discardKey === decisionKey} onanswer={answer} onactivity={activity} />
      {/key}
    {:else if body.prompt.kind === "select"}
      <div class="options" role="listbox" aria-label={body.title}>
        {#each options as option, index (index)}
          {@const label = splitRecommended(option.label)}
          <button
            class="option menu-option"
            class:selected={index === selected}
            type="button"
            role="option"
            aria-selected={index === selected}
            {disabled}
            onmouseenter={() => (selected = index)}
            onclick={() => { selected = index; void submitSelected(); }}
          >
            <span class="o-text">
              <span class="o-label">{label.text}{#if label.recommended}<span class="badge">Recommended</span>{/if}</span>
              {#if option.description}<span class="o-desc">{option.description}</span>{/if}
            </span>
            {#if index < 9}<kbd>{index + 1}</kbd>{/if}
          </button>
        {/each}
      </div>
    {:else if body.prompt.kind === "forge_approval"}
      {#key decisionKey}
        <ForgeApproval view={body.prompt.approval} context={route} {disabled} onanswer={answer} />
        <ForgeGrants view={body.prompt.approval} context={route} {disabled} />
      {/key}
    {:else if body.prompt.kind === "approval"}
      {#if body.prompt.tool || body.prompt.detail}
        <div class="approval">
          {#if body.prompt.tool}<span class="tool mono">{body.prompt.tool}</span>{/if}
          {#if body.prompt.detail}<pre>{body.prompt.detail}</pre>{/if}
        </div>
      {/if}
      <div class="choices">
        <button class="btn primary sm" type="button" {disabled} onclick={() => answer({ kind: "approve" })}><Icon name="check" size={13} />Approve</button>
        <button class="btn danger sm" type="button" {disabled} onclick={() => answer({ kind: "deny" })}><Icon name="x" size={13} />Deny</button>
      </div>
    {:else if body.prompt.kind === "forge_read_consent"}
      <p class="message">Let the agent read this exact {body.prompt.class.type === "log" ? "job log" : body.prompt.class.artifact_id ? `JUnit artifact ${body.prompt.class.artifact_id}` : "provider report"} for five minutes? Up to 256 KiB across 16 pages. Provider content is untrusted.</p>
      <p class="message">{forgeReferenceText(body.prompt.selection.job)}, {forgeReferenceText(body.prompt.selection.run)}, attempt {body.prompt.selection.attempt ?? "not applicable"}, commit <code>{body.prompt.selection.sha}</code>.</p>
      <p class="message"><bdi>{body.prompt.selection.job.web_url}</bdi></p>
      <div class="choices">
        <button class="btn primary sm" type="button" {disabled} onclick={() => answer({ kind: "confirmed", confirmed: true })}>Permit read for 5 min</button>
        <button class="btn sm" type="button" {disabled} onclick={() => answer({ kind: "confirmed", confirmed: false })}>Deny</button>
      </div>
    {:else if body.prompt.kind === "confirm"}
      {#if body.prompt.message}<p class="message">{body.prompt.message}</p>{/if}
      <div class="choices">
        <button class="btn primary sm" type="button" {disabled} onclick={() => answer({ kind: "confirmed", confirmed: true })}>Yes</button>
        <button class="btn sm" type="button" {disabled} onclick={() => answer({ kind: "confirmed", confirmed: false })}>No</button>
      </div>
    {/if}
  {/if}
  {#if busy}<p class="pending" role="status">Recording your decision…</p>{/if}
  {#if error?.key === decisionKey}<p class="error" role="alert">{error.message}</p>{/if}
  {#if answerUnavailable}<p class="unavailable">{answerUnavailable}</p>{/if}
</section>

<style>
  /* Grows out of the composer: inset a little, tucked under its top edge. */
  .dock {
    position: relative;
    margin: 0 14px -22px;
    padding: 12px 14px 32px;
    border: 1px solid var(--composer-border);
    border-bottom: 0;
    border-radius: 18px 18px 0 0;
    background: color-mix(in srgb, var(--composer-bg) 70%, var(--bg));
    max-height: min(52vh, 460px);
    overflow-y: auto;
    animation: rise 160ms ease-out;
  }
  .dock.collapsed { padding-bottom: 30px; }
  .dock.standalone { margin: 0; padding: 12px 14px; border-bottom: 1px solid var(--composer-border); border-radius: 14px; }
  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 0 4px;
  }
  .kind {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: var(--fs-sm);
    color: var(--muted);
  }
  .queued { padding: 0 7px; border-radius: 999px; background: var(--panel-raised); color: var(--text-2); font-size: var(--fs-xs); line-height: 18px; }
  .dock:focus { outline: none; }
  .pulse {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--warn);
    animation: pulse 1.6s ease-in-out infinite;
  }
  .head-actions { display: flex; gap: 2px; }
  .icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 24px;
    height: 24px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--faint);
  }
  .icon-btn:hover:not(:disabled) { background: var(--panel-hover); color: var(--text); }
  .chevron :global(svg) { transition: transform 140ms ease; }
  .collapsed .chevron :global(svg) { transform: rotate(180deg); }
  .title {
    margin: 4px 4px 8px;
    font-size: var(--fs-lg);
    font-weight: 500;
    line-height: 1.4;
    color: var(--text);
    overflow-wrap: anywhere;
    white-space: pre-wrap;
  }
  .collapsed .title {
    margin-bottom: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .options { display: flex; flex-direction: column; gap: 2px; }
  .option {
    display: flex;
    align-items: center;
    gap: 12px;
    width: 100%;
    padding: 8px 10px 8px 14px;
    border: 0;
    border-radius: var(--radius);
    background: transparent;
    text-align: left;
    position: relative;
  }
  .option:disabled { cursor: default; opacity: 0.6; }
  .o-text { display: flex; flex-direction: column; gap: 2px; flex: 1; min-width: 0; }
  .o-label {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: var(--fs-md);
    font-weight: 500;
    color: var(--accent-strong);
  }
  .badge {
    padding: 0 6px;
    border-radius: 999px;
    background: var(--accent-soft);
    color: var(--accent);
    font-size: 10px;
    font-weight: 500;
    line-height: 16px;
  }
  .o-desc { font-size: var(--fs-sm); color: var(--muted); line-height: 1.45; }
  kbd {
    flex-shrink: 0;
    min-width: 18px;
    padding: 0 4px;
    border: 1px solid var(--border);
    border-radius: 5px;
    font: 10px/16px var(--mono);
    text-align: center;
    color: var(--faint);
  }
  .option.selected kbd { color: var(--text-2); border-color: var(--border-strong); }
  .approval { display: flex; flex-direction: column; gap: 6px; padding: 0 4px 8px; }
  .tool { align-self: flex-start; padding: 1px 8px; border-radius: 999px; background: var(--accent-soft); color: var(--accent); font-size: var(--fs-xs); }
  pre {
    margin: 0;
    padding: 8px 10px;
    max-height: 200px;
    overflow: auto;
    border-radius: 8px;
    background: var(--panel);
    font: var(--fs-sm) / 1.5 var(--mono);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    color: var(--text-2);
  }
  .message { margin: 0 4px 8px; color: var(--text-2); }
  .choices { display: flex; gap: 6px; padding: 0 4px; }
  .choices .btn { border-radius: 999px; display: inline-flex; align-items: center; gap: 5px; }
  .unavailable { margin: 6px 4px 0; font-size: var(--fs-xs); color: var(--faint); }
  .pending, .error { margin: 8px 4px 0; font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .pending { color: var(--muted); }
  .error { color: var(--bad); }
  .discard-confirmation { margin: 8px 4px 12px; display: flex; flex-direction: column; gap: 8px; color: var(--text); font-size: var(--fs-sm); }
  .discard-confirmation p { margin: 0; }
  .discard-confirmation .choices { padding: 0; flex-wrap: wrap; }
  .discard-confirmation button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .icon-btn:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  @keyframes rise {
    from { opacity: 0; transform: translateY(8px); }
  }
  @media (prefers-reduced-motion: reduce) {
    .dock, .pulse { animation: none; }
    .chevron :global(svg) { transition: none; }
  }
</style>
