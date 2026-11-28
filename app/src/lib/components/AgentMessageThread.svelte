<script lang="ts">
  import { exchangeStatus, type AgentExchangeRow } from "@melonsmasher/noli-presentation/timeline";
  import TimelineItemView from "./TimelineItemView.svelte";
  import Icon from "./Icon.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";
  import { clockTime } from "$lib/format";
  import { timelineState } from "$lib/timeline-state";

  let { exchange, machineId, threadId, agentId }: { exchange: AgentExchangeRow; machineId?: string; threadId?: string; agentId?: string } = $props();
  // Messages (and their Markdown) exist only while the exchange is open.
  // Openness, and each message's delivery details, are kept in the
  // conversation's timeline state, so windowed remounts keep them.
  const timeline = timelineState();
  const open = $derived(timeline.open.has(exchange.id));
  const sending = $derived(exchange.messages.some(message => message.annotation?.receipt === "sending"));
  // One glyph for the exchange's receipts (#315), in words that say what needs the reader (#313).
  const glyph = $derived(exchangeStatus(exchange.messages.flatMap(message => message.annotation?.receipt ? [message.annotation.receipt] : [])));
  const preview = $derived.by(() => {
    const body = exchange.messages.at(-1)?.item.body;
    return body?.kind === "assistant" ? body.blocks.filter(block => block.type === "text").map(block => block.text).join(" ").replace(/\s+/g, " ").trim() : "";
  });
</script>

<details class="agent-exchange" bind:open={() => open, (value) => { if (value) timeline.open.add(exchange.id); else timeline.open.delete(exchange.id); }}>
  <summary class="activity-head">
    <span class="activity-icon"><Icon name="chat" size={16} /></span>
    <span class="activity-label">
      <span class="participants">{exchange.participants[0]} <span class="link">↔</span> {exchange.participants[1]}</span>
      <span class="count" aria-label={`${exchange.messages.length} messages`}>{exchange.messages.length}</span>
      <span class="preview" class:shimmer={sending}>{preview}</span>
    </span>
    <!-- Attention only (noli#338): a delivered exchange shows no mark. -->
    {#if glyph}<span class="visually-hidden" role="status">{glyph.label}</span>{#if glyph.status !== "done"}<StatusGlyph status={glyph.status} label={glyph.label} />{/if}{/if}
    <span class="caret activity-caret"><Icon name="chevron" size={12} /></span>
  </summary>
  {#if open}
    <div class="exchange-messages" role="list" aria-label={`${exchange.participants.join(" and ")} messages`}>
      {#each exchange.messages as message (message.id)}
        <div class="exchange-message" role="listitem">
          <span class="time">{clockTime(message.item.created_ms)}</span>
          <TimelineItemView item={message.item} annotation={message.annotation} runningTools={[]} {machineId} {threadId} {agentId} />
        </div>
      {/each}
    </div>
  {/if}
</details>

<style>
  .agent-exchange { min-width: 0; width: 100%; }
  summary { border-radius: 6px; cursor: pointer; list-style: none; font-size: 14px; line-height: 1.6; color: var(--muted); }
  summary::-webkit-details-marker { display: none; }
  summary:hover { color: var(--text-2); }
  summary:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .participants { color: var(--text-2); font-weight: 500; overflow-wrap: anywhere; }
  .link { color: var(--muted); padding: 0 3px; }
  .count { flex-shrink: 0; font: var(--fs-xs) var(--mono); background: var(--panel-raised); border-radius: 5px; padding: 2px 6px; }
  .preview { flex: 1; min-width: 0; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
  .caret { opacity: .7; transform: rotate(-90deg); transition: transform 200ms ease; }
  details[open] > summary .caret { transform: rotate(0deg); }
  .exchange-messages { margin: 4px 0 8px 19px; padding: 0 0 0 16px; border-left: 1px solid var(--border-strong); display: flex; flex-direction: column; }
  .exchange-message { position: relative; min-width: 0; padding: 16px 12px; border-bottom: 1px solid var(--border); overflow-wrap: anywhere; font-size: var(--fs-sm); }
  .exchange-message:last-child { border-bottom: 0; }
  .time { display: block; margin-bottom: 8px; color: var(--muted); font-size: var(--fs-xs); }
  @media (max-width: 600px) { .preview { display: none; } .exchange-messages { margin-left: 12px; padding-left: 7px; } .exchange-message { padding: 14px 5px; } }
  @media (prefers-reduced-motion: reduce) { .caret { transition: none; } }
</style>
