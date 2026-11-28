<script lang="ts">
  import type { FileDiff } from "@melonsmasher/noli-contracts";
  import { store } from "$lib/store.svelte";
  import SelectionContext from "./SelectionContext.svelte";
  import { insertContext } from "$lib/context-actions";
  import { parseDiffLines, diffLineRange, diffHunkTitle } from "@melonsmasher/noli-presentation/changes";

  let { diff, machineId = store.open?.machineId, threadId = store.open?.id, oninsert }: { diff: FileDiff; machineId?: string; threadId?: string; oninsert?: () => void } = $props();
  let host = $state<HTMLDivElement>();
  let inserting = $state(false);
  let insertError = $state('');

  const lines = $derived(parseDiffLines(diff.diff));
  function selectionSource(range: Range) {
    const selected = Array.from(host?.querySelectorAll<HTMLElement>("[data-diff-line]") ?? []).filter(element => range.intersectsNode(element));
    const newPositions = selected.map(element => Number(element.dataset.newLine)).filter(value => value > 0);
    const positions = newPositions.length ? newPositions : selected.map(element => Number(element.dataset.oldLine)).filter(value => value > 0);
    return positions.length ? { lineStart: Math.min(...positions), lineEnd: Math.max(...positions) } : {};
  }
  async function insertHunk(index: number) {
    if (inserting) return;
    const scope = store.composerKey;
    const end = lines.findIndex((line, position) => position > index && (line.kind === 'hunk' || line.text.startsWith('diff ')));
    const hunk = lines.slice(index, end < 0 ? lines.length : end);
    inserting = true; insertError = '';
    try {
      await insertContext({ version: 1, kind: 'review', label: `Diff: ${diff.path}`, mode: 'captured', capturedAt: Date.now(),
        source: { machineId, threadId, path: diff.path, ...diffLineRange(hunk) },
        text: `File: ${diff.path}\n${hunk.map(line => line.text).join('\n')}` }, scope);
      oninsert?.();
    } catch (cause) { insertError = cause instanceof Error ? cause.message : String(cause); }
    finally { inserting = false; }
  }
</script>

<div class="diff">
  <SelectionContext {host} kind="review" label={`Review: ${diff.path}`} source={{ machineId, threadId, path: diff.path }} {selectionSource} {oninsert} />
  {#if insertError}<div role="alert">{insertError}</div>{/if}
  {#if diff.binary}
    <div class="muted binary">Binary file; no text diff.</div>
  {:else if lines.length === 0 || (lines.length === 1 && lines[0]?.text === "")}
    <div class="muted binary">No differences.</div>
  {:else}
    <div class="lines" bind:this={host}>
      {#each lines as line, i (i)}
        {#if line.kind !== 'meta' || !/^(diff --git |index |--- |\+\+\+ )/.test(line.text)}
          <div class="ln {line.kind}" data-diff-line={i} data-new-line={line.newLine} data-old-line={line.oldLine}>
            {#if line.kind === 'hunk'}
              <span class="hunk-title" data-tooltip={line.text}>{diffHunkTitle(line.text)}</span>
              <button class="insert-hunk" type="button" disabled={inserting} aria-label={`Add to message: ${diff.path} ${diffHunkTitle(line.text)}`} onclick={() => insertHunk(i)}>Add to message</button>
            {:else}
              <span class="line-number" aria-hidden="true">{line.oldLine ?? ''}</span><span class="line-number" aria-hidden="true">{line.newLine ?? ''}</span><span class="code">{line.text || " "}</span>
            {/if}
          </div>
        {/if}
      {/each}
    </div>
  {/if}
</div>

<style>
  .diff {
    font-family: var(--mono);
    font-size: var(--fs-xs);
    line-height: 1.5;
  }
  .lines {
    overflow-x: auto;
    white-space: pre;
    padding: 4px 0;
  }
  .ln {
    display: flex;
    min-width: max-content;
    padding: 0 16px 0 0;
    min-height: 1.5em;
  }
  .ln.add {
    background: var(--diff-add);
    color: var(--diff-add-text);
  }
  .ln.del {
    background: var(--diff-del);
    color: var(--diff-del-text);
  }
  .ln.hunk {
    background: var(--panel-raised);
    color: var(--text-2);
    margin-top: 12px;
    padding: 5px 16px 5px 96px;
    gap: 20px;
  }
  .ln.meta {
    color: var(--faint);
  }
  .ln.ctx {
    color: var(--text-2);
  }
  .binary {
    padding: 10px;
  }
  .line-number { width: 42px; flex-shrink: 0; padding-right: 10px; color: var(--faint); text-align: right; user-select: none; font-family: var(--font); font-variant-numeric: tabular-nums; }
  .code { padding-left: 12px; }
  .hunk-title { flex: 1; }
  .insert-hunk { align-self: center; padding: 0 4px; border: 0; border-radius: 4px; background: transparent; color: var(--muted); font-family: var(--font); font-size: var(--fs-xs); cursor: pointer; user-select: none; }
  .insert-hunk:hover { color: var(--text); background: var(--panel-hover); }
  .insert-hunk:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
</style>
