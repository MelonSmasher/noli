<script lang="ts">
  import { untrack } from "svelte";
  import { openLink } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { issueFetchLabel, issueHandleKey, type IssueReadSelection } from "$lib/forge-issues";
  import { ReleaseReader, prepareRelease, releaseActionLabel, releaseAssetRequest, releaseRevision, selectReleaseFile } from "$lib/forge-releases";
  import type { ForgeRelease, ForgeReleaseData, ForgeReleaseAccess, ForgeReleaseCapability, ForgeReleaseWrite, ForgeReleasesResponse, ForgeResourceHandle, ForgeSelectedReleaseAsset, ForgeReleaseTag, ForgeReleaseAssetDigest } from "@melonsmasher/noli-contracts";
  import { styledSelect } from "$lib/styled-select";

  let { selection, connected, publication, onprepared }: { selection: IssueReadSelection | null; connected: boolean; publication: unknown; onprepared?: (operationId: string) => void } = $props();
  const reader = new ReleaseReader(() => publication);
  let scope = 0;
  let selectionEpoch = 0;
  let alive = true;
  $effect(() => () => { alive = false; scope++; selectionEpoch++; });
  let response = $state<ForgeReleasesResponse | null>(null);
  let target = $state<ForgeResourceHandle | null>(null);
  let capabilities = $state<ForgeReleaseAccess[]>([]);
  let selected = $state<ForgeRelease | null>(null);
  let observedTag = $state<ForgeReleaseTag | null>(null);
  let tagOwner = $state.raw<ForgeRelease | null>(null);
  let asset = $state<ForgeSelectedReleaseAsset | null>(null);
  let storedDownloads = $state<Array<{ ticket: string; name: string }>>([]);
  let handedFiles = $state<ForgeSelectedReleaseAsset[]>([]);
  let assetPage = $state<Extract<ForgeReleaseData, { type: "assets" }>["value"] | null>(null);
  let assetPageNumber = $state(1);
  let page = $state(1);
  let offline = $state(false);
  let busy = $state(false);
  let error = $state("");
  let notice = $state("");
  let composing = $state(false);
  let editing = $state(false);
  let name = $state("");
  let body = $state("");
  let tag = $state("");
  let commit = $state("");
  let draft = $state(true);
  let prerelease = $state(false);
  let packageName = $state("");
  let packageVersion = $state("");
  let localMode = $state<"server" | "signed" | "annotated" | "push">("server");
  let message = $state("");
  let remote = $state("");
  let remoteUrl = $state("");
  let objectSha = $state("");
  const workspace = $derived(selection?.owner.type === "thread" && store.open?.machineId === selection.machineId && store.open.id === selection.owner.thread_id ? store.workspaceGit : null);
  const server = $derived(selection ? store.servers[selection.machineId] : undefined);
  const forges = $derived(server?.info?.forges);
  const accounts = $derived(forges?.flatMap(connection => connection.accounts));
  const threadOwner = $derived(selection?.owner.type === "thread" ? store.open : null);
  const sourceKey = $derived(JSON.stringify([selection, connected, server?.generation, server?.info?.server_id, forges,
    selection?.owner.type === "thread" ? [store.open?.key, store.openSummary?.binding_id, store.openReadOnly, store.viewingSuperseded, store.closing, workspace?.target, workspace?.head] : null]));
  const source = $derived({ key: sourceKey, server, publication, forges, accounts, threadOwner });
  const currentTag = $derived(selected && tagOwner === selected && observedTag && tagMatches(observedTag, selected) ? observedTag : null);
  $effect.pre(() => {
    const observation = currentTag, name = tag, targetSha = commit;
    untrack(() => { objectSha = observation && observation.name === name && observation.target_sha === targetSha ? observation.object_sha ?? "" : ""; });
  });
  const github = $derived(target?.repository.provider === "github");
  const releases = $derived(response?.snapshot.data.type === "list" ? response.snapshot.data.value : null);
  const fresh = $derived(connected && !offline && response?.snapshot.freshness.state === "fresh");
  const canWrite = $derived(!!selection && !!target && fresh && !busy && (selection.owner.type !== "thread" || !!workspace && !store.openReadOnly && !store.viewingSuperseded && !store.closing));

  $effect(() => {
    void source;
    untrack(() => {
      scope++; selectionEpoch++;
      reader.reset(connected ? selection : null);
      response = null; target = null; capabilities = []; selected = null; observedTag = null; tagOwner = null; asset = null;
      assetPage = null; assetPageNumber = 1;
      storedDownloads = [];
      handedFiles = [];
      error = ""; notice = ""; busy = false; composing = false; editing = false; page = 1; offline = false;
      name = ""; body = ""; tag = ""; commit = ""; objectSha = ""; remote = ""; remoteUrl = ""; message = "";
      if (selection && connected) void load();
    });
    return () => { scope++; reader.reset(null); };
  });
  interface ReleaseRequestOwner { epoch: number; source: typeof source; selectionEpoch: number }
  function capture(): ReleaseRequestOwner { return { epoch: scope, source, selectionEpoch }; }
  function isCurrent(witness: ReleaseRequestOwner) { return alive && witness.epoch === scope && witness.source === source && witness.selectionEpoch === selectionEpoch; }
  function tagMatches(observation: ForgeReleaseTag, release: ForgeRelease) {
    return observation.name === release.tag && observation.target_sha === release.target_sha
      && observation.handle.origin === release.handle.origin && observation.handle.account === release.handle.account
      && JSON.stringify(observation.handle.repository) === JSON.stringify(release.handle.repository);
  }
  function allowed(capability: ForgeReleaseCapability): boolean {
    return capabilities.some(item => item.capability === capability && item.support.state === "supported" && item.permission.state === "allowed");
  }
  async function load() {
    selectionEpoch++;
    selected = null; observedTag = null; tagOwner = null; objectSha = ""; assetPage = null;
    const witness = capture();
    busy = true; error = "";
    try {
      const access = await reader.read("capabilities", { action: "capabilities" }, offline);
      if (!isCurrent(witness) || !access) return;
      if (access.snapshot.data.type === "capabilities") {
        target = access.snapshot.data.value.repository;
        capabilities = access.snapshot.data.value.capabilities;
      }
      const result = await reader.read("list", { action: "list", page }, offline);
      if (!isCurrent(witness) || !result) return;
      response = result;
      if (!offline && selection?.owner.type === "thread") {
        const handed = await releaseAssetRequest(selection, { action: "handovers" });
        if (isCurrent(witness) && handed.state === "handovers") handedFiles = handed.assets;
      }
    } catch (cause) { if (isCurrent(witness)) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent(witness)) busy = false; }
  }
  async function open(release: ForgeRelease) {
    selectionEpoch++;
    selected = null; observedTag = null; tagOwner = null; objectSha = ""; assetPage = null; tag = ""; commit = "";
    const witness = capture();
    busy = true; error = ""; composing = false;
    try {
      const result = await reader.read("detail", { action: "detail", tag: release.tag }, offline);
      if (!isCurrent(witness) || !result || result.snapshot.data.type !== "detail") return;
      if (result.snapshot.data.value.tag !== release.tag) throw new Error("The provider returned another release. Refresh releases.");
      selected = result.snapshot.data.value;
      tag = selected.tag; commit = selected.target_sha; name = selected.name; body = selected.body;
      draft = selected.draft; prerelease = selected.prerelease;
      prefillRemote();
      const current = selected;
      const observation = await reader.read("tag", { action: "tag", name: current.tag }, offline);
      if (!isCurrent(witness) || selected !== current) return;
      if (observation?.snapshot.data.type !== "tag") throw new Error("The selected tag is unavailable. Refresh the release.");
      const observed = observation.snapshot.data.value;
      if (!observed || !tagMatches(observed, current)) throw new Error("The selected tag changed upstream. Refresh the release.");
      observedTag = observed; tagOwner = current; objectSha = observed.object_sha ?? "";
      if (isCurrent(witness)) await loadAssets(1);
    } catch (cause) { if (isCurrent(witness)) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent(witness)) busy = false; }
  }
  async function loadAssets(page: number) {
    if (!selected) return;
    const witness = capture(), current = selected;
    busy = true; error = "";
    try {
      const result = await reader.read("assets", { action: "assets", tag: current.tag, page }, offline);
      if (!isCurrent(witness) || selected !== current || result?.snapshot.data.type !== "assets") return;
      assetPage = result.snapshot.data.value; assetPageNumber = page;
    } catch (cause) { if (isCurrent(witness) && selected === current) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent(witness) && selected === current) busy = false; }
  }
  async function propose(operation: ForgeReleaseWrite) {
    if (!selection || !target || !canWrite) return;
    const witness = capture(), captured = selection, handle = target, context = response?.context;
    busy = true; error = ""; notice = "";
    try {
      const result = await prepareRelease(captured, handle, operation);
      if (!isCurrent(witness) || !connected || offline) return;
      if (result.op !== "approval") throw new Error("The operation was not prepared for approval.");
      const prepared = result.data.operation;
      if (!context || JSON.stringify(prepared.identity.context) !== JSON.stringify(context) || issueHandleKey(prepared.identity.target) !== issueHandleKey(handle) || prepared.identity.target.web_url !== handle.web_url) throw new Error("The acting account changed. Check approval history.");
      notice = `${releaseActionLabel(operation)} is waiting for approval.`;
      composing = false;
      onprepared?.(prepared.identity.operation_id);
    } catch (cause) { if (isCurrent(witness)) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent(witness)) busy = false; }
  }
  async function save() {
    const content = { name, body, draft, prerelease };
    if (editing && selected) {
      const witness = capture(), current = selected;
      try {
        const expected_digest = await releaseRevision(current);
        if (!isCurrent(witness) || current !== selected) return;
        await propose({ action: "edit", release_id: current.id, tag: current.tag, target_sha: current.target_sha, expected_digest, content });
      } catch (cause) { if (isCurrent(witness)) error = cause instanceof Error ? cause.message : String(cause); }
    } else await propose({ action: "create", tag, target_sha: commit, content });
  }
  async function inventoryOperation(action: "publish" | "delete_release") {
    if (!selected || !canWrite) return;
    const witness = capture(), current = selected;
    const assets: ForgeReleaseAssetDigest[] = [];
    busy = true; error = "";
    let revision: string;
    try {
      let page: number | null = 1;
      for (let count = 0; page !== null; count++) {
        if (count >= 20) throw new Error("Asset inventory exceeds the publication limit.");
        const result = await reader.read("manifest", { action: "assets", tag: current.tag, page }, false);
        if (!isCurrent(witness) || selected !== current || result?.snapshot.data.type !== "assets") return;
        const inventory = result.snapshot.data.value;
        if (inventory.truncated && inventory.next_page == null) throw new Error("Asset inventory is incomplete.");
        for (const entry of inventory.items) {
          if (!entry.sha256 || entry.size == null) throw new Error("An asset has no verified digest.");
          assets.push({ name: entry.name, size: entry.size, sha256: entry.sha256 });
        }
        page = inventory.next_page ?? null;
      }
      revision = await releaseRevision(current);
    } catch (cause) { if (isCurrent(witness)) error = cause instanceof Error ? cause.message : String(cause); return; }
    finally { if (isCurrent(witness)) busy = false; }
    if (!isCurrent(witness) || selected !== current) return;
    const captured = { release_id: current.id, tag: current.tag, target_sha: current.target_sha, expected_digest: revision, assets };
    if (action === "publish") await propose({ action, ...captured });
    else await propose({ action, ...captured, confirmed: true });
  }
  async function chooseFile(file: File | undefined) {
    if (!file || !selection || busy) return;
    const witness = capture(), captured = selection;
    busy = true; error = "";
    try {
      const chosen = await selectReleaseFile(captured, file, () => isCurrent(witness));
      if (isCurrent(witness)) {
        if (asset) storedDownloads.push({ ticket: asset.selection_id, name: asset.name });
        asset = chosen;
      }
    }
    catch (cause) { if (isCurrent(witness)) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent(witness)) busy = false; }
  }
  async function download(assetId: string) {
    if (!selection || !selected || busy) return;
    const witness = capture(), captured = selection, capturedTag = selected.tag;
    busy = true; error = "";
    try {
      const result = await releaseAssetRequest(captured, { action: "download", tag: capturedTag, asset_id: assetId });
      if (isCurrent(witness) && result.state === "downloaded") {
        storedDownloads.push({ ticket: result.ticket, name: result.provenance.asset_name });
        notice = `${result.provenance.asset_name} stored privately. SHA-256 ${result.provenance.sha256}. The file was not opened or executed.`;
      }
    } catch (cause) { if (isCurrent(witness)) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent(witness)) busy = false; }
  }
  async function discard(ticket: string, name: string) {
    if (!selection || busy || !window.confirm(`Discard the private copy of ${name}? This does not delete a provider asset.`)) return;
    const witness = capture(), captured = selection;
    busy = true; error = "";
    try {
      await releaseAssetRequest(captured, { action: "discard", selection_id: ticket, confirmed: true });
      if (!isCurrent(witness)) return;
      storedDownloads = storedDownloads.filter(item => item.ticket !== ticket);
      if (asset?.selection_id === ticket) asset = null;
    } catch (cause) { if (isCurrent(witness)) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent(witness)) busy = false; }
  }
  async function useInThread() {
    if (!asset || !selection || selection.owner.type !== "thread" || !canWrite) return;
    const witness = capture(), captured = selection, chosen = asset;
    if (!window.confirm(`Use ${chosen.name} in this thread? Uploads still need approval.`)) return;
    busy = true; error = "";
    try {
      const result = await releaseAssetRequest(captured, { action: "handover", selection_id: chosen.selection_id });
      if (!isCurrent(witness)) return;
      if (result.state !== "handed_over" || captured.owner.type !== "thread" || result.thread_id !== captured.owner.thread_id) throw new Error("The file was not handed over to this thread.");
      handedFiles.push(result.asset); asset = null;
      notice = `${chosen.name} is available to this thread. Uploads still need approval.`;
    } catch (cause) { if (isCurrent(witness)) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent(witness)) busy = false; }
  }
  async function revokeFile(file: ForgeSelectedReleaseAsset) {
    if (!selection || !connected || busy) return;
    const witness = capture(), captured = selection;
    busy = true; error = "";
    try {
      const result = await releaseAssetRequest(captured, { action: "revoke_handover", selection_id: file.selection_id });
      if (!isCurrent(witness)) return;
      if (result.state !== "discarded") throw new Error("The file handover was not revoked.");
      handedFiles = handedFiles.filter(item => item.selection_id !== file.selection_id);
      notice = `Thread access revoked for ${file.name}.`;
    } catch (cause) { if (isCurrent(witness)) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (isCurrent(witness)) busy = false; }
  }
  async function deleteRelease() {
    if (!selected || !window.confirm(`Delete release ${selected.name} for ${selected.tag}? This does not delete its tag. The exact deletion still needs approval.`)) return;
    await inventoryOperation("delete_release");
  }
  function proposeTag() {
    if (localMode === "server") void propose({ action: "server_unsigned_tag", name: tag, target_sha: commit });
    else if (localMode === "push") void propose({ action: "push_tag", name: tag, target_sha: commit, object_sha: objectSha, remote, remote_url: remoteUrl });
    else void propose({ action: "local_tag", name: tag, target_sha: commit, message, signed: localMode === "signed" });
  }
  function prefillRemote() {
    const compatible = workspace?.remotes.filter(value => !!target && value.identity?.origin === target.origin && !!value.identity.stable && JSON.stringify(value.identity.stable) === JSON.stringify(target.repository)) ?? [];
    const configured = compatible.find(value => value.name === workspace?.target?.remote);
    const chosen = configured ?? (compatible.length === 1 ? compatible[0] : undefined);
    remote = chosen?.name ?? ""; remoteUrl = chosen?.push_url ?? "";
  }
  function newRelease() {
    selectionEpoch++;
    tag = ""; commit = workspace?.head ?? selected?.target_sha ?? "";
    objectSha = ""; observedTag = null; tagOwner = null; prefillRemote();
    selected = null; composing = true; editing = false; name = ""; body = ""; draft = github; prerelease = false;
  }
  async function openUpstream() {
    if (!selected) return;
    const witness = capture(), release = selected;
    try { await openLink(release.handle.web_url); }
    catch (cause) { if (isCurrent(witness) && selected === release) error = cause instanceof Error ? cause.message : "Could not open this release."; }
  }
  function deleteObservedTag() {
    const observation = currentTag;
    if (!observation || !canWrite || !allowed("delete_tag") || !window.confirm(`Delete tag ${observation.name} at ${observation.target_sha}? This requires exact destructive approval.`)) return;
    void propose({ action: "delete_tag", name: observation.name, target_sha: observation.target_sha, object_sha: observation.object_sha, confirmed: true });
  }
</script>

<section class="releases" aria-label="Repository releases" aria-busy={busy}>
  <div class="actions">
    <button class="btn sm" disabled={!connected || busy} onclick={() => { offline = false; void load(); }}>Refresh releases</button>
    <button class="btn sm" disabled={!connected || busy} onclick={() => { offline = true; void load(); }}>Cached</button>
    <button class="btn sm" disabled={!canWrite || !allowed("create")} onclick={newRelease}>New release</button>
  </div>
  {#if response}<p class="muted" role="status">{issueFetchLabel(response.snapshot)}</p>{/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#each storedDownloads as item (item.ticket)}<div class="actions"><span class="muted">Stored privately: {item.name}</span><button class="btn sm" disabled={!connected || busy} onclick={() => void discard(item.ticket, item.name)}>Discard private copy</button></div>{/each}
  {#each handedFiles as file (file.selection_id)}<div class="actions"><span class="muted">Available to this thread: {file.name}</span><button class="btn sm" disabled={!connected || busy} onclick={() => void revokeFile(file)}>Revoke thread access</button></div>{/each}
  {#if notice}<p class="notice" role="status">{notice}</p>{/if}
  <div class="layout">
    <nav class="release-list" aria-label="Releases">
      {#each releases?.items ?? [] as release (release.id)}
        <button class="release-row" disabled={busy} class:chosen={selected?.id === release.id} aria-pressed={selected?.id === release.id} onclick={() => void open(release)}>
          <strong>{release.name || release.tag}</strong><span>{release.tag}</span><small>{release.draft ? "Draft" : release.prerelease ? "Prerelease" : "Published"}</small>
        </button>
      {:else}<p class="muted">{busy ? "Loading releases…" : "No releases on this page."}</p>{/each}
      <div class="paging"><button class="btn sm" disabled={page <= 1 || busy} onclick={() => { page--; void load(); }}>Previous</button><span>Page {page}</span><button class="btn sm" disabled={!releases?.next_page || busy} onclick={() => { if (releases?.next_page) { page = releases.next_page; void load(); } }}>Next</button></div>
      {#if releases?.truncated}<p class="muted">More releases exist beyond this bounded view.</p>{/if}
    </nav>
    <div class="detail">
      {#if composing}
        <form onsubmit={event => { event.preventDefault(); void save(); }}>
          <label>Name<input class="input" bind:value={name} maxlength="256" required /></label>
          <div class="target"><label>Tag<input class="input" bind:value={tag} readonly={editing} maxlength="255" required /></label><label>Exact commit<input class="input mono" bind:value={commit} readonly={editing} pattern="[0-9a-f]{40}|[0-9a-f]{64}" required /></label></div>
          <label>Release notes<textarea class="input" bind:value={body} rows="10" maxlength="131072"></textarea></label>
          {#if github}<div class="actions"><label><input type="checkbox" bind:checked={draft} disabled={editing} />Draft</label><label><input type="checkbox" bind:checked={prerelease} />Prerelease</label></div>{:else}<p class="muted">GitLab creates a published release. It has no draft flag.</p>{/if}
          <div class="actions"><button class="btn" type="submit" disabled={!canWrite || !name.trim() || !tag || !commit}>Request approval</button><button class="btn" type="button" onclick={() => composing = false}>Cancel</button></div>
        </form>
      {:else if selected}
        <header><h2>{selected.name}</h2><span>{selected.draft ? "Draft" : "Published"}</span></header>
        <button class="btn sm" onclick={() => void openUpstream()}>Open upstream</button>
        <dl><dt>Tag</dt><dd>{selected.tag}</dd><dt>Commit</dt><dd class="mono">{selected.target_sha}</dd><dt>Signature</dt><dd>{currentTag?.signature ?? "Unknown"}</dd><dt>Protection</dt><dd>{currentTag?.protected === true ? "Protected" : currentTag?.protected === false ? "Not protected" : "Unknown"}</dd></dl>
        <pre class="notes">{selected.body || "No release notes."}</pre>
        <div class="actions"><button class="btn sm" disabled={!canWrite || !allowed("edit")} onclick={() => { editing = true; composing = true; }}>Edit notes</button>{#if selected.draft}<span class="approval-action"><span>Publish release</span><button class="btn sm" aria-label="Request approval to publish release" disabled={!canWrite || !allowed("publish")} onclick={() => void inventoryOperation("publish")}>Request approval</button></span>{/if}<span class="approval-action"><span>Delete release</span><button class="btn sm danger" aria-label="Request approval to delete release" disabled={!canWrite || !allowed("delete_release")} onclick={() => void deleteRelease()}>Request approval</button></span></div>
        <h3>Assets</h3>
        {#each assetPage?.items ?? selected.assets as entry (entry.id)}
          <div class="asset"><div><strong>{entry.name}</strong><small>{entry.size == null ? "Size not reported" : `${entry.size.toLocaleString()} bytes`}</small>{#if entry.sha256}<code>{entry.sha256}</code>{:else}<small>Digest not verified</small>{/if}</div>
            <button class="btn sm" disabled={!connected || busy || offline} onclick={() => void download(entry.id)}>Download privately</button>
            <span class="approval-action"><span>Delete asset</span><button class="btn sm danger" aria-label={`Request approval to delete ${entry.name}`} disabled={!canWrite || !allowed("delete_asset") || !entry.sha256} onclick={() => { if (selected && entry.sha256 && window.confirm(`Delete ${entry.name}? The exact digest and deletion still need approval.`)) void propose({ action: "delete_asset", release_id: selected.id, tag: selected.tag, target_sha: selected.target_sha, asset_id: entry.id, name: entry.name, sha256: entry.sha256, confirmed: true }); }}>Request approval</button></span>
          </div>
        {:else}<p class="muted">No release assets.</p>{/each}
        {#if assetPage}<nav class="paging" aria-label="Asset pages"><button class="btn sm" disabled={busy || assetPageNumber <= 1} onclick={() => void loadAssets(assetPageNumber - 1)}>Previous assets</button><span>Page {assetPageNumber}</span><button class="btn sm" disabled={busy || !assetPage.next_page} onclick={() => { if (assetPage?.next_page) void loadAssets(assetPage.next_page); }}>Next assets</button></nav>{/if}
        <label class="file">Choose file<input type="file" disabled={!canWrite} onchange={event => void chooseFile(event.currentTarget.files?.[0])} /></label><small>Up to 32 MiB.</small>
        {#if asset}<div class="selection"><strong>{asset.name}</strong><span>{asset.size.toLocaleString()} bytes</span><code>{asset.sha256}</code></div>
          <button class="btn sm" disabled={!connected || busy} onclick={() => { if (asset) void discard(asset.selection_id, asset.name); }}>Discard selected asset</button>
          {#if selection?.owner.type === "thread"}<button class="btn sm" disabled={!canWrite} onclick={() => void useInThread()}>Use in thread</button>{/if}
          {#if github}<span class="approval-action"><span>Upload asset</span><button class="btn sm" aria-label="Request approval to upload asset" disabled={!canWrite || !allowed("upload_asset")} onclick={() => { if (selected && asset) void propose({ action: "upload_asset", release_id: selected.id, tag: selected.tag, target_sha: selected.target_sha, asset }); }}>Request approval</button></span>
          {:else}<div class="target"><label>Package<input class="input" bind:value={packageName} /></label><label>Version<input class="input" bind:value={packageVersion} /></label></div><div class="actions"><span class="approval-action"><span>Upload package</span><button class="btn sm" aria-label="Request approval to upload package" disabled={!canWrite || !allowed("gitlab_package_upload") || !packageName || !packageVersion} onclick={() => { if (selected && asset) void propose({ action: "gitlab_package_upload", tag: selected.tag, target_sha: selected.target_sha, package_name: packageName, package_version: packageVersion, asset }); }}>Request approval</button></span><span class="approval-action"><span>Link package</span><button class="btn sm" aria-label="Request approval to link package" disabled={!canWrite || !allowed("gitlab_release_link") || !packageName || !packageVersion} onclick={() => { if (selected && asset) void propose({ action: "gitlab_release_link", tag: selected.tag, target_sha: selected.target_sha, name: asset.name, filename: asset.name, sha256: asset.sha256, package_name: packageName, package_version: packageVersion }); }}>Request approval</button></span></div>{/if}
        {/if}
      {:else}<p class="muted">Choose a release to inspect its exact tag, notes and assets.</p>{/if}
      <details><summary>Tag operations</summary>
        <form onsubmit={event => { event.preventDefault(); proposeTag(); }}>
          <label>Operation<select use:styledSelect bind:value={localMode}><option value="server">Unsigned server tag</option><option value="signed" disabled={selection?.owner.type !== "thread"}>Locally signed tag</option><option value="annotated" disabled={selection?.owner.type !== "thread"}>Local annotated tag</option><option value="push" disabled={selection?.owner.type !== "thread"}>Push exact local tag</option></select></label>
          <div class="target"><label>Tag<input class="input" bind:value={tag} required maxlength="255" /></label><label>Exact commit<input class="input mono" bind:value={commit} required pattern="[0-9a-f]{40}|[0-9a-f]{64}" /></label></div>
          {#if localMode === "signed" || localMode === "annotated"}<label>Annotation<textarea class="input" bind:value={message} required maxlength="16384"></textarea></label><p class="muted">Signing uses this workspace's configured Git signer. A signing failure never falls back to an unsigned tag.</p>{:else if localMode === "push"}<label>Exact tag object<input class="input mono" bind:value={objectSha} required /></label><label>Configured remote<input class="input" bind:value={remote} required /></label><label>Exact push URL<input class="input" bind:value={remoteUrl} required /></label>{:else}<p class="muted">The server creates an unsigned tag. It does not use your local signing key.</p>{/if}
          {#if selection?.owner.type !== "thread"}<p class="muted">Local signing and push require a linked thread workspace.</p>{/if}
          <button class="btn sm" type="submit" disabled={!canWrite || localMode === "server" && !allowed("server_unsigned_tag")}>Request approval</button>
          {#if currentTag}<span>Delete observed tag</span><button class="btn sm danger" type="button" disabled={!canWrite || !allowed("delete_tag")} onclick={deleteObservedTag}>Request approval</button>{/if}
        </form>
      </details>
    </div>
  </div>
</section>

<style>
  .releases { min-width: 0; padding: 12px; overflow: auto; }
  .actions,.paging { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
  .approval-action { display:inline-flex; align-items:center; flex-wrap:wrap; gap:8px; }
  .layout { display: grid; grid-template-columns: minmax(180px, 28%) minmax(0, 1fr); gap: 16px; margin-top: 12px; }
  .release-list { border-right: 1px solid var(--border); padding-right: 12px; }
  .release-row { display: grid; gap: 4px; text-align: left; width: 100%; padding: 10px; background: transparent; border: 1px solid transparent; border-radius: 6px; color: inherit; overflow-wrap: anywhere; }
  .release-row.chosen { background: var(--panel-hover); border-color: var(--border); }
  .release-row:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .detail,form { display: flex; flex-direction: column; min-width: 0; gap: 12px; }
  header { display: flex; align-items: baseline; justify-content: space-between; gap: 12px; }
  h2 { font-size: 16px; margin: 0; } h3 { font-size: 13px; margin: 8px 0 0; }
  label { display: flex; flex-direction: column; gap: 5px; font-size: 12px; min-width: 0; }
  .actions label { flex-direction: row; align-items: center; }
  .target { display: grid; grid-template-columns: minmax(0,1fr) minmax(0,2fr); gap: 10px; }
  textarea { resize: vertical; width: 100%; } input { min-width: 0; }
  dl { display: grid; grid-template-columns: auto minmax(0,1fr); gap: 6px 12px; font-size: 12px; margin: 0; } dd { margin: 0; overflow-wrap: anywhere; }
  .notes { font: inherit; white-space: pre-wrap; overflow-wrap: anywhere; margin: 0; max-height: 360px; overflow: auto; }
  .asset { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; padding: 10px 0; border-bottom: 1px solid var(--border); }
  .asset>div { flex: 1; min-width: 140px; display: grid; gap: 4px; }
  code { overflow-wrap: anywhere; font-size: 11px; } .selection { display: grid; gap: 4px; padding: 8px; border: 1px solid var(--border); border-radius: 6px; }
  .muted,small,dt { color: var(--muted); font-size: 12px; } .error,.danger { color: var(--bad); } .notice { overflow-wrap: anywhere; font-size: 12px; }
  details { border-top: 1px solid var(--border); padding-top: 12px; margin-top: 8px; } summary { cursor: pointer; font-size: 13px; } details form { margin-top: 12px; }
  .paging { font-size: 12px; margin-top: 12px; }
  @media(max-width: 640px) { .layout { grid-template-columns: 1fr; } .release-list { border-right: 0; border-bottom: 1px solid var(--border); padding: 0 0 12px; } .target { grid-template-columns: 1fr; } }
</style>
