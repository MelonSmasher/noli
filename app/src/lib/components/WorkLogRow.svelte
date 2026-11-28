<script lang="ts">
  import type { Snippet } from "svelte";
  import { STATUS_TEXT, type StatusKind } from "@melonsmasher/noli-presentation/timeline";
  import Icon from "./Icon.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";
  import { clockTime } from "$lib/format";
  import { liveMotion } from "$lib/live-motion";
  import { surfaceVisibility } from "$lib/surface";

  // T3's work-log row (WorkLog.tsx `WorkLogLine`, noli#338 spec 3.4): the one primitive for
  // single tool rows, group headers, entries in an open group and the live row. A 24 px icon
  // slot, a muted 14 px label that truncates, then an attention status only (a done row
  // shows nothing), the time on hover and a 12 px chevron kept invisible when the row
  // can't open. No box; the body, when open, follows indented to the label.
  let { icon, label, text, status = null, statusLabel = "", statusText, time = null, expanded = false, ontoggle, live = false, tone = null, ariaLabel, tooltip, children }: {
    icon: Snippet;
    label: string;
    /** Replaces the plain label, e.g. an answered question followed by its answer. */
    text?: Snippet;
    status?: StatusKind | null;
    statusLabel?: string;
    /** How the accessible name states the attention status; the status's own word by default. */
    statusText?: string;
    time?: number | null;
    expanded?: boolean;
    /** Present when the row opens; the caret is hidden otherwise. */
    ontoggle?: () => void;
    /** The one live row: the label shimmers. */
    live?: boolean;
    tone?: "bad" | "warn" | null;
    ariaLabel?: string;
    tooltip?: string;
    children?: Snippet;
  } = $props();
  const visible = surfaceVisibility();
  const attention = $derived(status && status !== "done" ? status : null);
  // The visible label is T3's alone; the accessible name adds the state the mark shows ("…, failed").
  const name = $derived(`${ariaLabel ?? label}${attention ? `, ${statusText ?? STATUS_TEXT[attention].toLowerCase()}` : ""}`);
</script>

<div class="work-row" class:open={expanded} data-tone={tone}>
  <svelte:element this={ontoggle ? "button" : "div"} class="activity-head" role={ontoggle ? undefined : "group"} type={ontoggle ? "button" : undefined} aria-expanded={ontoggle ? expanded : undefined} aria-label={name} onclick={ontoggle}>
    <span class="activity-icon" data-tooltip={tooltip}>{@render icon()}</span>
    <span class="activity-label">
      {#if text}{@render text()}
      {:else if live}<span class="text shimmer" use:liveMotion={visible}>{label}</span>
      {:else}<span class="text">{label}</span>{/if}
    </span>
    {#if attention}<StatusGlyph status={attention} label={statusLabel || label} />{/if}
    {#if time !== null}<time class="activity-time" datetime={new Date(time).toISOString()}>{clockTime(time)}</time>{/if}
    <span class="activity-caret" class:hidden={!ontoggle} aria-hidden="true"><Icon name="chevron" size={12} /></span>
  </svelte:element>
  {#if expanded && children}<div class="work-body">{@render children()}</div>{/if}
</div>

<style>
  .work-row { min-width: 0; font-size: 14px; line-height: 1.6; }
  .activity-head { border-radius: 6px; background: transparent; text-align: left; color: var(--muted); font: inherit; }
  button.activity-head { cursor: pointer; }
  button.activity-head:hover { color: var(--text-2); }
  button.activity-head:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .activity-icon { color: var(--muted); }
  .text { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .activity-caret { color: var(--muted); opacity: .7; transform: rotate(-90deg); transition: transform 200ms ease; }
  .open > .activity-head > .activity-caret { transform: rotate(0deg); }
  .activity-caret.hidden { visibility: hidden; }
  [data-tone="bad"] > .activity-head, [data-tone="bad"] > .activity-head .activity-icon { color: var(--bad); }
  [data-tone="bad"] > .activity-head .text { font-weight: 500; }
  [data-tone="warn"] > .activity-head, [data-tone="warn"] > .activity-head .activity-icon { color: var(--warn); }
  /* Details and an open group's entries start at the label column: the 2 px row padding, the
     24 px icon slot and the 6 px gap, less a nested row's own 2 px padding, which keeps its caret in line. */
  .work-body { padding: 2px 0 6px 30px; min-width: 0; overflow-wrap: anywhere; }
  @media (prefers-reduced-motion: reduce) { .activity-caret { transition: none; } }
</style>
