<script lang="ts">
  import { turnFileDirectories, turnFileTotals, turnFileTree, type TurnFileTreeNode, type TurnFiles } from "@melonsmasher/noli-presentation/timeline";
  import { parseDiffLines } from "@melonsmasher/noli-presentation/changes";
  import { timelineState } from "$lib/timeline-state";
  import { changesAvailable, showChangesAt } from "$lib/changes-navigation.svelte";
  import Icon from "./Icon.svelte";
  let { files, id }: { files: TurnFiles; id: string } = $props();
  const timeline = timelineState();
  const totals = $derived(turnFileTotals(files.files));
  const tree = $derived(turnFileTree(files.files));
  const directories = $derived(turnFileDirectories(tree));
  // Folders start closed, as in T3. "Expand all" flips the default; a folder
  // toggled since is kept apart, so it reads the other way.
  const allKey = $derived(`turn-folders:${id}`);
  const all = $derived(timeline.open.has(allKey));
  const folderKey = (path: string) => `turn-folder:${id}:${path}`;
  function toggleFolder(path: string) {
    const key = folderKey(path);
    if (timeline.open.has(key)) timeline.open.delete(key);
    else timeline.open.add(key);
  }
  function toggleAll() {
    for (const path of directories) timeline.open.delete(folderKey(path));
    if (all) timeline.open.delete(allKey);
    else timeline.open.add(allKey);
  }
  const count = $derived(files.files.length);
</script>

{#snippet nodes(list: TurnFileTreeNode[], depth: number)}
  {#each list as node (node.kind + ":" + node.path)}
    {#if node.kind === "directory"}
      {@const open = all !== timeline.open.has(folderKey(node.path))}
      <button class="entry folder" type="button" style:--depth={depth} aria-expanded={open} onclick={() => toggleFolder(node.path)}>
        <span class="caret" class:open aria-hidden="true"><Icon name="chevron" size={12} /></span>
        <Icon name="folder" size={14} />
        <span class="name">{node.name}</span>
        <span class="stat"><span class="add">+{node.additions}</span><span class="del">−{node.removals}</span></span>
      </button>
      {#if open}{@render nodes(node.children, depth + 1)}{/if}
    {:else}
      {@const key = `turn-file:${id}:${node.path}`}
      <details style:--depth={depth} open={timeline.open.has(key)} ontoggle={event => { if (event.currentTarget.open) timeline.open.add(key); else timeline.open.delete(key); }}>
        <summary class="entry file" data-tooltip={node.path}>
          <span class="caret" aria-hidden="true"><Icon name="chevron" size={12} /></span>
          <span class="name">{node.name}</span>
          <span class="stat"><span class="add">+{node.file.additions}</span><span class="del">−{node.file.removals}</span></span>
        </summary>
        {#if timeline.open.has(key)}
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <div class="patch" tabindex="0" role="region" aria-label={`Turn diff for ${node.path}`}>
            {#each parseDiffLines(node.file.diff) as line, index (index)}<div class="line {line.kind}" class:add={line.text.startsWith("+") && !line.text.startsWith("+++")} class:del={line.text.startsWith("-") && !line.text.startsWith("---")}>{line.text || " "}</div>{/each}
          </div>
        {/if}
      </details>
    {/if}
  {/each}
{/snippet}

<section class="turn-files" aria-label="Files changed in this turn">
  <header>
    <span class="title" data-tooltip="Recorded turn edits">{#if count}{count} changed {count === 1 ? "file" : "files"}{:else}Turn changes{/if}</span>
    {#if count}<span class="stat" aria-label={`${totals.additions} lines added, ${totals.removals} removed`}><span class="add">+{totals.additions}</span><span class="del">−{totals.removals}</span></span>{/if}
    <span class="actions">
      {#if directories.length}
        <button class="action icon" type="button" aria-label={all ? "Collapse all folders" : "Expand all folders"} data-tooltip={all ? "Collapse all folders" : "Expand all folders"} onclick={toggleAll}><Icon name={all ? "maximize" : "minimize"} size={12} /></button>
      {/if}
      {#if count && changesAvailable()}
        <button class="action" type="button" data-tooltip="Open the workspace diff" onclick={() => showChangesAt(files.files[0]!.path)}><Icon name="split" size={12} /><span>Open diff</span></button>
      {/if}
    </span>
  </header>
  {#if files.limited}<p>Turn edit preview limit reached. This is a partial record, not the workspace diff.</p>{/if}
  {#if count}<div class="tree">{@render nodes(tree, 0)}</div>{/if}
</section>

<style>
  .turn-files { margin-top: 16px; border-radius: var(--radius-lg); background: var(--panel); font-size: var(--fs-sm); }
  header { position: sticky; top: 8px; z-index: 1; display: flex; align-items: center; gap: 12px; padding: 8px 12px; border-radius: var(--radius-lg) var(--radius-lg) 0 0; background: var(--panel); color: var(--text); font-weight: 500; }
  .title { flex-shrink: 0; }
  .actions { display: flex; align-items: center; gap: 4px; margin-left: auto; }
  .action { display: inline-flex; align-items: center; gap: 4px; min-height: 24px; padding: 2px 6px; border: 0; border-radius: var(--radius); background: none; color: var(--muted); font: inherit; font-weight: 400; cursor: pointer; }
  .action.icon { width: 24px; justify-content: center; padding: 0; }
  .tree { padding: 0 4px 6px; }
  .entry { display: flex; align-items: center; gap: 8px; width: 100%; min-height: 28px; padding: 4px 8px 4px calc(8px + var(--depth, 0) * 14px); border: 0; border-radius: var(--radius); background: none; color: var(--text-2); font: inherit; text-align: left; cursor: pointer; list-style: none; }
  .entry::-webkit-details-marker { display: none; }
  .entry:hover { background: var(--panel-hover); color: var(--text); }
  .entry:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .action:hover { background: var(--panel-hover); color: var(--text); }
  .action:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .folder { color: var(--muted); }
  .name { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font: var(--fs-sm) var(--mono); }
  .folder .name { font-size: var(--fs-xs); }
  .caret { display: inline-flex; flex-shrink: 0; color: var(--faint); transform: rotate(-90deg); transition: transform 200ms ease; }
  .caret.open, details[open] > summary .caret { transform: none; }
  .stat { display: inline-flex; gap: 6px; flex-shrink: 0; font: var(--fs-xs) var(--mono); font-variant-numeric: tabular-nums; }
  .entry .stat { margin-left: auto; font-size: 10px; }
  .add { color: var(--diff-add-text); }
  .del { color: var(--diff-del-text); }
  .patch { max-height: 360px; margin: 2px 0 6px; overflow: auto; border-radius: var(--radius); background: var(--bg); font: var(--fs-xs)/1.5 var(--mono); white-space: pre; }
  .line { padding: 0 12px; }
  .line.add { background: var(--diff-add); color: var(--diff-add-text); }
  .line.del { background: var(--diff-del); color: var(--diff-del-text); }
  p { margin: 0 12px 8px; color: var(--muted); font-size: var(--fs-xs); }
  @media (prefers-reduced-motion: reduce) { .caret { transition: none; } }
</style>
