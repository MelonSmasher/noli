<script lang="ts">
  import { onDestroy } from "svelte";
  import type { TimelineBody } from "@melonsmasher/noli-contracts";
  import { attachmentCancel, attachmentSave } from "$lib/api";
  import { formatSize } from "$lib/format";
  import Icon from "./Icon.svelte";

  let { body, machineId, threadId, downloading = $bindable(false) }: {
    body: Extract<TimelineBody, { kind: "attachment" }>;
    machineId: string | null;
    threadId: string | null;
    downloading?: boolean;
  } = $props();

  let requestId = $state<string | null>(null);
  let cancelling = $state(false);
  let error = $state<string | null>(null);
  let status = $state<string | null>(null);
  let disposed = false;
  const sizeLabel = $derived(formatSize(body.size));

  async function download() {
    if (requestId || !machineId || !threadId) return;
    // Capture ownership before the native dialog opens. Changing threads never
    // redirects a running download to another machine or conversation.
    const machine = machineId;
    const thread = threadId;
    const attachment = body;
    const request = crypto.randomUUID();
    requestId = request;
    downloading = true;
    cancelling = false;
    error = null;
    status = null;
    try {
      const saved = await attachmentSave(machine, thread, attachment.attachment_id, attachment.name, attachment.size, request);
      if (!disposed) status = saved ? "Saved to your device." : "Download cancelled. No file was changed.";
    } catch (err) {
      if (!disposed) error = err instanceof Error ? err.message : String(err);
    } finally {
      if (!disposed) {
        requestId = null;
        downloading = false;
        cancelling = false;
      }
    }
  }

  async function cancel() {
    const request = requestId;
    if (!request || cancelling) return;
    cancelling = true;
    error = null;
    try {
      await attachmentCancel(request);
      // The original save promise reports whether cancellation won the race
      // with the atomic commit; never claim cancellation if the save finished.
    } catch (err) {
      if (!disposed && requestId === request) {
        error = `Could not cancel: ${err instanceof Error ? err.message : String(err)}`;
        cancelling = false;
      }
    }
  }

  onDestroy(() => {
    disposed = true;
    if (requestId) void attachmentCancel(requestId).catch(() => {});
  });
</script>

<section class="attachment-card" aria-label={`Attachment: ${body.name}`} aria-busy={requestId !== null}>
  <div class="attachment-head">
    <span class="file-icon"><Icon name="hard-drive" size={20} /></span>
    <div class="file-info">
      <span class="file-name">{body.name}</span>
      <span class="file-size" aria-label={`${body.size.toLocaleString()} bytes`}>{sizeLabel}</span>
    </div>
    <button type="button" class="download" onclick={download} disabled={requestId !== null || !machineId || !threadId} aria-label={`Download ${body.name}`}>
      {#if requestId}<span class="spinner sm" aria-hidden="true"></span>{:else}<Icon name="download" size={14} />{/if}
      <span>{requestId ? "Downloading…" : "Download"}</span>
    </button>
  </div>
  {#if body.caption}<p class="caption">{body.caption}</p>{/if}
  {#if requestId}
    <div class="download-state">
      <span role="status">{cancelling ? "Cancelling download…" : "Choose where to save; the download stays on your device."}</span>
      <button type="button" class="cancel" disabled={cancelling} onclick={cancel}>Cancel</button>
    </div>
  {:else if status}
    <p class="status" role="status">{status}</p>
  {/if}
  {#if error}<p class="error" role="alert">Download failed: {error}</p>{/if}
  {#if !machineId || !threadId}<p class="status" role="status">Open the owning conversation to download this file.</p>{/if}
</section>

<style>
  .attachment-card { width: 100%; max-width: 560px; padding: 12px 14px; border: 1px solid var(--border); border-radius: 10px; background: var(--panel); }
  .attachment-head { display: flex; align-items: center; gap: 10px; min-width: 0; }
  .file-icon { display: inline-flex; flex-shrink: 0; color: var(--muted); }
  .file-info { display: flex; flex-direction: column; gap: 2px; min-width: 0; flex: 1; }
  .file-name { color: var(--text); font-size: var(--fs-sm); font-weight: 500; overflow-wrap: anywhere; }
  .file-size { color: var(--muted); font-size: var(--fs-xs); }
  .download { display: inline-flex; flex-shrink: 0; align-items: center; justify-content: center; gap: 6px; padding: 6px 9px; border: 1px solid var(--border); border-radius: 6px; background: var(--panel-raised); color: var(--text); font-size: var(--fs-xs); }
  .download:hover:not(:disabled), .cancel:hover:not(:disabled) { background: var(--panel-hover); }
  .download:disabled { opacity: .65; }
  button:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  .caption { margin: 9px 0 0; color: var(--text-2); font-size: var(--fs-sm); white-space: pre-wrap; overflow-wrap: anywhere; }
  .download-state { display: flex; align-items: center; justify-content: space-between; gap: 10px; margin-top: 9px; color: var(--muted); font-size: var(--fs-xs); }
  .cancel { flex-shrink: 0; padding: 4px 8px; border: 1px solid var(--border); border-radius: 6px; background: transparent; color: var(--text-2); font-size: var(--fs-xs); }
  .status, .error { margin: 9px 0 0; font-size: var(--fs-xs); overflow-wrap: anywhere; }
  .status { color: var(--muted); }
  .error { color: var(--bad); }
  @media (max-width: 480px) {
    .attachment-head { flex-wrap: wrap; }
    .file-info { flex-basis: calc(100% - 40px); }
    .download { margin-left: 30px; }
  }
</style>
