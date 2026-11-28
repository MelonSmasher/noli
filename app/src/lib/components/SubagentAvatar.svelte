<script lang="ts" module>
  import { type AgentStatus, agentStatus } from "@melonsmasher/noli-presentation/timeline";
  // Every status has its own shape as well as its own colour, so the eight
  // states stay distinct without colour vision and under forced colours.
  export { statusGlyph };
  function hue(name: string): number {
    let h = 0;
    for (let i = 0; i < name.length; i++) h = (h * 31 + name.charCodeAt(i)) >>> 0;
    return h % 360;
  }
</script>

<script lang="ts">
  import type { SubagentInfo } from "@melonsmasher/noli-contracts";
  import { subagents } from "$lib/subagents.svelte";
  import Icon from "./Icon.svelte";

  // `status` null hides the glyph (timeline rows show state in their StatusGlyph); undefined derives it.
  let { agent, size = 26, status }: { agent: SubagentInfo; size?: number; status?: AgentStatus | null } = $props();
  const shown = $derived(status === undefined ? agentStatus(agent, subagents.rootLive) : status);
  const initial = $derived(agent.agent.trim().charAt(0).toUpperCase());
  const tone = $derived(hue(agent.agent.trim().toLowerCase() || agent.id));
  const glyphSize = $derived(Math.max(9, Math.round(size * 0.44)));
</script>

{#snippet statusGlyph(status: AgentStatus, px: number)}
  <svg class="glyph {status}" viewBox="0 0 12 12" width={px} height={px} aria-hidden="true">
    {#if status === "working"}
      <circle class="pulse" cx="6" cy="6" r="5" fill="currentColor" /><circle cx="6" cy="6" r="2.4" fill="currentColor" />
    {:else if status === "waiting_user"}
      <circle cx="6" cy="6" r="5" fill="currentColor" /><path d="M6 3.2v3.3M6 8.6v.3" stroke="var(--bg)" stroke-width="1.6" stroke-linecap="round" />
    {:else if status === "waiting_work"}
      <circle cx="6" cy="6" r="4.2" fill="none" stroke="currentColor" stroke-width="1.6" /><path d="M6 3.8V6l1.6 1.2" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
    {:else if status === "queued"}
      <circle cx="6" cy="6" r="4.2" fill="none" stroke="currentColor" stroke-width="1.6" stroke-dasharray="2.2 1.8" stroke-linecap="round" />
    {:else if status === "done"}
      <circle cx="6" cy="6" r="5" fill="currentColor" /><path d="m3.6 6.2 1.7 1.7 3.2-3.6" fill="none" stroke="var(--bg)" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
    {:else if status === "failed"}
      <circle cx="6" cy="6" r="5" fill="currentColor" /><path d="m4 4 4 4M8 4l-4 4" stroke="var(--bg)" stroke-width="1.6" stroke-linecap="round" />
    {:else if status === "stopped"}
      <rect x="1.5" y="1.5" width="9" height="9" rx="2" fill="currentColor" />
    {:else}
      <circle cx="6" cy="6" r="4.2" fill="none" stroke="currentColor" stroke-width="1.4" stroke-dasharray="1.2 1.6" stroke-linecap="round" /><circle cx="6" cy="6" r="1.3" fill="currentColor" />
    {/if}
  </svg>
{/snippet}

<span class="avatar" style:--size="{size}px" style:--tone={tone} aria-hidden="true">
  {#if agent.kind === "advisor"}<Icon name="brain" size={Math.round(size * 0.58)} />
  {:else if initial}<span class="initial">{initial}</span>
  {:else}<Icon name="ghost" size={Math.round(size * 0.58)} />{/if}
  {#if shown}<span class="badge">{@render statusGlyph(shown, glyphSize)}</span>{/if}
</span>

<style>
  .avatar { position: relative; display: inline-grid; place-items: center; flex-shrink: 0; width: var(--size); height: var(--size); border-radius: 50%; background: color-mix(in srgb, hsl(var(--tone) 55% 55%) 18%, var(--panel-raised)); color: color-mix(in srgb, hsl(var(--tone) 60% 58%) 65%, var(--text)); box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--border-strong) 70%, transparent); }
  .initial { font: 600 calc(var(--size) * .46) / 1 var(--mono); letter-spacing: -.02em; }
  .badge { position: absolute; right: -2px; bottom: -2px; display: inline-grid; place-items: center; border-radius: 50%; background: var(--bg); padding: 1px; }
  .glyph { display: block; overflow: visible; }
  .glyph.working { color: var(--accent); }
  .glyph.waiting_user { color: var(--warn); }
  .glyph.waiting_work { color: var(--info); }
  .glyph.queued { color: var(--muted); }
  .glyph.done { color: var(--ok); }
  .glyph.failed { color: var(--bad); }
  .glyph.stopped { color: var(--faint); }
  .glyph.unknown { color: var(--faint); }
  .pulse { transform-box: fill-box; transform-origin: center; animation: subagent-pulse 1.8s ease-in-out infinite; }
  @keyframes subagent-pulse { 0%, 100% { opacity: .18; transform: scale(.7); } 50% { opacity: .5; transform: scale(1.15); } }
  @media (prefers-reduced-motion: reduce) { .pulse { animation: none; opacity: .3; transform: none; } }
  @media (forced-colors: active) { .avatar { forced-color-adjust: none; background: Canvas; color: CanvasText; box-shadow: 0 0 0 1px CanvasText; } .glyph { color: Highlight; } }
</style>
