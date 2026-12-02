<script lang="ts">
  import type { PromptState, RunningTool, TimelineItem } from "@melonsmasher/noli-contracts";
  import { clockTime } from "$lib/format";
  import { messageCostLabel, partialCostNote, tokens } from "@melonsmasher/noli-presentation/metrics";
  import { gatewayFor } from "$lib/gateway.svelte";
  import Markdown from "./Markdown.svelte";
  import SubagentReport from "./SubagentReport.svelte";
  import Icon from "./Icon.svelte";
  import InputCard from "./InputCard.svelte";
  import { imageUrl } from "@melonsmasher/noli-presentation/composer";
  import ProviderError from "./ProviderError.svelte";
  import { compactionLabel, deliveryLabel, interruptDetail, markerLabel, promptStatus, receiptStatus, type MessageAnnotation, type ConversationItem } from "@melonsmasher/noli-presentation/timeline";
  import StatusGlyph from "./StatusGlyph.svelte";
  import AttachmentCard from "./AttachmentCard.svelte";
  import { store } from "$lib/store.svelte";
  import { holdRow, timelineState } from "$lib/timeline-state";
  import SelectionContext from "./SelectionContext.svelte";
  import TaskSnapshotDiff from "./TaskSnapshotDiff.svelte";
  import { longPrompt, type TurnFiles as TurnFilesData } from "@melonsmasher/noli-presentation/timeline";
  import TurnFiles from "./TurnFiles.svelte";
  import { SHOWN_WAKE_EVENTS, watchWake, watchWakeEvents } from "$lib/watch-wake";

  let {
    item,
    runningTools,
    onOpenBranch = null,
    annotation,
    machineId = store.open?.machineId,
    threadId = store.open?.id,
    agentId,
    changedFiles,
    copyAnswer = null,
    revealPrompt = 0,
    onRevealPrompt,
  }: {
    item: ConversationItem;
    runningTools: RunningTool[];
    annotation?: MessageAnnotation;
    machineId?: string;
    threadId?: string;
    agentId?: string;
    changedFiles?: TurnFilesData;
    /** Set on a finished turn's final answer only (`TurnPresentation.terminal`): the text its Copy takes. */
    copyAnswer?: (() => string) | null;
    revealPrompt?: number;
    onRevealPrompt?: () => void;
    /** Open the branch decision in the dock; never branch from the timeline. */
    onOpenBranch?: (() => void) | null;
  } = $props();

  const PROMPT_STATE_LABEL: Record<Exclude<PromptState, "sent">, string> = {
    pending: "Sending",
    delivering: "Delivering",
    cancelled: "Cancelled before it was delivered",
    unknown: "May not have been delivered",
    failed: "Couldn't send",
  };
  const RECEIPT_LABEL: Record<NonNullable<MessageAnnotation["receipt"]>, string> = {
    sending: "Sending", delivered: "Delivered", queued: "Waiting to be received", partial: "Only some recipients received this",
    failed: "Couldn't deliver", unknown: "May not have been delivered", saved: "Saved",
  };

  // Disclosure state lives in the conversation, keyed by item id, so a row
  // unmounted by windowing (or regrouped into an exchange) reopens as the
  // reader left it.
  const timeline = timelineState();
  const opened = (kind: string) => timeline.open.has(`${kind}:${item.id}`);
  function setOpen(kind: string, value: boolean) {
    if (value) timeline.open.add(`${kind}:${item.id}`);
    else timeline.open.delete(`${kind}:${item.id}`);
  }
  const promptText = $derived(item.body.kind === "prompt" || item.body.kind === "user_message" ? item.body.text : "");
  const promptFolded = $derived(longPrompt(promptText) && !opened("prompt"));
  $effect(() => { if (revealPrompt) { setOpen("prompt", true); onRevealPrompt?.(); } });
  let copyStatus = $state<"idle" | "copied" | "failed">("idle");
  async function copy(text: string) {
    try { await navigator.clipboard.writeText(text); copyStatus = "copied"; }
    catch { copyStatus = "failed"; }
  }
  let preview = $state<{ src: string; name: string } | null>(null);
  let imageDialog: HTMLDialogElement;
  let assistantText = $state<HTMLDivElement>();

  // An open preview keeps its row mounted even if the reader scrolls away.
  $effect(() => {
    if (!preview) return;
    imageDialog.showModal();
    holdRow(timeline, imageDialog, true);
    const dialog = imageDialog;
    return () => holdRow(timeline, dialog, false);
  });
  // T3's resolveAssistantMessageCopyState: Copy only when there is text to copy (an image-only answer has none).
  const answerCopy = $derived(copyAnswer ? copyAnswer().trim() : "");

  // Per-message usage comes from the Gateway ledger, joined on the upstream response id.
  // A mounted footer subscribes to its row: lookups are batched per thread, refetched when the
  // thread's live totals change (the last row keeps rendering meanwhile) and dropped on unmount.
  // Only a final answer shows its model and cost (T3's terminal meta row); intermediate prose subscribes to nothing.
  const responseId = $derived(item.body.kind === "assistant" && !item.presentation && copyAnswer ? item.body.response_id ?? null : null);
  $effect(() => {
    if (!responseId || !machineId || !threadId) return;
    return gatewayFor(machineId).track(threadId, responseId);
  });
  const messageBilling = $derived(responseId && machineId && threadId ? gatewayFor(machineId).message(threadId, responseId) ?? null : null);
  const messageUsage = $derived(messageBilling?.totals ?? null);
  const messageCost = $derived(messageBilling ? messageCostLabel(messageBilling) : null);
  // money() has no partial mark, so a partial price says so in the tooltip and in text screen readers always reach.
  const messageCostNote = $derived(messageBilling ? partialCostNote(messageBilling.included ? messageBilling.totals.subscription_value_usd : messageBilling.totals.api_charges_usd) : null);
  const messageCostDetail = $derived(messageUsage ? [`${tokens(messageUsage.input)} in · ${tokens(messageUsage.output)} out`, messageCostNote].filter(Boolean).join("\n") : "");
</script>

{#if item.presentation && item.body.kind === "assistant"}
  <article class="child-document" class:report={item.presentation === "report"} aria-label={item.presentation === "brief" ? "Brief" : "Report"}>
    <header><Icon name={item.presentation === "brief" ? "book-open" : "check"} size={15} /><strong>{item.presentation === "brief" ? "Brief" : "Report"}</strong></header>
    {#each item.body.blocks as block}{#if block.type === "text"}{#if item.presentation === "report"}<SubagentReport source={block.text} />{:else}<Markdown source={block.text} message />{/if}{/if}{/each}
  </article>
{:else if item.body.kind === "prompt" && watchWake(item.body)}
  <!-- Noli woke the agent for a forge watch: a read-only system row, never the human's bubble or the agent's envelope. -->
  {@const events = watchWakeEvents(watchWake(item.body)!)}
  {@const more = opened("watch-wake") ? 0 : Math.max(0, events.length - SHOWN_WAKE_EVENTS)}
  {@const outcome = item.body.state === "failed" || item.body.state === "unknown" || item.body.state === "cancelled" ? PROMPT_STATE_LABEL[item.body.state] : null}
  <div class="divider watch-wake" role="note" aria-label="Forge watch update">
    <span class="line"></span>
    <span class="divider-label">
      <Icon name="radio" size={12} /><strong>Forge watch</strong>
      <span class="detail">·&nbsp;{#each more ? events.slice(0, SHOWN_WAKE_EVENTS) : events as event, index (index)}{#if index > 0}{"; "}{/if}{#if event.link}<a href={event.link} onclick={(click) => { click.preventDefault(); void store.openLink(event.link!); }}>{event.text}</a>{:else}{event.text}{/if}{:else}update{/each}{#if events.length > SHOWN_WAKE_EVENTS}{"; "}<button class="wake-more" type="button" aria-expanded={!more} onclick={() => setOpen("watch-wake", !!more)}>{more ? `${more} more` : "show less"}</button>{/if}{#if outcome}&nbsp;· {outcome}{/if}</span>
    </span>
    <span class="line"></span>
  </div>
{:else if item.body.kind === "prompt"}
  {@const body = item.body}
  {@const delivery = deliveryLabel(body.delivery, body.state)}
  {@const cancellable = store.canCancelPending(item) && !(store.pendingChat?.setup && store.pendingChat.setup.sendId === item.turn_id)}
  <div class="row user">
    <div class="user-message">
      {#if body.delivery !== "prompt"}
        <!-- Focusable marker, not an action: keyboard users need its tooltip. -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <span class="delivery-marker" tabindex="0" data-tooltip={delivery}>
          {#if body.delivery === "steer"}<svg viewBox="0 0 24 24" width="12" height="12" aria-hidden="true"><path d="M5 20v-9a4 4 0 0 1 4-4h11m-5-5 5 5-5 5" /></svg>{:else}<svg viewBox="0 0 24 24" width="12" height="12" aria-hidden="true"><path d="M3 6h12M3 12h12M3 18h8M18 15v6M15 18h6" /></svg>{/if}{body.delivery === "steer" ? "Steer" : "Follow-up"}<span class="visually-hidden">: {delivery}</span>
        </span>
      {/if}
      <div class="bubble" class:failed={body.state === "failed"} class:pending={body.state === "pending" || body.state === "delivering"} aria-busy={body.state === "pending" || body.state === "delivering"}>
        {#if body.images && body.images.length > 0}
          <div class="prompt-images">
            {#each body.images as image, index (index)}
              <button class="image-thumbnail" type="button" aria-label={`View ${image.name}`} data-tooltip={image.name}
                onclick={() => { preview = { src: imageUrl(image), name: image.name }; }}><img src={imageUrl(image)} alt={image.name} /></button>
            {/each}
          </div>
        {/if}
        <div class="bubble-text" class:prompt-folded={promptFolded}><Markdown source={body.text} message /></div>
        {#if longPrompt(body.text)}<button class="prompt-disclosure" type="button" aria-expanded={!promptFolded} onclick={() => setOpen("prompt", promptFolded)}>{promptFolded ? "Show full message" : "Show less"}</button>{/if}
      </div>
      {#if body.error}
        <ProviderError id={item.id} error={body.error} {machineId} {threadId} />
      {/if}
      <!-- Outside the bubble, revealed on hover or focus; a state that needs the reader keeps it shown. -->
      <div class="message-meta" class:attention={body.state !== "sent" || cancellable}>
        <span class="time" data-tooltip={new Date(item.created_ms).toLocaleString()}>{clockTime(item.created_ms)}</span>
        <button class="meta-action" type="button" aria-label="Copy full message" data-tooltip={copyStatus === "copied" ? "Copied" : copyStatus === "failed" ? "Copy failed, try again" : "Copy full message"} onclick={() => copy(promptText)}><svg width="12" height="12" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="1.5" /><path d="M10.5 5.5v-2a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2" /></svg></button>
        {#if onOpenBranch}
          <a class="meta-action" href="#branch-thread" data-tooltip="Open branch action" aria-label="Open branch action" onclick={(event) => { event.preventDefault(); onOpenBranch?.(); }}><Icon name="branch" size={12} /></a>
        {/if}
        {#if body.state !== "sent"}<StatusGlyph status={promptStatus(body.state)} label={PROMPT_STATE_LABEL[body.state]} />{/if}
        {#if cancellable}
          <button class="cancel-pending" type="button" aria-label="Cancel pending message" data-tooltip="Cancel before it's delivered" onclick={() => store.cancelPending(item)}><Icon name="x" size={12} /><span>Cancel</span></button>
        {/if}
      </div>
    </div>
  </div>
{:else if item.body.kind === "user_message"}
  {@const receipt = annotation?.receipt}
  {@const receiptAttention = !!receipt && receipt !== "delivered" && receipt !== "saved"}
  <div class="row user">
    <div class="user-message">
      {#if annotation}<div class="origin-label">{annotation.label}</div>{/if}
      <div class="bubble">
        <div class="bubble-text" class:prompt-folded={promptFolded}><Markdown source={item.body.text} message /></div>
        {#if longPrompt(item.body.text)}<button class="prompt-disclosure" type="button" aria-expanded={!promptFolded} onclick={() => setOpen("prompt", promptFolded)}>{promptFolded ? "Show full message" : "Show less"}</button>{/if}
      </div>
      <div class="message-meta" class:attention={receiptAttention}>
        <span class="time" data-tooltip={new Date(item.created_ms).toLocaleString()}>{clockTime(item.created_ms)}</span>
        <button class="meta-action" type="button" aria-label="Copy full message" data-tooltip={copyStatus === "copied" ? "Copied" : copyStatus === "failed" ? "Copy failed, try again" : "Copy full message"} onclick={() => copy(promptText)}><svg width="12" height="12" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="1.5" /><path d="M10.5 5.5v-2a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2" /></svg></button>
        {#if onOpenBranch}
          <a class="meta-action" href="#branch-thread" data-tooltip="Open branch action" aria-label="Open branch action" onclick={(event) => { event.preventDefault(); onOpenBranch?.(); }}><Icon name="branch" size={12} /></a>
        {/if}
        <!-- The live region announces every receipt change (sending → delivered); a glyph shows only one that needs the reader. -->
        {#if receipt}<span class="visually-hidden" role="status">{RECEIPT_LABEL[receipt]}</span>{#if receiptAttention}<StatusGlyph status={receiptStatus(receipt)} label={RECEIPT_LABEL[receipt]} />{/if}{/if}
      </div>
    </div>
  </div>
{:else if item.body.kind === "assistant"}
  {@const body = item.body}
  <div class="row assistant" class:aborted={body.aborted} class:note-row={annotation?.kind === "note"} class:directed-message={annotation?.kind === "communication"} class:outgoing-message={annotation?.exchange?.from === "@current" || annotation?.exchange?.from === item.conversationContext?.agentId}>
    <div class="blocks">
      {#if annotation}
        <div class="message-annotation" class:internal-note={annotation.kind === "note"}>
          <span>{annotation.label}</span>
          {#if annotation.receipt}<span class="visually-hidden" role="status">{RECEIPT_LABEL[annotation.receipt]}</span><StatusGlyph status={receiptStatus(annotation.receipt)} label={RECEIPT_LABEL[annotation.receipt]} />{/if}
        </div>
      {/if}
      <div bind:this={assistantText}>
        {#each body.blocks as block, i (i)}
          {#if block.type === "text"}
            <Markdown source={block.text} message />
          {:else if block.type === "image"}
            {@const src = `data:${block.mime_type};base64,${block.data}`}
            <button class="image-thumbnail assistant-image" type="button" aria-label="View assistant image" data-tooltip="View assistant image"
              onclick={() => { preview = { src, name: "Assistant image" }; }}><img {src} alt="Assistant attachment" /></button>
          {/if}
        {/each}
      </div>
      <SelectionContext host={assistantText} kind="quote" label="Assistant quotation" source={{ machineId, threadId, agentId, itemId: item.id }} />
      {#if annotation?.detail}
        <details class="receipt-details" bind:open={() => opened("receipt"), (value) => setOpen("receipt", value)}><summary>Delivery details</summary><pre>{annotation.detail}</pre></details>
      {/if}
      {#if body.aborted}
        <div class="interruption">You stopped the agent</div>
      {/if}
      {#if copyAnswer}
        <!-- T3's terminal meta row: Copy and time, then the model and cost; revealed on hover or focus. -->
        <div class="message-meta answer-meta">
          {#if answerCopy}<button class="meta-action" type="button" aria-label="Copy response" data-tooltip={copyStatus === "copied" ? "Copied" : copyStatus === "failed" ? "Copy failed, try again" : "Copy response"} onclick={() => copy(answerCopy)}><svg width="12" height="12" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="1.5" /><path d="M10.5 5.5v-2a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2" /></svg></button>{/if}
          <span class="time" data-tooltip={new Date(item.created_ms).toLocaleString()}>{clockTime(item.created_ms)}</span>
          {#if body.model}<span class="answer-detail mono">{body.model}</span>{/if}
          {#if messageUsage && messageCost}<span class="message-cost" data-tooltip={messageCostDetail}>{messageCost}{#if messageCostNote}<span class="visually-hidden">. {messageCostNote}</span>{/if}</span>{/if}
        </div>
      {/if}
      {#if changedFiles}<TurnFiles files={changedFiles} id={item.id} />{/if}
    </div>
  </div>
{:else if item.body.kind === "compaction"}
  {@const body = item.body}
  <!-- T3's compaction divider; its summary sits behind it. -->
  <div class="divider">
    <span class="line"></span>
    {#if body.summary}
      <button class="divider-label" type="button" aria-expanded={opened("summary")} data-tooltip={opened("summary") ? "Hide the summary" : "Show the summary"} onclick={() => setOpen("summary", !opened("summary"))}>
        <Icon name="minimize" size={12} />{compactionLabel(body.tokens_before)}<span class="caret" aria-hidden="true"><Icon name="chevron" size={12} /></span>
      </button>
    {:else}
      <span class="divider-label"><Icon name="minimize" size={12} />{compactionLabel(body.tokens_before)}</span>
    {/if}
    <span class="line"></span>
  </div>
  {#if body.summary && opened("summary")}
    <div class="row aside"><div class="compaction-summary"><Markdown source={body.summary} /></div></div>
  {/if}
{:else if item.body.kind === "marker"}
  <div class="divider"><span class="line"></span><span class="divider-label">{markerLabel(item.body.text)}</span><span class="line"></span></div>
{:else if item.body.kind === "task_snapshot"}
  <div class="row aside"><TaskSnapshotDiff change={item.body.change} open={opened("task-snapshot")} onOpenChange={(value) => setOpen("task-snapshot", value)} /></div>
{:else if item.body.kind === "input"}
  <div class="row aside"><InputCard body={item.body} /></div>
{:else if item.body.kind === "attachment"}
  <div class="row aside">
    <AttachmentCard body={item.body} machineId={machineId ?? null} threadId={threadId ?? null} />
  </div>
{:else if item.body.kind === "turn_ended"}
  {@const body = item.body}
  {#if body.end === "interrupted"}
    <div class="divider interrupted">
      <span class="line"></span>
      <span class="divider-label"><Icon name="x" size={12} /><strong>Run interrupted</strong> <span class="detail">·&nbsp;{interruptDetail(body.error)}</span></span>
      <span class="line"></span>
    </div>
    {#if body.error && body.error !== "Interrupted by user"}
      <!-- The full diagnostic stays reachable from the keyboard, beside the divider's one-line cause. -->
      <div class="row aside"><ProviderError id={item.id} error={body.error} retryable={body.retryable} {machineId} {threadId} detailsOnly /></div>
    {/if}
  {:else if body.end === "failed"}
    <div class="row aside">
      <ProviderError id={item.id} error={body.error || "The agent stopped with an error"} retryable={body.retryable} {machineId} {threadId} />
    </div>
  {/if}
{:else if item.body.kind === "unrecognized"}
  <div class="marker">Noli can't show this item yet: <span class="mono">{item.body.native_kind}</span></div>
{/if}

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
<dialog bind:this={imageDialog} class="image-preview" aria-label="Image preview" onclose={() => { preview = null; }}
  onclick={(event) => { if (event.target === imageDialog) imageDialog.close(); }}>
  {#if preview}
    <header>
      <span data-tooltip={preview.name}>{preview.name}</span>
      <button type="button" aria-label="Close image preview" onclick={() => imageDialog.close()}><Icon name="x" size={18} /></button>
    </header>
    <img src={preview.src} alt={preview.name} />
  {/if}
</dialog>

<style>
  .message-annotation { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; color: var(--muted); font-size: var(--fs-xs); }
  .internal-note { color: var(--faint); }
  .note-row .blocks { border-left: 2px solid var(--border); padding-left: 14px; color: var(--text-2); }
  .note-row .internal-note { color: var(--muted); font-style: italic; }
  .origin-label { color: var(--muted); font-size: var(--fs-xs); margin-bottom: 6px; }
  .receipt-details { font-size: var(--fs-xs); color: var(--muted); }
  .receipt-details summary { cursor: pointer; }
  .receipt-details pre { white-space: pre-wrap; overflow-wrap: anywhere; margin: 8px 0 0; }
  .prompt-images { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 8px; }
  .image-thumbnail img { max-width: 240px; max-height: 180px; object-fit: contain; border-radius: var(--radius); }
  .image-thumbnail { display: flex; padding: 0; border: 0; background: none; cursor: zoom-in; border-radius: var(--radius); }
  .image-thumbnail:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  .assistant-image { max-width: 100%; margin: 8px 0; }
  .assistant-image img { max-width: min(240px, 100%); }
  .image-preview { max-width: calc(100vw - 32px); max-height: calc(100dvh - 32px); padding: 12px; border: 1px solid var(--border-strong); border-radius: var(--radius); background: var(--panel); color: var(--text); box-shadow: 0 16px 64px #0008; }
  .image-preview::backdrop { background: #000b; }
  .image-preview header { display: flex; align-items: center; justify-content: space-between; gap: 16px; margin-bottom: 12px; }
  .image-preview header span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: var(--fs-sm); }
  .image-preview header button { display: flex; align-items: center; justify-content: center; flex-shrink: 0; width: 32px; height: 32px; border: 0; border-radius: var(--radius); background: none; color: var(--muted); }
  .image-preview header button:hover { background: var(--panel-hover); color: var(--text); }
  .image-preview > img { display: block; max-width: 100%; max-height: calc(100dvh - 114px); object-fit: contain; margin: auto; }
  .row {
    display: flex;
    width: 100%;
  }
  .row.user {
    justify-content: flex-end;
  }
  .row.aside,
  .row.assistant {
    justify-content: flex-start;
  }
  /* T3's user message: one bubble style, the meta row outside it. */
  .user-message {
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: 4px;
    min-width: 0;
    max-width: 80%;
  }
  .bubble {
    min-width: 0;
    max-width: 100%;
    padding: 12px;
    border-radius: 16px;
    background: var(--user-bubble);
    color: var(--user-bubble-text);
  }
  .bubble.pending {
    opacity: 0.75;
  }
  .bubble.failed {
    box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--bad) 60%, transparent);
  }
  .bubble-text {
    min-width: 0;
    overflow-wrap: anywhere;
    font-size: 14px;
    line-height: 1.6;
  }
  .bubble-text :global(pre),
  .bubble-text :global(code) {
    color: var(--text);
  }
  .delivery-marker {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    margin-right: 4px;
    border-radius: var(--radius-sm);
    color: var(--muted);
    font-size: var(--fs-sm);
    line-height: 1;
  }
  .delivery-marker svg {
    fill: none;
    stroke: currentColor;
    stroke-width: 2;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .delivery-marker:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .message-meta {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 6px;
    min-height: 24px;
    margin-right: 4px;
    color: var(--muted);
    font-size: var(--fs-sm);
    font-variant-numeric: tabular-nums;
  }
  .answer-meta {
    justify-content: flex-start;
    margin: -2px 0 0;
  }
  .message-meta :global(.status-glyph), .message-annotation :global(.status-glyph) { margin-left: 0; }
  /* Revealed where a pointer can hover; always shown on touch. It stays in the
     tab order while transparent, so focusing an action reveals the row. */
  @media (hover: hover) {
    .message-meta:not(.attention) { opacity: 0; transition: opacity 200ms ease; }
    .user-message:hover .message-meta,
    .user-message:focus-within .message-meta,
    .row.assistant:hover .answer-meta,
    .row.assistant:focus-within .answer-meta { opacity: 1; }
  }
  @media (prefers-reduced-motion: reduce) {
    .message-meta { transition: none !important; }
  }
  .meta-action { display: inline-flex; align-items: center; justify-content: center; width: 24px; height: 24px; padding: 0; border: 0; border-radius: var(--radius); background: none; color: var(--muted); cursor: pointer; }
  .meta-action:hover { background: var(--panel-hover); color: var(--text); }
  .meta-action:focus-visible, .prompt-disclosure:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .cancel-pending { display: inline-flex; align-items: center; gap: 3px; min-height: 24px; padding: 2px 5px; border: 0; border-radius: 4px; background: transparent; color: inherit; font: inherit; font-size: var(--fs-xs); }
  .cancel-pending:hover { background: var(--panel-hover); }
  .cancel-pending:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .answer-detail, .message-cost { color: var(--faint); font-size: var(--fs-xs); }
  .blocks {
    display: flex;
    flex-direction: column;
    gap: 8px;
    width: 100%;
    min-width: 0;
  }
  /* T3's assistant prose size. */
  .row.assistant .blocks {
    font-size: 14px;
  }
  .aborted .blocks :global(.md) {
    opacity: 0.8;
  }
  .interruption {
    font-size: var(--fs-xs);
    color: var(--muted);
    padding: 2px 0;
  }
  /* T3's system divider: a centred label between hairlines. */
  .divider {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 0;
    color: var(--muted);
    font-size: var(--fs-sm);
  }
  .line {
    flex: 1;
    height: 1px;
    background: color-mix(in srgb, var(--border) 70%, transparent);
  }
  .divider-label {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    max-width: 80%;
    padding: 0;
    border: 0;
    border-radius: var(--radius-sm);
    background: none;
    color: inherit;
    font: inherit;
  }
  button.divider-label { cursor: pointer; }
  button.divider-label:hover { color: var(--text); }
  button.divider-label:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  .divider-label .caret { display: inline-flex; transform: rotate(-90deg); transition: transform 200ms ease; }
  .divider-label[aria-expanded="true"] .caret { transform: none; }
  .divider.interrupted { color: var(--bad); }
  .divider-label strong { font-weight: 500; }
  .watch-wake .detail a { color: inherit; text-decoration: underline; text-underline-offset: 2px; }
  .watch-wake .detail a:hover { color: var(--text); }
  .divider-label .detail { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; opacity: 0.7; }
  /* A coalesced wake wraps so every run link stays reachable. */
  .watch-wake .divider-label .detail { white-space: normal; }
  .watch-wake .divider-label strong { white-space: nowrap; }
  .wake-more { padding: 0; border: 0; background: none; color: inherit; font: inherit; text-decoration: underline; text-underline-offset: 2px; cursor: pointer; }
  .wake-more:hover { color: var(--text); }
  @media (prefers-reduced-motion: reduce) { .divider-label .caret { transition: none; } }
  .compaction-summary {
    width: 100%;
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  .marker {
    text-align: center;
    font-size: var(--fs-xs);
    color: var(--faint);
    padding: 2px 0;
  }
  .child-document { border: 1px solid var(--border); border-radius: 12px; padding: 16px 18px; background: color-mix(in srgb, var(--panel) 65%, transparent); }
  .child-document.report { border-color: color-mix(in srgb, var(--accent) 30%, var(--border)); background: color-mix(in srgb, var(--accent) 4%, var(--bg)); }
  .child-document header { display: flex; align-items: center; gap: 7px; margin-bottom: 12px; color: var(--muted); font-size: var(--fs-xs); }
  .child-document strong { color: var(--text); text-transform: uppercase; letter-spacing: .08em; font-size: 10px; }
  .directed-message { padding: 12px 16px; border-left: 2px solid var(--info); border-radius: 0 9px 9px 0; background: color-mix(in srgb, var(--info) 5%, var(--bg)); }
  .directed-message.outgoing-message { border-left-color: var(--accent); background: color-mix(in srgb, var(--accent) 4%, var(--bg)); }
  .prompt-folded { max-height: 176px; overflow: hidden; mask-image: linear-gradient(to bottom, black 148px, transparent 176px); }
  .prompt-disclosure { display: block; padding: 6px 0; border: 0; background: none; color: var(--text-2); font-size: var(--fs-xs); cursor: pointer; }
</style>
