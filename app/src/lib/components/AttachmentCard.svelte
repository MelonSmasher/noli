<script lang="ts">
  import type { TimelineBody } from "@melonsmasher/noli-contracts";
  import { attachmentNavigation } from "$lib/attachment-navigation";
  import { formatSize } from "$lib/format";
  import Icon from "./Icon.svelte";

  let { body, machineId, threadId }: {
    body: Extract<TimelineBody, { kind: "attachment" }>;
    machineId: string | null;
    threadId: string | null;
  } = $props();
  const actions = attachmentNavigation();
  const sizeLabel = $derived(formatSize(body.size));
</script>

<section class="attachment-card" aria-label={`Attachment: ${body.name}`}>
  <span class="file-icon"><Icon name="hard-drive" size={20} /></span>
  <div class="file-info">
    <span class="file-name">{body.name}</span>
    <span class="file-size" aria-label={`${body.size.toLocaleString()} bytes`}>{sizeLabel}</span>
    {#if body.caption}<p class="caption">{body.caption}</p>{/if}
  </div>
  {#if machineId && threadId && actions}
    <a href="#attachment-download" onclick={(event) => {
      event.preventDefault();
      if (machineId && threadId) actions.openAttachment(body, machineId, threadId);
    }}>Open download</a>
  {:else}
    <span class="file-size">Open the owning conversation to download this file.</span>
  {/if}
</section>

<style>
  .attachment-card { display: flex; align-items: center; gap: 10px; width: 100%; max-width: 560px; padding: 12px 14px; border: 1px solid var(--border); border-radius: 10px; background: var(--panel); }
  .file-icon { display: inline-flex; flex-shrink: 0; color: var(--muted); }
  .file-info { display: flex; flex-direction: column; gap: 2px; min-width: 0; flex: 1; }
  .file-name { color: var(--text); font-size: var(--fs-sm); font-weight: 500; overflow-wrap: anywhere; }
  .file-size { color: var(--muted); font-size: var(--fs-xs); }
  .caption { margin: 6px 0 0; color: var(--text-2); font-size: var(--fs-sm); white-space: pre-wrap; overflow-wrap: anywhere; }
  a { flex-shrink: 0; color: var(--accent); font-size: var(--fs-xs); }
  a:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  @media (max-width: 480px) { .attachment-card { flex-wrap: wrap; } }
</style>
