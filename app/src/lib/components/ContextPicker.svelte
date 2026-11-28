<script lang="ts">
  import { store } from '$lib/store.svelte';
  import { clientCall } from '$lib/api';
  import { insertContext } from '$lib/context-actions';
  import type { ContextReference } from '@melonsmasher/noli-presentation/composer';
  import OpenInEditor from './OpenInEditor.svelte';

  let expanded = $state(false);
  let machineId = $state('');
  let threadId = $state('');
  let path = $state('');
  let lineStart = $state<number | undefined>();
  let lineEnd = $state<number | undefined>();
  let reference = $state<ContextReference | null>(null);
  let excerpt = $state('');
  let originScope = $state('');
  let busy = $state(false);
  let error = $state('');
  let note = $state('');
  let generation = 0;
  const workspacePath = $derived(store.servers[machineId]?.threads[threadId]?.workspace.path ?? '');

  export function openContextFile(context: ContextReference): void {
    if (!context.source.path || !context.source.machineId || !context.source.threadId) throw new Error('This file reference has no workspace source.');
    generation++; originScope = store.composerKey; expanded = true;
    machineId = context.source.machineId; threadId = context.source.threadId;
    path = context.source.path; lineStart = context.source.lineStart; lineEnd = context.source.lineEnd;
    reference = context; excerpt = context.text; error = ''; note = ''; busy = false;
  }
  async function load() {
    const requestGeneration = ++generation;
    const scope = originScope;
    busy = true; error = ''; note = '';
    try {
      if (scope !== store.composerKey) throw new Error('The conversation changed. Reopen the file chip.');
      for (const line of [lineStart, lineEnd]) if (line !== undefined && (!Number.isSafeInteger(line) || line < 1)) throw new Error('Line numbers must be positive integers.');
      if (lineStart !== undefined && lineEnd !== undefined && lineEnd < lineStart) throw new Error('Last line must not precede first line.');
      const { result } = await clientCall(machineId, { command: 'workspace.context', thread_id: threadId, request: { kind: 'file', path, line_start: lineStart, line_end: lineEnd } });
      if (scope !== store.composerKey || requestGeneration !== generation) return;
      reference = { version: 1, kind: 'attachment', label: path.slice(0, 512), mode: 'captured', capturedAt: Date.now(), text: result.text,
        source: { machineId, threadId, path: result.path ?? path, lineStart: result.line_start ?? undefined, lineEnd: result.line_end ?? undefined } };
      excerpt = result.text;
      if (result.truncated) note = 'The server bounded this result. Select a smaller file range to capture the omitted content.';
    } catch (cause) { if (requestGeneration === generation) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (requestGeneration === generation) busy = false; }
  }
  async function insert() {
    if (!reference || busy || !excerpt.trim()) return;
    busy = true; error = '';
    const requestGeneration = generation;
    try {
      await insertContext({ ...reference, mode: 'captured', capturedAt: Date.now(), text: excerpt }, originScope);
      if (requestGeneration === generation) expanded = false;
    } catch (cause) { if (requestGeneration === generation) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (requestGeneration === generation) busy = false; }
  }
</script>

{#if expanded}
  <div class="picker menu-surface" role="dialog" aria-label="Preview file context" tabindex="-1" onkeydown={(event) => { if (event.key === 'Escape') { expanded = false; event.stopPropagation(); } }}>
    <header><strong>{path}</strong><button type="button" onclick={() => { expanded = false; }} aria-label="Close file preview">×</button></header>
    <div class="range"><label>First line<input type="number" min="1" step="1" bind:value={lineStart} /></label><label>Last line<input type="number" min={lineStart ?? 1} step="1" bind:value={lineEnd} /></label></div>
    {#if workspacePath}<OpenInEditor {machineId} path={`${workspacePath.replace(/\/$/, '')}/${path}`} />{/if}
    <button type="button" disabled={busy} onclick={load}>{busy ? 'Reading…' : 'Load file range'}</button>
    {#if reference}<label>Captured excerpt · edit to narrow<textarea rows="7" bind:value={excerpt}></textarea></label>{/if}
    {#if note}<p role="status">{note}</p>{/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    <footer><span>Only your selected excerpt is sent.</span><button type="button" disabled={busy || !reference || !excerpt.trim()} onclick={insert}>Insert context</button></footer>
  </div>
{/if}

<style>
  button, input, textarea { font: inherit; color: var(--text); }
  button { border: 1px solid var(--border); border-radius: 6px; padding: 5px 9px; background: var(--panel); cursor: pointer; }
  button:disabled { opacity: .5; cursor: default; }
  button:focus-visible, input:focus-visible, textarea:focus-visible { outline: 2px solid var(--accent); }
  .picker { position: fixed; top: 50%; left: 50%; transform: translate(-50%, -50%); z-index: 90; box-sizing: border-box; width: min(460px, calc(100vw - 32px)); max-height: min(80vh, calc(100dvh - 32px)); overflow: auto; overscroll-behavior: contain; padding: 14px; display: grid; gap: 10px; box-shadow: 0 12px 36px #0005; }
  header, footer, .range { display: flex; gap: 10px; align-items: center; justify-content: space-between; }
  label { display: grid; gap: 4px; font-size: var(--fs-sm); min-width: 0; }
  input, textarea { width: 100%; box-sizing: border-box; background: var(--panel); border: 1px solid var(--border); border-radius: 5px; padding: 6px; }
  .range label { flex: 1; }
  textarea { resize: vertical; font-family: var(--mono); }
  p, footer span { margin: 0; color: var(--muted); font-size: var(--fs-xs); }
  .error { color: var(--bad); }
</style>
