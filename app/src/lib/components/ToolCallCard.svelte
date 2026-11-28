<script lang="ts">
  import type { RunningTool, ToolResultInfo } from "@melonsmasher/noli-contracts";
  import { toolArgSummary } from "$lib/format";
  import { toolSections, readableOutput, type ActivityLine } from "@melonsmasher/noli-presentation/timeline";
  import type { IconName } from "@melonsmasher/noli-presentation/brand";
  import Icon from "./Icon.svelte";
  import CodeBlock from "./CodeBlock.svelte";
  import Markdown from "./Markdown.svelte";
  import TaskGlyph from "./TaskGlyph.svelte";
  import WorkLogRow from "./WorkLogRow.svelte";
  import { heldWhileHidden, surfaceVisibility } from "$lib/surface";
  // `line` carries the row's status (activityLine, shared with find and copy); `label` is
  // the row's one label (workEntryLabel: T3's factual label, the command, read or search).
  // `intent` is the agent's stated intent in tense ("Reproduced the flake"): the owner chose
  // strict T3 rows (noli#338), so it heads the open body instead of the row.
  let { name, line, label, intent = null, time = null, icon, args, result = null, running = null, kind = null, live = false, livePreview = false, keepPreviewOpen = false, expanded = $bindable(false), rawOpen = $bindable(false) }: { name: string; line: ActivityLine; label: string; intent?: string | null; time?: number | null; icon: IconName; args: unknown; result?: ToolResultInfo | null; running?: RunningTool | null; kind?: string | null; live?: boolean; livePreview?: boolean; keepPreviewOpen?: boolean; expanded?: boolean; rawOpen?: boolean } = $props();
  const summary = $derived(toolArgSummary(name, args));
  const interrupted = $derived(result?.interruption);
  const isError = $derived(!!result?.is_error && !interrupted);
  const isRunning = $derived(!result && running !== null);
  const previewing = $derived(livePreview && isRunning);
  const shown = $derived(previewing || keepPreviewOpen || expanded);
  const sections = $derived(toolSections(name, args));
  // The mono argument summary left the row (noli#338): it heads the body unless a section or the label already says it.
  const argsLine = $derived(summary && summary !== label && !sections.some(section => section.text.includes(summary)) ? summary : null);
  const outputInDetails = $derived(!isError && !interrupted && (livePreview || /(?:^|[.:/])(?:edit|apply_patch)$/.test(name)) && sections.some(section => section.diff));
  // Running output keeps arriving while its conversation is hidden; reformat it
  // only when shown. Collapsed cards never read it.
  const present = heldWhileHidden<string>(surfaceVisibility());
  const output = $derived(outputInDetails ? '' : present(() => readableOutput(result?.text ?? running?.output ?? "")));
  const tasks = $derived(/(?:^|[.:/])todo$/.test(name) ? output.split('\n').flatMap(line => {
    const match = /^\s*-\s*\[([ xX])\]\s*(.+)$/.exec(line);
    return match ? [{ done: match[1]?.toLowerCase() === 'x', text: match[2]!.replace(/\s*\(in progress\)\s*$/, ''), active: /\(in progress\)\s*$/.test(match[2]!) }] : [];
  }) : []);
</script>
{#snippet glyph()}<Icon name={icon} size={16} />{/snippet}
<div class="tool">
  <WorkLogRow icon={glyph} {label} {time} status={line.status} statusLabel={line.label} expanded={shown} ontoggle={() => { if (!previewing) expanded = !expanded; }} {live} ariaLabel={`${label}${summary && summary !== label ? `: ${summary}` : ''}`} tooltip={kind || name}>
    <div class="tool-body">
      {#if intent && intent !== label}<p class="intent">{intent}</p>{/if}
      {#if previewing}<div class="section-title" role="status">Receiving the proposed edit. It isn't applied yet.</div>{/if}
      {#if argsLine}<div class="args mono">{argsLine}</div>{/if}
      {#each sections as section, index (index)}
        <section><div class="section-title">{section.title}</div><CodeBlock text={section.text} language={section.language} diff={section.diff} /></section>
      {/each}
      {#if !outputInDetails && output}<section class:error-output={isError}><div class="section-title">{interrupted ? 'Stopped' : isError ? 'Error' : isRunning ? 'Live output' : 'Output'}</div>
        {#if tasks.length}<ul class="task-list">{#each tasks as task, index (index)}<li class:task-active={task.active}><TaskGlyph status={task.done ? 'completed' : task.active ? 'in_progress' : 'pending'} label={task.done ? 'Completed' : task.active ? 'In progress' : 'To do'} /><span>{task.text}</span></li>{/each}</ul>
        {:else if livePreview || /bash|shell|exec|read|grep|glob|edit|write/.test(name)}<CodeBlock text={output} diff={livePreview} />
        {:else}<Markdown source={output} />{/if}</section>
      {:else if !output && isRunning && !sections.length}<p class="muted">{previewing ? 'Receiving the edit…' : 'Waiting for output…'}</p>
      {:else if !output && result && !sections.length}<p class="muted">{interrupted ? (interrupted === 'not_started' ? 'Stopped before the tool started.' : 'Stopped when queued work took over.') : 'Finished with no output.'}</p>{/if}
      <details class="raw" bind:open={rawOpen}><summary>Raw details</summary>{#if rawOpen}<div class="section-title">{name} · arguments</div><CodeBlock text={JSON.stringify(args ?? {}, null, 2)} language="json" />{#if result?.text || running?.output}<div class="section-title">{result ? 'Original result' : 'Live output'}</div><CodeBlock text={result?.text ?? running?.output ?? ''} />{/if}{/if}</details>
    </div>
  </WorkLogRow>
</div>
<style>
  .tool { min-width: 0; }
  /* Today's detail panel (sections, code, Raw details), indented to the label by the row. */
  .tool-body { display: flex; flex-direction: column; gap: 12px; padding: 12px; border: 1px solid var(--border); border-radius: 9px; min-width: 0; font-size: var(--fs-sm); line-height: 1.5; }
  .intent { color: var(--text-2); font-size: 14px; overflow-wrap: anywhere; }
  .args { font-size: var(--fs-xs); color: var(--muted); overflow-wrap: anywhere; white-space: pre-wrap; }
  section { min-width: 0; }
  .section-title { margin: 0 0 7px; font: var(--fs-xs)/1.4 var(--mono); color: var(--muted); overflow-wrap: anywhere; }
  .raw { color: var(--muted); font-size: var(--fs-xs); }
  .raw summary { cursor: pointer; padding: 4px 0; }
  .raw[open] summary { margin-bottom: 8px; }
  .error-output { border-left: 2px solid var(--bad); padding-left: 10px; }
  p { margin: 0; }
  .task-list { list-style: none; margin: 0; padding: 0; display: grid; gap: 10px; }
  .task-list li { display: flex; align-items: center; gap: 9px; color: var(--text-2); }
  .task-list .task-active { color: var(--text); }
  @media (max-width: 600px) { .tool-body { padding: 10px; } }
</style>
