<script lang="ts">
  import { store } from "$lib/store.svelte";
  import { gatewayFor } from "$lib/gateway.svelte";
  import { compactNumber, money, partialCostNote } from "@melonsmasher/noli-presentation/metrics";
  import { sessionCostParts, sessionCostSummary } from "$lib/session-cost";
  import OmpProgress from "./OmpProgress.svelte";
  import Icon from "./Icon.svelte";
  import ProviderMark from "./gateway/ProviderMark.svelte";
  import { modelIdMarkLabel, modelMarkLabel } from "@melonsmasher/noli-presentation/brand";
  import ThinkingEffort from "./ThinkingEffort.svelte";
  import { CHANGE_STATE_LABEL, CHECKS_GLYPH, CHECKS_LABEL, changeNoun } from "$lib/sources";
  import type { SubagentInfo as Subagent } from "@melonsmasher/noli-contracts";
  import { activeTurnStartMs, agentStatus, pendingBackgroundWork } from "@melonsmasher/noli-presentation/timeline";
  import { secondClock } from "$lib/second-clock.svelte";
  import { clientCall } from "$lib/api";
  import { toasts } from "$lib/toasts.svelte";
  import type { ChangeRequest } from "@melonsmasher/noli-contracts";
  import type { ForgeResourceSelection } from "$lib/forge-resources";
  import ForgeResourceDetails from "./ForgeResourceDetails.svelte";
  let reviewSelection = $state<ForgeResourceSelection | null>(null);
  let reviewOpening = $state(false);
  let reviewGeneration = 0;
  $effect(() => {
    void store.open?.machineId; void store.open?.id;
    reviewGeneration++; reviewSelection = null; reviewOpening = false;
  });
  async function openReview(change: ChangeRequest) {
    const owner = store.open;
    if (!owner || reviewOpening || !store.isConnected(owner.machineId)) return;
    const generation = ++reviewGeneration;
    reviewOpening = true;
    try {
      const { result } = await clientCall(owner.machineId, { command: "forge.resources", thread_id: owner.id, request: { action: "resolve_review", number: String(change.number) } });
      if (generation !== reviewGeneration || store.open?.id !== owner.id || store.open?.machineId !== owner.machineId) return;
      const handle = result.snapshot.resource.handle;
      const expected = new URL(change.url), actual = new URL(handle.web_url);
      if (actual.origin !== expected.origin || actual.pathname.replace(/\/$/, "") !== expected.pathname.replace(/\/$/, "")) throw new Error("This linked review is not in the selected native target. Refresh the thread's review link.");
      reviewSelection = { handle, machineId: owner.machineId, threadId: owner.id };
    } catch (cause) {
      if (generation === reviewGeneration) toasts.push({ level: "error", message: cause instanceof Error ? cause.message : "Could not open this review." });
    } finally { if (generation === reviewGeneration) reviewOpening = false; }
  }
  let { agentsOpen = false, selectedAgent = null, childSelected = false }: { agentsOpen?: boolean; selectedAgent?: Subagent | null; childSelected?: boolean } = $props();
  const project = $derived(store.open && store.openSummary?.project_id ? store.project(store.open.machineId, store.openSummary.project_id) : null);
  const childState = $derived(selectedAgent ? agentStatus(selectedAgent, store.live?.process === "live" && !store.openOffline) : "unknown");
  const working = $derived(childSelected ? childState === "working" : !["waiting", "needs_input", "settling"].includes(store.openSummary?.activity ?? "") && (store.openSummary?.activity === "running" || store.openSummary?.activity === "starting" || ["running", "compacting", "retrying"].includes(store.live?.session?.activity ?? "")));
  const waiting = $derived(childSelected ? childState === "waiting_work" || childState === "waiting_user" : store.openSummary?.activity === "waiting");
  const background = $derived(childSelected ? null : pendingBackgroundWork(store.openSummary?.activity, store.live));
  const session = $derived(store.live?.session);
  // Report native resolved effort, never the saved next-turn choice or Auto mode.
  const effort = $derived(childSelected ? selectedAgent?.effort ?? null : store.live?.process === "live" ? session?.thinking ?? null : null);
  const effortLabel = $derived(effort === "xhigh" ? "Extra high" : effort === "auto" ? "Auto — awaiting resolved effort" : effort === "inherit" ? "Provider default" : effort ? `${effort.charAt(0).toUpperCase()}${effort.slice(1)}` : "Unavailable");
  const git = $derived(store.open?.workspace && !store.openOffline ? store.workspaceGit ?? store.openSummary?.git : null);
  const workspace = $derived(store.openSummary?.workspace);
  const branch = $derived(store.workspaceGit ? store.workspaceGit.branch : git ? workspace?.branch : null);
  const chips = $derived(store.live?.statuses ?? []);
  function metric(key: string): number | null {
    const text = chips.find(s => s.key === key)?.text;
    return text !== undefined && Number.isFinite(Number(text)) ? Number(text) : null;
  }
  const currentModel = $derived(childSelected ? selectedAgent?.model ?? null : session?.model?.id ?? null);
  // A child's raw id is its observed identity. The catalog can't name it: Gateway alias entries
  // (catalog/resolve.rs) take their upstream model's name and look like concrete entries, so a
  // reassigned alias would rename a retained child.
  const currentModelLabel = $derived(childSelected ? selectedAgent?.model ?? "Model unavailable" : session?.model?.name ?? currentModel ?? "Model unavailable");
  const prewalk = $derived(!childSelected && currentModel !== null && chips.some(s => s.key === "noli.prewalk-active" && s.text === currentModel));
  // The id's `provider/` part is the channel; modelMarkLabel lets the name's maker word outrank it.
  // A child shows its raw id.
  const modelShort = $derived.by(() => {
    if (childSelected) return modelIdMarkLabel(currentModelLabel);
    const slash = currentModel?.indexOf("/") ?? -1;
    const short = modelMarkLabel(currentModelLabel, slash > 0 ? currentModel!.slice(0, slash) : null);
    return short.mark ? short : { mark: null, label: currentModelLabel };
  });
  // Native OMP parts are separate from the Gateway's all-agent billing ledger.
  $effect(() => store.open ? gatewayFor(store.open.machineId).watch() : undefined);
  const ledger = $derived(store.open ? gatewayFor(store.open.machineId).live?.threads.find(thread => thread.thread_id === store.open?.id)?.totals ?? null : null);
  const gatewayManaged = $derived(childSelected ? selectedAgent?.model?.startsWith("noli-") ?? true : session?.model?.id.startsWith("noli-") ?? true);
  const cost = $derived(sessionCostParts({ statuses: chips, childSelected, selectedAgent, gatewayManaged }));
  const costSummary = $derived(sessionCostSummary(cost, ledger));
  const costLabel = $derived(money(costSummary.total));
  const usageDetail = $derived([`API charges = ${money(costSummary.api)}`, `Plan (API-equivalent) = ${money(costSummary.plan)}`, partialCostNote(costSummary.total)].filter(Boolean).join("\n"));
  const statusLabel = $derived(waiting ? "Waiting" : working ? "Working" : "Idle");
  const context = $derived(childSelected
    ? selectedAgent?.context_tokens != null && selectedAgent.context_window != null && selectedAgent.context_window > 0
      ? { tokens: selectedAgent.context_tokens, window: selectedAgent.context_window, percent: selectedAgent.context_tokens / selectedAgent.context_window * 100 } : null
    : session?.context);
  const contextLimit = $derived.by(() => {
    if (childSelected || !context || context.window <= 0) return null;
    const text = chips.find(s => s.key === "noli.context-limit")?.text;
    if (text === undefined || text === "none" || !/^\d+$/.test(text)) return null;
    const tokens = Number(text);
    if (!Number.isFinite(tokens) || tokens <= 0) return null;
    return { tokens, percent: tokens / context.window * 100 };
  });
  const threshold = $derived(contextLimit && contextLimit.percent > 0 && contextLimit.percent <= 100 ? contextLimit.percent : null);
  const thresholdLabel = $derived(contextLimit && threshold !== null
    ? `Auto-compaction · ${compactNumber(contextLimit.tokens).toUpperCase()} tokens (${threshold.toFixed(1)}%)`
    : "");
  const percent = $derived(Math.min(100, Math.max(0, context?.percent ?? 0)));
  const rate = $derived(childSelected ? (store.live?.process === "live" && selectedAgent?.live ? selectedAgent.tokens_per_second ?? null : null) : metric("noli.throughput") ?? session?.tokens_per_second);
  // The root clock belongs to the turn, not to this view: it counts from the recorded time of the message
  // that opened the turn (the timeline's Working-for start), so switching threads, reloading, compaction,
  // retries and waits never restart it. Shown while the turn works or waits; none when its start isn't loaded.
  const turnStartedMs = $derived(!childSelected && (working || waiting) ? activeTurnStartMs(store.open?.view ? store.open.snapshot.items : store.timeline) : null);
  function elapsed(ms: number): string {
    const s = Math.floor(ms / 1000);
    const pad = (n: number) => String(n).padStart(2, "0");
    const h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60;
    return h > 0 ? `${h}:${pad(m)}:${pad(s % 60)}` : `${m}:${pad(s % 60)}`;
  }
  const canCompact = $derived(store.can("compact"));
  const canHandoff = $derived(store.can("handoff"));
  const hasActions = $derived(!agentsOpen && (canCompact || canHandoff));
  // Fixed-position so the status bar's overflow clipping cannot cut the menu off.
  let menu = $state<{ left: number; bottom: number } | null>(null);
  let trigger = $state<HTMLButtonElement>();
  function toggleMenu() {
    if (menu || !trigger) { menu = null; return; }
    const rect = trigger.getBoundingClientRect();
    menu = { left: rect.left, bottom: window.innerHeight - rect.top + 6 };
  }
  function run(action: () => Promise<boolean>) {
    menu = null;
    trigger?.focus();
    void action();
  }
  $effect(() => {
    void store.open?.key;
    void agentsOpen;
    menu = null;
  });
</script>
<svelte:window
  onkeydown={(e) => { if (menu && e.key === "Escape") { menu = null; trigger?.focus(); } }}
  onpointerdown={(e) => { if (menu && e.target instanceof Node && !trigger?.contains(e.target) && !(e.target as Element).closest?.(".context-menu")) menu = null; }}
  onresize={() => { menu = null; }}
/>
<div class="statistics" aria-label="Session statistics">
  {#if store.open}
    <span class="segment identity" class:waiting data-tooltip={childSelected ? `${selectedAgent?.agent ?? "Unavailable child"} · ${selectedAgent?.state ?? "unknown"}` : agentsOpen ? "Root session statistics" : background?.title ?? (waiting ? "Waiting on background work" : statusLabel)}><span class="status-glyph" role="img" aria-label={agentsOpen ? `Root session statistics. Status: ${statusLabel}` : `Status: ${statusLabel}`}>{#if agentsOpen}<Icon name="ghost" size={16} />{:else if waiting}<span class="waiting-clock"><Icon name="clock" size={18} /></span>{:else}<OmpProgress active={working} />{/if}</span>{#if childSelected && selectedAgent}<span class="elapsed">{elapsed(selectedAgent.duration_ms)}</span>{:else if turnStartedMs !== null}<span class="elapsed">{elapsed(Math.max(0, secondClock.now - turnStartedMs))}</span>{/if}</span>
    <button type="button" class="segment effort" aria-label={`Model effort: ${effortLabel}`} data-tooltip={`Model effort: ${effortLabel}`}>
      <ThinkingEffort level={effort ?? "unavailable"} compact />
    </button>
    {#if currentModel}<span class="segment model" class:armed={prewalk} data-tooltip={prewalk ? `Planning: ${currentModelLabel}` : `Current model: ${currentModelLabel}`} aria-label={prewalk ? `Prewalk: ${currentModelLabel}` : `Current model: ${currentModelLabel}`}>{#if prewalk}<Icon name="walk" size={16} />{/if}{#if modelShort.mark}<ProviderMark provider={modelShort.mark} size={13} bare />{/if}{modelShort.label}</span>{/if}
    <button type="button" class="segment cost" data-tooltip={usageDetail} aria-label={`Cost ${costLabel}. ${usageDetail}`}>
      {costLabel}
    </button>
    <span class="segment" data-tooltip="Native output-token throughput">{rate == null ? "—" : rate.toFixed(1)} tok/s</span>
    {#snippet meter()}
      <span>{context ? `${Math.round(percent)}%` : "—"}</span>
      <span class="meter"><span class="track" class:interrupted={threshold !== null} style:--threshold={`${threshold ?? 0}%`}><span class="fill" style:width={`${percent}%`}></span></span>
        {#if threshold !== null}<span class="threshold" style:left={`${threshold}%`} data-tooltip={thresholdLabel} aria-label={thresholdLabel}><Icon name="wand" size={12} /></span>{/if}
      </span>
      <span>{context ? compactNumber(context.window).toUpperCase() : "—"}</span>
      {#if hasActions}<svg class="caret" width="10" height="10" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true"><path d="m4.5 10 3.5-3.5 3.5 3.5" /></svg>{/if}
    {/snippet}
    {@const usage = context ? `${compactNumber(context.tokens)} / ${compactNumber(context.window)} context tokens` : "Context usage unavailable"}
    {#if hasActions}
      <button bind:this={trigger} type="button" class="segment context actionable" class:warn={percent >= 70} class:danger={percent >= 90} data-tooltip="Context actions" aria-label={`Context: ${usage}. Context actions`} aria-haspopup="menu" aria-expanded={!!menu} onclick={toggleMenu}>{@render meter()}</button>
    {:else}
      <span class="segment context" class:warn={percent >= 70} class:danger={percent >= 90} data-tooltip={usage}>{@render meter()}</span>
    {/if}
    {#if menu}
      <div class="context-menu menu-surface" role="menu" aria-label="Context actions" style:left={`${menu.left}px`} style:bottom={`${menu.bottom}px`}>
        {#if canCompact}
          <button class="menu-option" type="button" role="menuitem" onclick={() => run(() => store.compact())}>
            <strong>Compact</strong><span>Summarize history to free context</span>
          </button>
        {/if}
        {#if canHandoff}
          <button class="menu-option" type="button" role="menuitem" disabled={store.openRunning} onclick={() => run(() => store.handoff())}>
            <strong>Handoff</strong><span>{store.openRunning ? "Available once the turn ends" : "Write a handoff document, then compact in place"}</span>
          </button>
        {/if}
      </div>
    {/if}
    {#if branch}
      <span class="segment branch" data-tooltip={[workspace?.base ? `Branched from ${workspace.base}` : "", git?.upstream ? `Tracks ${git.upstream}` : "No upstream"].filter(Boolean).join("\n")}><Icon name="branch" size={12} /><span class="branch-name">{branch}</span>
      </span>
    {/if}
    {#if git?.upstream && (git.ahead > 0 || git.behind > 0)}
      <span class="segment git" data-tooltip="{git.ahead} ahead, {git.behind} behind {git.upstream}">↑{git.ahead} ↓{git.behind}</span>
    {/if}
    {#each store.openSummary?.changes ?? [] as c (`${c.host}/${c.repository}#${c.number}`)}
      <span class="segment">
        <span class="change {c.state}" class:draft={c.draft && c.state === "open"}>
          <button class="change-link" type="button" onclick={() => store.openLink(c.url)} data-tooltip={c.title}>
            <Icon name="pr" size={11} />
            <span>{changeNoun(c.forge)} {c.forge === "gitlab" ? "!" : "#"}{c.number}</span>
            <span class="change-state">{c.draft && c.state === "open" ? "Draft" : CHANGE_STATE_LABEL[c.state]}</span>
            {#if c.checks}<span class="checks {c.checks}" data-tooltip={CHECKS_LABEL[c.checks]}>{CHECKS_GLYPH[c.checks]}</span>{/if}
          </button>
          <button class="change-link" type="button" disabled={reviewOpening || !store.isConnected(store.open.machineId)} onclick={() => openReview(c)} aria-label={`Review ${changeNoun(c.forge)} ${c.number} in Noli`}>Review</button>
          {#if !store.openReadOnly}
            <button class="unlink" type="button" disabled={store.gitBusy || store.openRunning || !store.isConnected(store.open.machineId) || store.viewingSuperseded} data-tooltip="Unlink {changeNoun(c.forge)} {c.forge === 'gitlab' ? '!' : '#'}{c.number}" aria-label="Unlink {changeNoun(c.forge)} {c.forge === 'gitlab' ? '!' : '#'}{c.number}" onclick={() => { if (store.open && window.confirm(`Unlink ${changeNoun(c.forge)} ${c.forge === 'gitlab' ? '!' : '#'}${c.number}? This only removes the thread link, not the remote review.`)) void store.unlinkChange(store.open.machineId, store.open.id, c); }}>
              <Icon name="x" size={10} />
            </button>
          {/if}
        </span>
      </span>
    {/each}
  {/if}
</div>
{#if reviewSelection}<ForgeResourceDetails {...reviewSelection} onclose={() => reviewSelection = null} />{/if}
<style>
  .identity.waiting { color: var(--muted); }
  .waiting-clock, .status-glyph { display: inline-flex; }
  .waiting-clock :global(svg circle) { stroke-dasharray: 2 2; }
  .change {
    display: inline-flex;
    align-items: center;
    height: 20px;
    border-radius: 999px;
    --c: var(--muted);
    --cs: var(--panel-raised);
    color: var(--c);
    background: var(--cs);
  }
  .change.open {
    --c: var(--ok);
    --cs: var(--ok-soft);
  }
  .change.open.draft {
    --c: var(--muted);
    --cs: var(--panel-active);
  }
  .change.merged {
    --c: var(--merged);
    --cs: var(--merged-soft);
  }
  .change.closed {
    --c: var(--bad);
    --cs: var(--bad-soft);
  }
  .change-link {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 100%;
    padding: 0 4px 0 8px;
    border: 0;
    background: transparent;
    color: inherit;
    font-size: var(--fs-xs);
    font-weight: 600;
  }
  .change-link:hover span:not(.checks) {
    text-decoration: underline;
  }
  .change-state {
    font-weight: 600;
  }
  .checks {
    font-weight: 700;
  }
  .checks.passing {
    color: var(--ok);
  }
  .checks.failing {
    color: var(--bad);
  }
  .checks.pending {
    color: var(--warn);
  }
  .unlink {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    margin-right: 2px;
    padding: 0;
    border: 0;
    border-radius: 50%;
    background: transparent;
    color: inherit;
    opacity: 0.6;
  }
  .unlink:hover {
    opacity: 1;
    background: var(--panel-hover);
  }
  button.effort { border: 0; background: transparent; color: inherit; height: 100%; cursor: default; }
  button.effort:hover, button.effort:focus-visible { color: var(--text); background: var(--panel-hover); }
  button.effort:focus-visible { outline: 1px solid var(--accent); outline-offset: -1px; }
  .statistics { display: flex; flex: 1; align-items: center; height: 100%; overflow: hidden; min-width: 0; color: var(--text-2); font-family: var(--mono); font-size: 12px; font-weight: 600; font-variant-numeric: tabular-nums; }
  .segment { display: inline-flex; align-items: center; gap: 6px; flex-shrink: 0; padding: 0 10px; position: relative; white-space: nowrap; }
  .cost:focus-visible { outline: 1px solid var(--accent); outline-offset: -1px; }
  .cost { border: 0; background: transparent; color: inherit; font: inherit; height: 100%; cursor: default; }
  .segment:not(.effort) :global(svg) { stroke-width: 1.8; }
  .branch :global(svg) { width: 16px; height: 16px; }
  .segment::after { content: "›"; position: absolute; right: -2px; color: var(--faint); }
  .context { flex: 1; min-width: 150px; gap: 9px; }
  button.context { border: 0; background: transparent; color: inherit; font: inherit; height: 100%; cursor: pointer; text-align: left; }
  button.context.warn { color: var(--warn); } button.context.danger { color: var(--bad); }
  button.context:hover, button.context[aria-expanded="true"] { background: var(--panel-hover); }
  button.context:focus-visible { outline: 1px solid var(--accent); outline-offset: -1px; }
  .caret { flex-shrink: 0; color: var(--text-2); }
  .context-menu { position: fixed; z-index: 100; min-width: 240px; padding: 4px; font-family: var(--font); }
  .context-menu button { display: flex; flex-direction: column; align-items: flex-start; gap: 2px; width: 100%; padding: 7px 9px; border: 0; background: transparent; color: var(--text); text-align: left; font-size: var(--fs-sm); }
  .context-menu button:disabled { color: var(--muted); }
  .context-menu span { font-size: var(--fs-xs); color: var(--muted); }
  .identity { color: var(--accent); font-weight: 600; } .elapsed { font-weight: 600; }
  .git { color: var(--info); }
  .branch-name { max-width: 180px; overflow: hidden; text-overflow: ellipsis; }
  .armed { color: var(--accent); } .warn { color: var(--warn); } .danger { color: var(--bad); }
  .meter { flex: 1; height: 4px; border-radius: 2px; position: relative; }
  .track { display: block; height: 100%; background: var(--border); border-radius: inherit; }
  .track.interrupted { mask-image: linear-gradient(to right, black calc(var(--threshold) - 8px), transparent calc(var(--threshold) - 8px), transparent calc(var(--threshold) + 8px), black calc(var(--threshold) + 8px)); }
  .fill { display: block; height: 100%; background: currentColor; border-radius: inherit; }
  .threshold { position: absolute; top: 50%; transform: translate(-50%, -50%); display: flex; color: var(--accent); }
  @container (max-width: 1000px) { .segment { padding-left: 7px; padding-right: 8px; } }
  @container (max-width: 650px) { .segment { padding-left: 5px; padding-right: 6px; gap: 4px; } .branch-name { max-width: 90px; } .context { min-width: 110px; gap: 6px; } }
</style>
