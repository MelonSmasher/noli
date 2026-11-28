<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { clientCall, UiError } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { settingsScope } from "$lib/settings-scope.svelte";
  import type { RepositoryIdentity } from "@melonsmasher/noli-contracts";

  let { onclose, onpending }: { onclose: () => void; onpending: () => void } = $props();
  const owner = untrack(() => store.open);
  const initial = untrack(() => store.workspaceGit);
  let dialog = $state<HTMLDialogElement | null>(null);
  let live = true;
  let titleInput = $state<HTMLInputElement | null>(null);
  let title = $state(untrack(() => store.openSummary?.title ?? ""));
  let body = $state("");
  let base = $state(initial?.default_branch ?? "");
  let headRemote = $state(initial?.remotes.length === 1 ? initial.remotes[0]?.name ?? "" : initial?.upstream?.split("/")[0] ?? initial?.remotes[0]?.name ?? "");
  let targetRemote = $state(initial?.target?.remote ?? "");
  let draft = $state(true);
  let publish = $state(false);
  let error = $state<string | null>(null);
  let submitting = $state(false);
  const targets = $derived.by(() => {
    const identities: RepositoryIdentity[] = [];
    if (initial?.target) identities.push(initial.target);
    for (const remote of initial?.remotes ?? []) {
      if (remote.identity?.forge && !identities.some(identity => identity.remote === remote.identity?.remote)) identities.push(remote.identity);
    }
    return identities;
  });
  const head = $derived(initial?.remotes.find(remote => remote.name === headRemote));
  const target = $derived(targets.length === 1 ? targets[0] : targets.find(identity => identity.remote === targetRemote));
  const current = $derived(!!owner && store.open === owner && store.isConnected(owner.machineId) && !store.openReadOnly && !store.viewingSuperseded && !store.closing);
  let accountState = $state<"unknown" | "ready" | "required">("unknown");
  let accountNotice = $state("");
  const server = $derived(owner ? store.servers[owner.machineId] : undefined);
  const publication = $derived(server?.info?.forges);
  const accounts = $derived(publication?.flatMap(connection => connection.accounts));
  const accountStamp = $derived(JSON.stringify([server?.generation, server?.info?.server_id, publication, current]));
  const accountSource = $derived({ target, server, publication, accounts, threadOwner: store.open, stamp: accountStamp });
  const prepareStamp = $derived(JSON.stringify([store.openSummary?.binding_id, store.workspaceGit?.target, store.workspaceGit?.head]));
  const prepareSource = $derived({ accountSource, stamp: prepareStamp });
  $effect.pre(() => { void prepareSource; untrack(() => { submitting = false; error = null; }); });
  $effect(() => {
    const captured = accountSource;
    untrack(() => { accountState = "unknown"; accountNotice = ""; });
    if (!owner || !current || !target) return;
    const repository = target.origin && target.stable ? { origin: target.origin, id: target.stable } : null;
    if (!repository) { accountState = "required"; accountNotice = "Connect this repository to a forge account."; return; }
    void clientCall(owner.machineId, { command: "forge", request: { op: "cache_context", repository } }).then(({ result }) => {
      if (!live || captured !== accountSource) return;
      if (result.op !== "cache_context") throw new Error("The acting account is unavailable.");
      const account = captured.publication?.find(connection => connection.origin.id === repository.origin)?.accounts.find(value => value.id === result.result.account && value.authorization_generation === result.result.authorization_generation);
      accountState = account?.state === "ready" ? "ready" : account ? "required" : "unknown";
      if (accountState !== "ready") accountNotice = account ? "Choose or reconnect the acting forge account." : "Acting account details are unavailable. Reopen this dialog to try again.";
    }).catch(cause => {
      if (!live || captured !== accountSource) return;
      const required = cause instanceof UiError && (cause.code === "forge_actor_missing" || cause.class === "auth");
      accountState = required ? "required" : "unknown";
      accountNotice = required ? "Choose or reconnect the acting forge account." : "Could not load the acting account. Reopen this dialog to try again.";
    });
  });

  onMount(() => {
    const focused = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    dialog?.showModal(); titleInput?.focus();
    return () => { live = false; dialog?.close(); focused?.focus(); };
  });
  $effect(() => { if (!current) onclose(); });

  function connect() {
    if (!owner || !current) return;
    settingsScope.select(owner.machineId);
    store.settingsSection = "source_control";
    store.view = "settings";
    onclose();
  }
  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!current || !owner || accountState !== "ready" || !initial?.branch || !head || !target || submitting || store.gitBusy) return;
    submitting = true; error = null;
    const captured = prepareSource;
    try {
      const result = await store.runGitAction({ action: "create_change", remote: head.name, target,
        base: base.trim(), title: title.trim(), body, draft, publish, expected_branch: initial.branch,
        expected_remote_url: head.push_url, expected_upstream: initial.upstream });
      if (!live || !current || captured !== prepareSource || store.open !== owner) return;
      if (result?.approval) {
        // The server owns the pending prompt; return to the actual approval dock.
        onpending();
      } else error = result?.error ?? store.gitError ?? "Review approval was not prepared. Refresh the repository and try again.";
    } catch (cause) { if (live && current && captured === prepareSource) error = cause instanceof Error ? cause.message : "Could not prepare review approval."; }
    finally { if (live && current && captured === prepareSource) submitting = false; }
  }
</script>

<dialog bind:this={dialog} class="review-dialog" aria-labelledby="create-review-heading" oncancel={event => { event.preventDefault(); onclose(); }}>
  <form onsubmit={submit}>
    <h2 id="create-review-heading">Create review</h2>
    <p class="context">{initial?.branch ?? "Detached HEAD"}</p>
    <label>Title<input bind:this={titleInput} bind:value={title} required disabled={submitting} /></label>
    <label>Description<textarea bind:value={body} rows="5" disabled={submitting}></textarea></label>
    {#if (initial?.remotes.length ?? 0) > 1 || targets.length > 1}<div class="destinations">
      {#if (initial?.remotes.length ?? 0) > 1}<label>Head remote<select bind:value={headRemote} disabled={submitting} required>{#each initial?.remotes ?? [] as remote}<option value={remote.name}>{remote.name}</option>{/each}</select></label>{/if}
      {#if targets.length > 1}<label>Target repository<select bind:value={targetRemote} disabled={submitting} required>{#each targets as identity}<option value={identity.remote}>{identity.path} ({identity.remote})</option>{/each}</select></label>{/if}
    </div>{/if}
    <label>Target branch<input bind:value={base} required disabled={submitting} /></label>
    <label class="check"><input type="checkbox" bind:checked={draft} disabled={submitting} />Create as draft</label>
    <label class="check"><input type="checkbox" bind:checked={publish} disabled={submitting} />Publish this branch first</label>
    {#if publish && head}<p class="destination">Git will push to {head.push_url}. Review creation still requires approval.</p>{/if}
    {#if accountState === "required"}<p class="destination">{accountNotice}</p><button class="text-button" type="button" onclick={connect} disabled={submitting}>Choose forge account</button>{/if}
    {#if accountState === "unknown"}<p class="destination" role="status">{accountNotice || "Loading acting account…"}</p>{/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    <footer><button class="btn ghost" type="button" onclick={onclose}>Cancel</button><button class="btn primary" type="submit" disabled={!current || accountState !== "ready" || submitting || store.gitBusy || !initial?.branch || !head || !target || !title.trim() || !base.trim()}>{submitting ? "Requesting approval…" : "Request approval"}</button></footer>
  </form>
</dialog>

<style>
  .review-dialog { width: min(520px, calc(100vw - 32px)); max-height: calc(100dvh - 32px); overflow: auto; padding: 20px; border: 1px solid var(--border-strong); border-radius: var(--radius-lg); background: var(--panel); color: var(--text); }
  .review-dialog::backdrop { background: rgb(0 0 0 / 58%); backdrop-filter: blur(3px); }
  h2 { margin: 0; font-size: var(--fs-md); }
  .context { margin: 6px 0 16px; color: var(--muted); overflow-wrap: anywhere; }
  label { display: flex; flex-direction: column; gap: 5px; margin-bottom: 12px; font-size: var(--fs-sm); }
  input:not([type="checkbox"]), select, textarea { width: 100%; min-width: 0; padding: 8px; border: 1px solid var(--border-strong); border-radius: var(--radius-sm); background: var(--bg); color: var(--text); font: inherit; }
  textarea { resize: vertical; }
  .destinations { display: grid; grid-template-columns: 1fr 2fr; gap: 12px; }
  .check { flex-direction: row; align-items: center; gap: 8px; }
  .destination, .error { font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .destination { color: var(--text-2); }
  .error { color: var(--bad); }
  footer { display: flex; justify-content: flex-end; gap: 8px; margin-top: 18px; }
  @media (max-width: 420px) { .destinations { grid-template-columns: 1fr; gap: 0; } }
</style>
