<script lang="ts">
  import type { ForgeChangeEntry as ForgeEntry } from "@melonsmasher/noli-presentation/timeline";
  import { FORGE_PROVIDER_NAME, approvalPayloadFields, approvalText, forgeChange, repositoryIdentifier, resourceIdentifier, resourceLabel, type ForgeChange, type ForgeChangeReference } from "@melonsmasher/noli-presentation/forge";
  import Icon from "./Icon.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";
  import { forgeChip } from "$lib/forge-resources";
  import { store } from "$lib/store.svelte";
  import { timelineState } from "$lib/timeline-state";
  import { revealInputDock } from "$lib/input-dock";
  import { surfaceVisibility } from "$lib/surface";
  import { deadlineClock } from "$lib/deadline-clock.svelte";
  import { toasts } from "$lib/toasts.svelte";

  // One forge write in the chronological work log, as a read-only record.
  // Decisions are made in the message dock; a write awaiting one only points there.
  let { entry, machineId, threadId }: { entry: ForgeEntry; machineId?: string; threadId?: string } = $props();

  const opened = timelineState().open;

  // A timeline copy can outlive its approval window: expire it locally at its deadline,
  // with no timer while this conversation is hidden or nothing is pending.
  const clock = deadlineClock(surfaceVisibility(), () => entry.change.outcome === "awaiting" ? [view(entry).approval.binding.expires_ms] : []);

  function view(entry: ForgeEntry) {
    if (entry.item.body.kind !== "input" || entry.item.body.prompt.kind !== "forge_approval") throw new Error("A forge change row needs its forge approval input.");
    return entry.item.body.prompt.approval;
  }
  function shown(entry: ForgeEntry): ForgeChange {
    return entry.change.outcome === "awaiting" && view(entry).approval.binding.expires_ms <= clock.now && entry.item.body.kind === "input" ? forgeChange(entry.item.body, "expired")! : entry.change;
  }
  function open(event: MouseEvent, href: string) {
    event.preventDefault();
    void store.openLink(href);
  }
  /** Shows this exact operation in the message dock, or says why it cannot. */
  async function review(entry: ForgeEntry) {
    const operationId = view(entry).operation.identity.operation_id;
    const result = machineId && threadId && entry.item.body.kind === "input"
      ? await revealInputDock({ machineId, threadId, requestId: entry.item.body.request_id, operationId })
      : { ok: false as const, reason: "Open this thread to review the approval in its message dock." };
    if (!result.ok) toasts.push({ level: "info", message: result.reason });
  }
</script>

{#snippet chip(part: ForgeChangeReference, icon: string)}<svg viewBox="0 0 16 16" aria-hidden="true"><path d={icon} /></svg><span class="forge-link-kind">{resourceLabel(part.handle)}</span>{part.identifier}{/snippet}

{#snippet row(entry: ForgeEntry)}
  {@const change = shown(entry)}
  {@const operation = view(entry).operation}
  {@const detailsId = `forge-details-${entry.id}`}
  {@const expanded = opened.has(`forge:${entry.id}`)}
  <div class="change activity-head" data-forge-outcome={change.outcome} data-forge-provider={change.provider}>
    <span class="mark activity-icon" role="img" aria-label={FORGE_PROVIDER_NAME[change.provider]} data-tooltip={FORGE_PROVIDER_NAME[change.provider]}><Icon name={change.provider} size={16} /></span>
    <span class="label activity-label">
      <span class="sentence">
        {#each change.parts as part, index (index)}
          {#if typeof part === "string"}{part}{:else}{@const reference = forgeChip(part.handle)}{#if part.href}<a class="forge-link forge-{reference.kind}" href={part.href} aria-label={part.text} onclick={(event) => open(event, part.href!)}>{@render chip(part, reference.icon)}</a>{:else}<span class="forge-link forge-{reference.kind}">{@render chip(part, reference.icon)}</span>{/if}{/if}
        {/each}
      </span>
    </span>
    <!-- A pending write's glyph is its one action: show its decision in the message dock. A confirmed write shows no mark (noli#338). -->
    {#if change.status !== "done"}<StatusGlyph status={change.status} label={change.outcome === "awaiting" ? `${change.description}. Review it in the message dock` : change.description} onclick={change.outcome === "awaiting" ? () => void review(entry) : undefined} />{/if}
    <button class="more activity-caret" type="button" aria-expanded={expanded} aria-controls={expanded ? detailsId : undefined} aria-label={expanded ? "Hide change details" : "Show change details"} onclick={() => { if (expanded) opened.delete(`forge:${entry.id}`); else opened.add(`forge:${entry.id}`); }}><Icon name="chevron" size={12} /></button>
  </div>
  {#if expanded}
    <dl class="details" id={detailsId}>
      <dt>Account</dt><dd><bdi>{approvalText(operation.identity.actor.login)}</bdi></dd>
      <dt>Target</dt><dd><bdi>{resourceLabel(operation.identity.target)} {approvalText(resourceIdentifier(operation.identity.target))}</bdi><span class="secondary">{repositoryIdentifier(operation.identity.target.repository)}</span></dd>
      {#each approvalPayloadFields(operation.identity.payload, operation.identity.precondition) as field}
        <dt>{approvalText(field.label)}</dt>
        <dd>{#if field.values.length}<ul>{#each field.values as value}<li>{approvalText(value) || "(empty)"}</li>{/each}</ul>{:else}None{/if}</dd>
      {/each}
      <dt>Outcome</dt><dd>{change.description}</dd>
      {#if operation.detail && change.outcome !== "failed"}<dt>Forge detail</dt><dd>{approvalText(operation.detail)}</dd>{/if}
    </dl>
  {/if}
{/snippet}

{@render row(entry)}

<style>
  .change { border-radius: 6px; font-size: 14px; line-height: 1.6; color: var(--muted); }
  .mark { color: var(--text-2); }
  .label { color: var(--text-2); }
  .sentence { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .more { height: 20px; padding: 0; border: 0; border-radius: 6px; background: transparent; color: var(--faint); }
  .more:hover { background: var(--panel-hover); color: var(--text); }
  .more :global(svg) { opacity: .7; transition: transform 200ms ease; transform: rotate(-90deg); }
  .more[aria-expanded="true"] :global(svg) { transform: none; }
  .details { display: grid; grid-template-columns: minmax(0, 8em) minmax(0, 1fr); gap: 6px 12px; margin: 2px 2px 10px 32px; font-size: var(--fs-xs); color: var(--text-2); }
  .details dt { color: var(--muted); overflow-wrap: anywhere; }
  .details dd { margin: 0; min-width: 0; max-height: 12rem; overflow: auto; white-space: pre-wrap; overflow-wrap: anywhere; unicode-bidi: plaintext; }
  .details ul { list-style: none; margin: 0; padding: 0; }
  .secondary { display: block; color: var(--muted); }
  :is(a, button):focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  @media (max-width: 600px) { .details { grid-template-columns: minmax(0, 1fr); margin-left: 12px; } }
  @media (prefers-reduced-motion: reduce) { .more :global(svg) { transition: none; } }
</style>
