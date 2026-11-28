<script lang="ts" module>
  import type { LiveActivity } from "@melonsmasher/noli-presentation/timeline";
  /** The part of `liveActivity` an activity row shows when it holds the live row. */
  export type LiveWork = Pick<LiveActivity, "liveItemId" | "label" | "thought" | "fallback">;
</script>

<script lang="ts">
  import { type ActivityEntry, type ActivityCategory, type WorkLogRow as WorkLog, activityCategory, activityLine, isForgeChangeEntry, toolAction, workEntryLabel, workLog } from "@melonsmasher/noli-presentation/timeline";
  import type { IconName } from "@melonsmasher/noli-presentation/brand";
  import Markdown from "./Markdown.svelte";
  import ToolCallCard from "./ToolCallCard.svelte";
  import TimelineItemView from "./TimelineItemView.svelte";
  import Icon from "./Icon.svelte";
  import ForgeChanges from "./ForgeChanges.svelte";
  import ThinkingEffort from "./ThinkingEffort.svelte";
  import ThinkingTrace from "./ThinkingTrace.svelte";
  import WorkLogRow from "./WorkLogRow.svelte";
  import WorkGroupHeader from "./WorkGroupHeader.svelte";
  import { WORK_ICONS, workGroupIcon } from "$lib/work-log-icons";
  import { store } from "$lib/store.svelte";
  import { timelineState } from "$lib/timeline-state";
  import { entryReveal } from "$lib/entry-reveal.svelte";
  import { onDestroy } from "svelte";
  import { SvelteMap } from "svelte/reactivity";
  // One work log (noli#338 spec 3.4): T3's grouping, where a group with one visible tool is
  // a single row and anything else one summary header, closed by default. `live` is set on
  // the activity row that holds the active turn's live row (spec 3.6): that item collapses
  // into one shimmering present-tense row under the latest thought, or, when the latest
  // tool failed, into a Thinking row that opens the failed group.
  // `timeOf` gives an entry's recorded time, shown on hover (null for live work not yet recorded).
  let { row, live = null, timeOf = () => null, machineId, threadId, agentId }: { row: WorkLog; live?: LiveWork | null; timeOf?: (entry: ActivityEntry) => number | null; machineId?: string; threadId?: string; agentId?: string } = $props();
  const items = $derived(workLog(row));
  // Find taking the reader to an entry in a closed group opens the group (its part mounts in WorkGroupHeader).
  const revealing = entryReveal();
  $effect(() => {
    const target = revealing?.target;
    if (!target) return;
    const group = items.find(item => item.kind === "group" && item.parts.some(part => part.some(entry => entry.id === target)));
    if (group) opened.add(group.id);
  });
  // Only edits observed running get a grace period; history stays collapsed. Live
  // edits are at the log's end, so only its last bounded part is read (#326).
  const previewTimers = new SvelteMap<string, ReturnType<typeof setTimeout> | null>();
  $effect(() => {
    const edits = new Set<string>();
    for (const entry of row.parts.at(-1) ?? []) {
      if (activityCategory(entry) !== 'edits') continue;
      edits.add(entry.id);
      const running = entry.kind === 'tool' && !!entry.running && !entry.block.result;
      if (running && !previewTimers.has(entry.id)) previewTimers.set(entry.id, null);
      else if (!running && previewTimers.has(entry.id) && previewTimers.get(entry.id) === null) {
        previewTimers.set(entry.id, setTimeout(() => previewTimers.delete(entry.id), 3000));
      }
    }
    for (const [id, timer] of previewTimers) {
      if (edits.has(id)) continue;
      if (timer !== null) clearTimeout(timer);
      previewTimers.delete(id);
    }
  });
  onDestroy(() => {
    for (const timer of previewTimers.values()) if (timer !== null) clearTimeout(timer);
  });
  // Bodies (Markdown, highlighted tool output, nested rows) exist only while
  // open; incoming text stays in `entries`, so opening renders it current.
  // Expansion is kept by work-log item and entry id (`raw:` for a tool's raw
  // details) in the conversation's timeline state, so it survives windowed
  // remounts. A two-way binding keeps live preview updates from rewriting `open`.
  const opened = timelineState().open;
  const expansion = (id: string) => [() => opened.has(id), (value: boolean) => { if (value) opened.add(id); else opened.delete(id); }] as const;
  const toggle = (id: string) => () => { if (opened.has(id)) opened.delete(id); else opened.add(id); };
  const labels: Record<ActivityCategory, string> = { tools: "Tools", waiting: "Task waits", edits: "Edits", skills: "Skills", memory: "Memory", thinking: "Thinking", advisor: "Advisor", coordination: "Coordination", notes: "Notes", forge: "Forge changes" };
  const icons: Record<Exclude<ActivityCategory, "thinking">, IconName> = { tools: "terminal", waiting: "clock", edits: "pencil", skills: "book-open", memory: "database", advisor: "shield", coordination: "chat", notes: "list", forge: "pr" };
  // The latest thought's effort: the live session's while it thinks, else the recorded one.
  const effortOf = (entry: ActivityEntry | undefined) => (entry?.kind === 'detail' && entry.active && !agentId && store.live?.process === 'live' ? store.live.session?.thinking : null) ?? (entry?.kind === 'detail' ? entry.effort : null) ?? 'unavailable';
  const latestThought = (parts: readonly (readonly ActivityEntry[])[]) => {
    for (let at = parts.length - 1; at >= 0; at--) { const found = parts[at]!.findLast(entry => activityCategory(entry) === 'thinking'); if (found) return found; }
  };
</script>

{#snippet brain(entry: ActivityEntry | undefined)}<ThinkingEffort level={effortOf(entry)} compact />{/snippet}

{#snippet entryView(entry: ActivityEntry, label: string, isLive: boolean)}
  {@const category = activityCategory(entry)}
  {@const line = activityLine(entry)}
  <div class="entry" data-activity-id={entry.id} data-category={category}>
    {#if isForgeChangeEntry(entry)}<ForgeChanges {entry} {machineId} {threadId} />
    {:else if entry.kind === "tool"}
      {@const [get, set] = expansion(entry.id)}
      {@const [getRaw, setRaw] = expansion(`raw:${entry.id}`)}
      <ToolCallCard bind:expanded={get, set} bind:rawOpen={getRaw, setRaw} name={entry.block.name} {line} {label} time={timeOf(entry)} intent={entry.block.intent?.trim() ? line.text : null} icon={WORK_ICONS[toolAction(entry)]} args={entry.block.arguments} result={entry.block.result} running={entry.running} live={isLive} livePreview={category === 'edits'} keepPreviewOpen={previewTimers.has(entry.id)} kind={labels[category]} />
    {:else if entry.kind === "item" && entry.item.body.kind === "bash"}
      {@const [get, set] = expansion(entry.id)}
      {@const [getRaw, setRaw] = expansion(`raw:${entry.id}`)}
      <ToolCallCard bind:expanded={get, set} bind:rawOpen={getRaw, setRaw} name="bash" {line} {label} time={entry.item.created_ms} icon="terminal" args={{ command: entry.item.body.command }} result={{ text: entry.item.body.output, is_error: entry.item.body.exit_code != null && entry.item.body.exit_code !== 0 }} live={isLive} kind="Shell command" />
    {:else if entry.kind === "item" && entry.item.body.kind === "tool_result"}
      {@const [get, set] = expansion(entry.id)}
      {@const [getRaw, setRaw] = expansion(`raw:${entry.id}`)}
      <ToolCallCard bind:expanded={get, set} bind:rawOpen={getRaw, setRaw} name={entry.item.body.tool} {line} {label} time={entry.item.created_ms} icon={WORK_ICONS[toolAction(entry)]} args={null} result={{ text: entry.item.body.text, is_error: entry.item.body.is_error, interruption: entry.item.body.interruption }} live={isLive} livePreview={category === 'edits'} kind={labels[category]} />
    {:else if entry.kind === "item"}<TimelineItemView item={entry.item} runningTools={[]} {machineId} {threadId} {agentId} />
    {:else}
      {@const open = opened.has(entry.id)}
      {@const attention = !!entry.error || /concern|warning|error|critical/i.test(entry.severity || '') || /(?:failed with exit code|process failed|fatal error)/i.test(entry.text)}
      {#snippet icon()}{#if category === 'thinking'}{@render brain(entry)}{:else}<Icon name={icons[category as Exclude<ActivityCategory, "thinking">]} size={16} />{/if}{/snippet}
      <WorkLogRow {icon} label={workEntryLabel(entry, { expanded: open })} time={timeOf(entry)} status={line.status} statusLabel={line.label} expanded={open} ontoggle={toggle(entry.id)} live={isLive} tone={attention ? 'warn' : null} tooltip={labels[category]}>
        {#if entry.guidance}<p class="guidance">{entry.guidance}</p>{/if}
        {#if category === 'thinking'}<ThinkingTrace source={entry.text} active={entry.active} />{:else}<div class="detail-body"><Markdown source={entry.text} /></div>{/if}
      </WorkLogRow>
    {/if}
  </div>
{/snippet}

{#snippet listEntry(entry: ActivityEntry)}{@render entryView(entry, workEntryLabel(entry, { expanded: opened.has(entry.id) }), false)}{/snippet}

{#snippet thoughtLine(text: string, entry: ActivityEntry | undefined)}
  <!-- T3's live thought line: the latest thought's heading or first sentence, above the live row. -->
  <div class="activity-head thought-line"><span class="activity-icon">{@render brain(entry)}</span><span class="activity-label"><span class="thought">{text}</span></span></div>
{/snippet}

<div class="activity-stream" role="list" aria-label="Work log">
  {#each items as item (item.id)}
    {@const partsOf = item.kind === "group" ? item.parts : [[item.entry]]}
    <div role="listitem" data-work-item={item.id} data-work-kind={live && live.liveItemId === item.id ? "live" : item.kind}>
      {#if live && live.liveItemId === item.id}
        {#if live.thought}{@render thoughtLine(live.thought, latestThought(partsOf))}{/if}
        {#if live.fallback === "thinking" || item.kind === "group"}
          <!-- The live group, or the failed group behind a Thinking row: one row that opens the whole list. -->
          {@const fallback = live.fallback === "thinking"}
          {#snippet liveIcon()}{#if fallback || (item.kind === "group" && item.icon === "thought")}{@render brain(latestThought(partsOf))}{:else}<Icon name={item.kind === "group" ? (workGroupIcon(item.icon) ?? "layers") : WORK_ICONS[toolAction(item.entry)]} size={16} />{/if}{/snippet}
          <WorkGroupHeader id={item.id} label={live.label} icon={liveIcon} time={timeOf(partsOf[0]![0]!)} failed={false} live expanded={opened.has(item.id)} ontoggle={toggle(item.id)} parts={partsOf} entry={listEntry} />
        {:else}
          {@render entryView(item.entry, live.label, true)}
        {/if}
      {:else if item.kind === "single"}
        {@render entryView(item.entry, item.label, false)}
      {:else}
        {@const groupIcon = workGroupIcon(item.icon)}
        {#snippet headerIcon()}{#if groupIcon}<Icon name={groupIcon} size={16} />{:else}{@render brain(latestThought(item.parts))}{/if}{/snippet}
        <WorkGroupHeader id={item.id} label={item.summary} icon={headerIcon} time={timeOf(item.parts[0]![0]!)} failed={item.failed} expanded={opened.has(item.id)} ontoggle={toggle(item.id)} parts={item.parts} entry={listEntry} />
      {/if}
    </div>
  {/each}
</div>
<style>
  .activity-stream { display: flex; flex-direction: column; min-width: 0; width: 100%; }
  .entry { min-width: 0; }
  .detail-body { font-size: var(--fs-sm); }
  .guidance { color: var(--warn); margin: 0 0 10px; font-size: var(--fs-sm); }
  [data-category="advisor"] :global(.activity-icon) { color: var(--warn); }
</style>
