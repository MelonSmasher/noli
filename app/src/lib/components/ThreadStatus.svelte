<script lang="ts">
  import type { ThreadActivity } from "@melonsmasher/noli-contracts";
  import Icon from "./Icon.svelte";
  import OmpProgress from "./OmpProgress.svelte";

  let { activity, unread, attention, settled, offline = null, activeAgentCount = 0, agentsTooltip = "" }: { activity: ThreadActivity; unread: boolean; attention: boolean; settled: boolean; offline?: string | null; activeAgentCount?: number; agentsTooltip?: string } = $props();

  const working = $derived(activity === "running" || activity === "starting");
  /** The turn finished but queued input or background work can still start another. */
  const settling = $derived(activity === "settling");
  /** Settling clears the done colour and all outcome glow; unresolved problems
   *  and questions keep their colour. Read outcomes otherwise go grey. */
  const tone = $derived.by(() => {
    if (activity === "needs_input") return { color: "var(--warn)", text: "Waiting for input" };
    if (!unread) return { color: "var(--faint)", text: "Read" };
    if (activity === "failed" || attention) return { color: "var(--bad)", text: "Problem" };
    return settled ? { color: "var(--faint)", text: "Settled" } : { color: "var(--ok)", text: "Done" };
  });
</script>

{#if offline}
  <!-- The row's last known state stays visible; only the live glyph says its machine is away. -->
  <span class="status offline" role="img" aria-label="{offline} is offline" data-tooltip="{offline} is offline"><Icon name="cloud-off" size={15} /></span>
{:else if activity === "waiting"}
  <span class="status waiting" style:color="var(--muted)" role="img" aria-label="Waiting on background work" data-tooltip={activeAgentCount ? `Waiting on background work · ${activeAgentCount} active agents` : "Waiting on background work"}><Icon name="clock" size={18} /></span>
{:else if activeAgentCount > 0}
  <span class="status agents" role="img" aria-label={`${activeAgentCount} active agents`} data-tooltip={agentsTooltip}><span class="agent-ghost" aria-hidden="true"><Icon name="ghost" size={18} /></span><span class="agent-count">{activeAgentCount}</span></span>
{:else if settling}
  <span class="status settling" style:color={attention ? "var(--bad)" : undefined} role="img" aria-label={attention ? "Needs attention; background work still pending" : "Finishing: turn done, background work pending"} data-tooltip={attention ? "Needs attention · work pending" : "Background work pending"}>⋯</span>
{:else}
  <span
    class="status"
    data-animation-cadence="status"
    class:unread={!working && unread && !settled}
    style:color={working ? "var(--accent)" : tone.color}
    role="img"
    aria-label={working ? (activity === "starting" ? "Starting" : "Running") : tone.text}
    data-tooltip={working ? (activity === "starting" ? "Starting" : "Running") : tone.text}
  >
    <OmpProgress active={working} color="currentColor" />
  </span>
{/if}

<style>
  .status {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    width: 24px;
    height: 24px;
    font-size: 18px;
    font-weight: 600;
    line-height: 1;
  }
  .waiting :global(svg circle) { stroke-dasharray: 2 2; }
  .status.agents {
    width: auto;
    min-width: 24px;
    gap: 3px;
    color: var(--accent);
    font-size: 10px;
    font-family: var(--mono);
  }

  .status.agents .agent-count {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 15px;
    height: 15px;
    padding: 0 3px;
    border-radius: 5px;
    background: var(--accent-soft);
    color: var(--accent);
    font-variant-numeric: tabular-nums;
  }

  .agent-ghost {
    display: inline-flex;
    animation: ghost-bob 4s ease-in-out infinite;
  }

  @keyframes ghost-bob {
    0%, 100% { transform: translateY(2px); }
    50% { transform: translateY(-2px); }
  }

  .status.settling {
    color: color-mix(in srgb, var(--accent) 55%, var(--faint));
    font-family: var(--mono);
  }

  .status.offline {
    color: var(--warn);
  }

  /* Unread outcomes are idle state: retain their colour and glow without
     scheduling frames or repainting every sidebar row indefinitely. */
  .status.unread {
    text-shadow:
      0 0 5px color-mix(in srgb, currentColor 65%, transparent),
      0 0 12px color-mix(in srgb, currentColor 40%, transparent);
  }

  @media (prefers-reduced-motion: reduce) {
    .agent-ghost { animation: none; }
  }
</style>
