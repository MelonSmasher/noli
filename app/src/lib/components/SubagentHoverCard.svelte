<script lang="ts">
  import { untrack } from "svelte";
  import type { SubagentInfo } from "@melonsmasher/noli-contracts";
  import { subagents } from "$lib/subagents.svelte";
  import { agentStartMs, agentStatus, agentTitle, isActive, reportPreview, statusLabel } from "@melonsmasher/noli-presentation/timeline";
  import { compactNumber } from "@melonsmasher/noli-presentation/metrics";
  import SubagentAvatar, { statusGlyph } from "./SubagentAvatar.svelte";
  import SubagentElapsed from "./SubagentElapsed.svelte";
  import ThinkingEffort from "./ThinkingEffort.svelte";
  import { surfaceVisibility } from "$lib/surface";
  const visible = surfaceVisibility();

  // One detail surface for every row that names an agent. The owner sets
  // `anchor` while its row is hovered or focused; this component owns the
  // open delay, the dismissal rules and the geometry. It is a native popover,
  // so scrolling containers and overflow clipping never cut it off.
  const PREVIEW_CHARS = 280;
  let { agent, anchor, side = "top" }: { agent: SubagentInfo; anchor: HTMLElement | null; side?: "top" | "bottom" | "left" | "right" } = $props();
  const id = $props.id();
  let bubble = $state<HTMLDivElement | null>(null);
  let shown = $state(false);
  let overBubble = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let hideTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => { if (!visible()) hide(); });

  const status = $derived(agentStatus(agent, subagents.rootLive));
  const active = $derived(isActive(status));
  const report = $derived(subagents.report(agent.id));
  const preview = $derived.by(() => {
    const raw = (active ? null : reportPreview(report, PREVIEW_CHARS)) || agent.last_intent || agent.task || agent.description || "";
    const text = raw.replace(/\s+/g, " ").trim();
    return text.length > PREVIEW_CHARS ? `${text.slice(0, PREVIEW_CHARS - 1).trimEnd()}…` : text;
  });
  const parent = $derived(agent.parent_id ? subagents.all.find(row => row.id === agent.parent_id) ?? null : null);

  function place() {
    const el = bubble, target = anchor;
    if (!el || !target?.isConnected) return;
    const rect = target.getBoundingClientRect();
    const width = el.offsetWidth, height = el.offsetHeight;
    const gap = 8, margin = 8;
    let left: number, top: number;
    if (side === "left" || side === "right") {
      const fitsLeft = rect.left - width - gap >= margin;
      const fitsRight = rect.right + width + gap <= window.innerWidth - margin;
      left = side === "left" ? (fitsLeft || !fitsRight ? rect.left - width - gap : rect.right + gap) : (fitsRight || !fitsLeft ? rect.right + gap : rect.left - width - gap);
      top = rect.top + (rect.height - height) / 2;
    } else {
      const above = rect.top - height - gap;
      const below = rect.bottom + gap;
      top = side === "top" ? (above >= margin ? above : below) : (below + height <= window.innerHeight - margin ? below : above);
      left = rect.left;
    }
    el.style.left = `${Math.max(margin, Math.min(left, window.innerWidth - width - margin))}px`;
    el.style.top = `${Math.max(margin, Math.min(top, window.innerHeight - height - margin))}px`;
  }

  function show() {
    const el = bubble;
    if (!el || !anchor?.isConnected) return;
    if (!el.matches(":popover-open")) el.showPopover();
    shown = true;
    place();
  }
  function hide() {
    clearTimeout(timer); clearTimeout(hideTimer); timer = hideTimer = undefined;
    shown = false;
    if (bubble?.matches(":popover-open")) bubble.hidePopover();
  }

  $effect(() => {
    const target = anchor;
    clearTimeout(timer); clearTimeout(hideTimer); timer = hideTimer = undefined;
    if (!target) {
      hideTimer = setTimeout(() => { if (!overBubble) hide(); }, 120);
      return;
    }
    if (untrack(() => shown)) { place(); return; }
    timer = setTimeout(show, 320);
    return () => clearTimeout(timer);
  });
  // Visible details follow the agent while it changes; the bubble keeps its place.
  $effect(() => {
    if (!shown) return;
    void status; void preview; void agent.tool_count; void agent.context_tokens;
    const frame = requestAnimationFrame(place);
    return () => cancelAnimationFrame(frame);
  });
  $effect(() => {
    if (!shown) return;
    const dismiss = () => hide();
    const key = (event: KeyboardEvent) => { if (event.key === "Escape") hide(); };
    document.addEventListener("scroll", dismiss, true);
    document.addEventListener("pointerdown", dismiss, true);
    document.addEventListener("keydown", key, true);
    window.addEventListener("resize", dismiss);
    return () => {
      document.removeEventListener("scroll", dismiss, true);
      document.removeEventListener("pointerdown", dismiss, true);
      document.removeEventListener("keydown", key, true);
      window.removeEventListener("resize", dismiss);
    };
  });
  $effect(() => () => hide());
</script>

<div bind:this={bubble} {id} class="hover-card menu-surface" popover="manual" aria-hidden="true"
  onpointerenter={() => { overBubble = true; clearTimeout(hideTimer); }}
  onpointerleave={() => { overBubble = false; if (!anchor) hide(); }}>
  <header>
    <SubagentAvatar {agent} size={28} status={null} />
    <div class="heading">
      <strong>{agentTitle(agent)}</strong>
      <span class="who">{agent.agent}{#if parent} · from {parent.agent}{/if}</span>
    </div>
  </header>
  <div class="row model">
    {#if agent.model}<span class="model-name">{agent.model}</span>{:else}<span class="dim">Model not observed</span>{/if}
    {#if agent.effort}<ThinkingEffort level={agent.effort} compact /><span class="effort-label">{agent.effort}</span>{/if}
  </div>
  <div class="row status-row">
    <span class="status {status}">{@render statusGlyph(status, 11)}{statusLabel(status)}</span>
    <span class="timer"><SubagentElapsed start={agentStartMs(agent)} duration={agent.duration_ms} active={shown && active} /></span>
  </div>
  <dl class="metrics">
    <div><dt>Tools</dt><dd>{compactNumber(agent.tool_count)}</dd></div>
    {#if agent.context_tokens != null}<div><dt>Context</dt><dd>{compactNumber(agent.context_tokens)}</dd></div>{/if}
  </dl>
  {#if preview}<p class="preview" class:report={!active && !!report}>{preview}</p>{/if}
</div>

<style>
  .hover-card { position: fixed; inset: auto; margin: 0; width: 300px; max-width: calc(100vw - 16px); padding: 12px 13px; display: none; flex-direction: column; gap: 9px; font-size: var(--fs-sm); color: var(--text); overflow-wrap: anywhere; pointer-events: auto; }
  .hover-card:popover-open { display: flex; animation: hover-in 120ms ease-out; }
  @keyframes hover-in { from { opacity: 0; transform: translateY(2px); } }
  @media (prefers-reduced-motion: reduce) { .hover-card:popover-open { animation: none; } }
  header { display: flex; align-items: center; gap: 10px; min-width: 0; }
  .heading { display: flex; flex-direction: column; gap: 1px; min-width: 0; }
  .heading strong { font-size: var(--fs-md); font-weight: 600; line-height: 1.3; display: -webkit-box; -webkit-line-clamp: 2; line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; }
  .who { color: var(--muted); font-size: var(--fs-xs); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .row { display: flex; align-items: center; gap: 8px; min-width: 0; }
  .model { color: var(--text-2); }
  .model-name { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-family: var(--mono); font-size: var(--fs-xs); }
  .effort-label { color: var(--muted); font-size: var(--fs-xs); text-transform: capitalize; }
  .dim { color: var(--faint); }
  .status-row { justify-content: space-between; }
  .status { display: inline-flex; align-items: center; gap: 6px; font-weight: 500; }
  .status.working { color: var(--accent); }
  .status.waiting_user { color: var(--warn); }
  .status.waiting_work { color: var(--info); }
  .status.queued, .status.unknown, .status.stopped { color: var(--muted); }
  .status.done { color: var(--ok); }
  .status.failed { color: var(--bad); }
  .timer { color: var(--muted); font-family: var(--mono); font-size: var(--fs-xs); }
  .metrics { display: grid; grid-template-columns: repeat(auto-fit, minmax(58px, 1fr)); gap: 6px 10px; margin: 0; padding: 8px 0 0; border-top: 1px solid var(--border); }
  .metrics div { min-width: 0; }
  dt { color: var(--faint); font-size: 10px; letter-spacing: .04em; text-transform: uppercase; }
  dd { margin: 0; font: var(--fs-sm) var(--mono); font-variant-numeric: tabular-nums; color: var(--text-2); }
  .preview { margin: 0; padding-top: 8px; border-top: 1px solid var(--border); color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .preview.report { color: var(--text-2); }
</style>
