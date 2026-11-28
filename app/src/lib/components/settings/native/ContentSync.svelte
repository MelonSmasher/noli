<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import type { NativeResource, NativeResourceKind } from "@melonsmasher/noli-contracts";
  import type { NativeSettingsController } from "$lib/native-settings.svelte";
  import { store } from "$lib/store.svelte";

  type Candidate = { author: string; sequence: number; digest: string | null; tombstone: boolean; content: string | null };
  type ContentItem = {
    kind: NativeResourceKind; path: string; status: "pending" | "accepted" | "conflict" | "unsupported";
    accepted_revision: string | null; accepted: { author: string; sequence: number } | null;
    local_revision: string | null; local_error: string | null; error: string | null; candidates: Candidate[];
  };
  type ContentStatus = {
    profile: string; revision: string; items: ContentItem[]; eligible_kinds: NativeResourceKind[];
    excluded: { kind: NativeResourceKind; reason: string }[]; opt_in: boolean;
  };
  let { controller, kind, selected, disabled = false, busy = $bindable(false), onmaterialized }: {
    controller: NativeSettingsController; kind: NativeResourceKind; selected: NativeResource | null;
    disabled?: boolean; busy?: boolean; onmaterialized: (path: string) => Promise<void>;
  } = $props();
  const portableKinds: NativeResourceKind[] = ["agents", "skills", "rules", "commands", "prompts", "context", "watchdog", "themes", "keybindings"];
  let status = $state<ContentStatus | null>(null);
  let error = $state("");
  let notice = $state("");
  let generation = 0;
  let alive = true;
  const eligible = $derived(status ? status.eligible_kinds.includes(kind) : portableKinds.includes(kind));
  const excludedReason = $derived(status?.excluded.find(item => item.kind === kind)?.reason);
  const items = $derived(status?.items.filter(item => item.kind === kind) ?? []);
  const publishable = $derived(!!selected && selected.kind === kind && selected.editable && !selected.executable && selected.content !== null);
  const locked = $derived(disabled || busy);
  const local = $derived((store.machine(controller.machineId)?.machine.transport.kind ?? (controller.machineId === "local" ? "local" : "")) === "local");

  $effect(() => {
    controller; controller.machineId; controller.profile; kind;
    untrack(() => {
      ++generation; status = null; error = ""; notice = ""; busy = false;
      if (controller.machineId) void refresh();
    });
  });
  onDestroy(() => { alive = false; ++generation; });
  $effect(() => {
    selected?.path; selected?.revision;
    untrack(() => { if (status && !busy) void refresh(); });
  });

  function target() {
    const owner = controller, machine = controller.machineId, profile = controller.profile, resourceKind = kind, current = generation;
    return { profile, current: () => alive && owner === controller && machine === controller.machineId && profile === controller.profile && resourceKind === kind && current === generation };
  }
  function readStatus(response: Awaited<ReturnType<NativeSettingsController["request"]>>, profile: string): ContentStatus {
    if (response.kind !== "workflow") throw new Error("Unexpected portable content result.");
    const data = response.data as ContentStatus;
    if (!data || data.profile !== profile || !Array.isArray(data.items) || !Array.isArray(data.eligible_kinds) || !Array.isArray(data.excluded)) {
      throw new Error("The machine returned an invalid portable content inventory.");
    }
    return data;
  }
  async function refresh() {
    if (busy) return;
    const scope = target();
    busy = true; error = "";
    try {
      const response = await controller.request({ action: "content_status" });
      if (scope.current()) status = readStatus(response, scope.profile);
    } catch (cause) { if (scope.current()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (scope.current()) busy = false; }
  }
  async function change(request: Parameters<NativeSettingsController["request"]>[0], message: string, materializePath?: string) {
    if (locked) return;
    const scope = target();
    busy = true; error = ""; notice = "";
    try {
      const response = await controller.request(request);
      if (!scope.current()) return;
      status = readStatus(response, scope.profile);
      notice = message;
      if (materializePath) await onmaterialized(materializePath);
      if (!scope.current()) return;
      const refreshed = await controller.request({ action: "content_status" });
      if (scope.current()) status = readStatus(refreshed, scope.profile);
    } catch (cause) { if (scope.current()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (scope.current()) busy = false; }
  }
  async function publish() {
    if (!selected || !publishable || !status || locked) return;
    if (!window.confirm(`Publish ${selected.path} to Mesh Global?\n\nShare only text without secrets or local paths. Other machines must accept it.`)) return;
    await change({ action: "content_publish", kind, path: selected.path, expected: selected.revision, confirmed: true }, "Published. Each machine must accept it.");
  }
  async function accept(item: ContentItem) {
    if (!local || locked || item.candidates.length !== 1 || item.local_error || item.status === "unsupported" || typeof item.local_revision === "undefined") return;
    const candidate = item.candidates[0];
    if (!candidate || (!candidate.tombstone && candidate.content === null)) return;
    const action = candidate.tombstone ? (item.local_revision ? "Delete this machine’s current file" : "Accept that this machine’s file should remain absent") : (item.local_revision ? "Replace this machine’s current file" : "Create this machine’s private file");
    if (!window.confirm(`${action}: ${item.path}?\n\nFrom ${candidate.author}, revision ${candidate.sequence}. ${candidate.tombstone ? "This can't be undone." : "Only accept instructions you trust."}`)) return;
    await change({ action: "content_accept", kind: item.kind, path: item.path, author: candidate.author, sequence: candidate.sequence, expected: item.local_revision, confirmed: true }, candidate.tombstone ? "Removal accepted on this machine." : "Content accepted and validated on this machine.", item.path);
  }
  async function resolve(item: ContentItem, candidate: Candidate) {
    if (locked || item.status === "unsupported" || (!candidate.tombstone && candidate.content === null)) return;
    if (!window.confirm(`Use ${candidate.tombstone ? "the removal" : "the version"} from ${candidate.author} (revision ${candidate.sequence}) for ${item.path}?\n\nThis replaces the competing versions. Each machine must still accept it.`)) return;
    await change({ action: "content_resolve", kind: item.kind, path: item.path, author: candidate.author, sequence: candidate.sequence, confirmed: true }, "Conflict resolved. Each machine must accept it.");
  }
  async function remove(item: ContentItem) {
    if (locked || item.status === "unsupported") return;
    if (!window.confirm(`Publish a Mesh Global removal for ${item.path}?\n\nNo file is deleted until each machine accepts the removal.`)) return;
    await change({ action: "content_remove", kind: item.kind, path: item.path, confirmed: true }, "Removal published. Accept it here to delete the local file.");
  }
  function localStatus(item: ContentItem): string {
    if (item.local_error) return "Local state unavailable";
    if (typeof item.local_revision === "undefined") return "Refresh to inspect local state";
    if (item.candidates.length !== 1) return item.local_revision ? "Local file exists · conflict not applied" : "Local file absent · conflict not applied";
    const candidate = item.candidates[0];
    if (!candidate) return "No desired revision available";
    if (candidate.tombstone) return item.local_revision ? "Local file remains · deletion requires acceptance" : "Local file absent";
    if (!item.local_revision) return "Not installed on this machine";
    if (item.local_revision !== candidate.digest) return "Local file differs from desired content";
    return item.status === "accepted" ? "Local file matches accepted content" : "Local file matches · acceptance still required";
  }
</script>

<details class="content-sync">
  <summary><span>Portable authored content</span><span class="scope-tag">Mesh Global · opt-in</span></summary>
  <div class="intro">
    <p>Share one saved file with other machines. Each must accept it before anything changes.</p>
  </div>
  {#if !eligible}
    <p class="local-only"><strong>Local-only resource.</strong> {excludedReason ?? "Secrets and executable definitions can't be shared."}</p>
  {:else}
    <p class="policy">Only text without secrets, local paths or executable config can be shared.</p>
    <div class="publish-bar">
      <div><strong>{selected?.path ?? "Choose a saved file to publish"}</strong><small>{publishable ? "Publishes the saved version." : "Open a shareable file in the editor first."}</small></div>
      <button class="btn sm" disabled={locked || !status || !publishable} onclick={publish}>Publish to Mesh Global</button>
    </div>
    {#if disabled}<p class="hint">Finish or discard local edits before changing synchronized content.</p>{/if}
    <div class="inventory-heading"><h4>Desired Oh My Pi files</h4><button class="btn ghost sm" disabled={locked} onclick={refresh}>Refresh content status</button></div>
    {#if busy}<p class="hint" role="status">Loading or updating portable content…</p>{/if}
    {#each items as item (`${item.kind}/${item.path}`)}
      {@const candidate = item.candidates.length === 1 ? item.candidates[0] : undefined}
      <article class="content-item" aria-label={`Synchronized ${item.path}`}>
        <header><strong>{item.path}</strong><span class="status" class:conflict={item.status === "conflict"}>{item.status}</span></header>
        <p class="local-state">{localStatus(item)}</p>
        <dl class="revisions"><div><dt>Local digest</dt><dd class="mono">{item.local_revision ?? "Absent / unavailable"}</dd></div><div><dt>Last accepted</dt><dd class="mono">{item.accepted ? `${item.accepted.author} · revision ${item.accepted.sequence}` : "Not accepted here"}</dd></div></dl>
        {#if item.error}<p class="error" role="alert">{item.error}</p>{/if}
        {#if item.local_error}<p class="error" role="alert">Target validation: {item.local_error}. No file will be changed.</p>{/if}
        {#each item.candidates as candidate (`${candidate.author}/${candidate.sequence}`)}
          <details class="candidate">
            <summary><span>{candidate.tombstone ? "Desired removal" : "Review desired content"}</span><small>Revision {candidate.sequence} · {candidate.author}</small></summary>
            <dl class="revisions"><div><dt>Author</dt><dd class="mono">{candidate.author}</dd></div><div><dt>Desired digest</dt><dd class="mono">{candidate.digest ?? "Tombstone · no content"}</dd></div></dl>
            {#if candidate.tombstone}<p>Removes this path only after a separate confirmed acceptance on this machine.</p>
            {:else if candidate.content !== null}<textarea class="preview mono" readonly rows="10" spellcheck="false" value={candidate.content} aria-label={`Incoming content by ${candidate.author}, revision ${candidate.sequence}`}></textarea>
            {:else}<p class="error">Preview unavailable. Do not accept content you cannot review.</p>{/if}
            {#if item.candidates.length > 1}<button class="btn ghost sm" disabled={locked || item.status === "unsupported" || (!candidate.tombstone && candidate.content === null)} onclick={() => resolve(item, candidate)}>Choose this revision to resolve</button>{/if}
          </details>
        {/each}
        <div class="item-actions">
          {#if candidate}
            <button class="btn sm" disabled={!local || locked || !!item.local_error || typeof item.local_revision === "undefined" || item.status === "unsupported" || (!candidate.tombstone && candidate.content === null) || (item.status === "accepted" && (candidate.tombstone ? !item.local_revision : item.local_revision === candidate.digest))} onclick={() => accept(item)}>{candidate.tombstone ? "Accept removal on this machine" : "Accept on this machine"}</button>
          {:else if item.candidates.length > 1}<p class="hint">Choose a candidate above to resolve before accepting.</p>{/if}
          <button class="btn ghost sm" disabled={locked || item.status === "unsupported" || (item.candidates.length === 1 && item.candidates[0]?.tombstone === true)} onclick={() => remove(item)}>Remove from Mesh Global</button>
        </div>
        {#if !local}<p class="hint">Accept or remove this on that machine.</p>{/if}
      </article>
    {:else}{#if status}<p class="empty">No desired {kind} files for Oh My Pi. Publish a saved authored file to opt it in.</p>{/if}{/each}
  {/if}
  {#if notice}<p class="notice" role="status">{notice}</p>{/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
</details>

<style>
  .content-sync { margin-top: 20px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--panel); padding: 14px 16px; }
  summary { cursor: pointer; font-size: var(--fs-xs); font-weight: 600; color: var(--text); }
  .scope-tag { display: inline-block; margin-left: 10px; font-size: var(--fs-xs); font-weight: 400; color: var(--muted); }
  p, small, dt, dd { font-size: var(--fs-xs); line-height: 1.6; }
  p { color: var(--muted); margin: 8px 0; }
  strong, h4 { color: var(--text); font-size: var(--fs-xs); }
  .intro { margin-top: 12px; }
  .policy { border-left: 2px solid var(--border); padding-left: 10px; }
  .publish-bar { display: flex; align-items: center; justify-content: space-between; gap: 16px; margin: 16px 0; padding: 12px; border-radius: var(--radius); background: var(--panel-active); }
  .publish-bar > div { min-width: 0; }
  .publish-bar strong, .publish-bar small { display: block; overflow-wrap: anywhere; }
  small, dt { color: var(--muted); }
  button { flex-shrink: 0; }
  .inventory-heading { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 10px; margin: 18px 0 10px; }
  h4 { margin: 0; font-weight: 600; }
  .content-item { border-top: 1px solid var(--border); padding: 14px 0; }
  header { display: flex; align-items: start; justify-content: space-between; gap: 12px; }
  header strong { overflow-wrap: anywhere; }
  .status { border: 1px solid var(--border); border-radius: var(--radius); padding: 2px 7px; color: var(--muted); font-size: var(--fs-xs); white-space: nowrap; }
  .status.conflict { color: var(--accent); border-color: var(--accent); }
  .revisions { display: grid; gap: 6px; margin: 10px 0; }
  .revisions > div { display: grid; grid-template-columns: 100px minmax(0, 1fr); gap: 8px; }
  dd { margin: 0; color: var(--text); overflow-wrap: anywhere; }
  .candidate { margin: 8px 0; padding: 10px; border: 1px solid var(--border); border-radius: var(--radius); }
  .candidate summary small { margin-left: 10px; font-weight: 400; }
  .preview { display: block; width: 100%; box-sizing: border-box; resize: vertical; overflow: auto; max-height: 300px; margin: 12px 0; padding: 12px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel-active); color: var(--text); font-size: var(--fs-xs); line-height: 1.6; }
  .item-actions { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; margin-top: 12px; }
  .error, .notice, .local-only { border-left: 2px solid var(--muted); padding: 8px 10px; }
  .notice { border-color: var(--accent); color: var(--text); }
  .hint, .empty { font-size: var(--fs-xs); }
  summary:focus-visible, .preview:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; border-radius: var(--radius); }
  @media (max-width: 650px) { .content-sync { padding: 12px; } .publish-bar { align-items: stretch; flex-direction: column; gap: 10px; } .publish-bar button { align-self: start; } .revisions > div { grid-template-columns: 1fr; gap: 0; } .scope-tag { margin-left: 6px; } }
</style>
