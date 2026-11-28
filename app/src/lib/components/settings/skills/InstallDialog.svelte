<script lang="ts">
  import { untrack } from "svelte";
  import { formatSize } from "$lib/format";
  import { roving } from "$lib/roving";
  import { failureMessage, skillDirectory, SKILL_TOTAL_LIMIT, type Skill, type SkillInstall, type SkillSource } from "$lib/skills";
  import Icon from "../../Icon.svelte";

  // One install at a time: choose a source, confirm trust, then follow it here to the result.
  let { machineLabel, install, onsubmit, onreset, onview, onclose }: {
    machineLabel: string;
    install: SkillInstall | null;
    onsubmit: (source: SkillSource) => void;
    onreset: () => void;
    onview: (skill: Skill) => void;
    onclose: () => void;
  } = $props();
  type Tab = "file" | "folder" | "link";
  const TABS: { id: Tab; label: string }[] = [{ id: "file", label: "File" }, { id: "folder", label: "Folder" }, { id: "link", label: "Link" }];
  let dialog = $state<HTMLDialogElement | null>(null);
  let fileInput = $state<HTMLInputElement | null>(null);
  let folderInput = $state<HTMLInputElement | null>(null);
  let tab = $state<Tab>("file");
  let file = $state<{ file: File; label: string } | null>(null);
  let folder = $state<{ file: File; label: string; count: number } | null>(null);
  let url = $state("");
  let registry = $state(false);
  let spec = $state("");
  let trusted = $state(false);
  let dragging = $state(false);
  let selectionError = $state("");
  const uid = $props.id();

  const source = $derived.by<SkillSource | null>(() => {
    if (tab === "file") return file && { kind: "file", file: file.file, label: file.label };
    if (tab === "folder") return folder && { kind: "file", file: folder.file, label: folder.label };
    if (registry) return spec.trim() ? { kind: "registry", spec: spec.trim(), label: spec.trim() } : null;
    const value = url.trim();
    return /^https?:\/\/\S+$/i.test(value) ? { kind: "url", url: value, label: value.replace(/^https?:\/\//i, "").split(/[?#]/)[0]!.split("/").filter(Boolean).at(-1) ?? value } : null;
  });

  $effect(() => {
    if (!dialog || dialog.open) return;
    untrack(() => {
      dialog!.showModal();
      dialog!.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus();
    });
  });
  // Trust is given to one source; choosing another asks again.
  $effect(() => {
    source;
    untrack(() => { trusted = false; });
  });
  function close() {
    dialog?.close();
    onclose();
  }
  function chooseFile(chosen: File | undefined) {
    selectionError = "";
    if (!chosen) return;
    if (chosen.name !== "SKILL.md" && !/\.(zip|tar|tar\.gz|tgz)$/i.test(chosen.name)) { selectionError = "Choose SKILL.md or a .zip, .tar, .tar.gz or .tgz archive."; return; }
    if (chosen.size > SKILL_TOTAL_LIMIT) { selectionError = "That file is larger than the 64 MiB skill limit."; return; }
    file = { file: chosen, label: chosen.name };
  }
  function chooseFolder(input: HTMLInputElement) {
    selectionError = "";
    const chosen = Array.from(input.files ?? []);
    input.value = "";
    if (!chosen.length) return;
    try {
      const label = (chosen[0]!.webkitRelativePath || chosen[0]!.name).split("/")[0]!;
      folder = { file: skillDirectory(chosen), label, count: chosen.length };
    } catch (cause) { folder = null; selectionError = failureMessage(cause); }
  }
  function drop(event: DragEvent) {
    event.preventDefault();
    dragging = false;
    const dropped = Array.from(event.dataTransfer?.files ?? []);
    if (dropped.length !== 1) { selectionError = "Drop one SKILL.md or archive. Use Folder for a skill folder."; return; }
    chooseFile(dropped[0]);
  }
  function submit(event: SubmitEvent) {
    event.preventDefault();
    if (source && trusted) onsubmit(source);
  }
  function retry() {
    onreset();
  }
</script>

<dialog bind:this={dialog} class="install-dialog" aria-labelledby={`${uid}-title`} oncancel={event => { event.preventDefault(); close(); }}>
  <button class="btn ghost sm icon close" type="button" aria-label="Close" onclick={close}><Icon name="x" size={16} /></button>
  {#if !install}
    <h2 id={`${uid}-title`}>Install a skill</h2>
    <p class="lede">Adds it to {machineLabel}. Skills already there are never overwritten.</p>
    <form onsubmit={submit}>
      <div class="segmented" role="tablist" aria-label="Skill source" use:roving>
        {#each TABS as option (option.id)}
          <button type="button" role="tab" id={`${uid}-tab-${option.id}`} aria-controls={`${uid}-panel`} aria-selected={tab === option.id} class:active={tab === option.id} onclick={() => { tab = option.id; selectionError = ""; }}>{option.label}</button>
        {/each}
      </div>
      <div class="panel" id={`${uid}-panel`} role="tabpanel" aria-labelledby={`${uid}-tab-${tab}`}>
        {#if tab === "file"}
          {#if file}
            <div class="picked"><span class="picked-icon"><Icon name="download" size={15} /></span><span class="picked-text"><strong>{file.label}</strong><small>{formatSize(file.file.size)}</small></span><button class="btn ghost sm" type="button" onclick={() => fileInput?.click()}>Change</button></div>
          {:else}
            <div class="drop" class:dragging role="group" aria-label="Drop a SKILL.md or archive" ondragenter={event => { event.preventDefault(); dragging = true; }} ondragover={event => event.preventDefault()} ondragleave={event => { if (!(event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget))) dragging = false; }} ondrop={drop}>
              <span class="drop-icon"><Icon name="download" size={16} /></span>
              <strong>Drop a SKILL.md or archive</strong>
              <small>.zip, .tar, .tar.gz or .tgz</small>
              <button class="btn sm" type="button" onclick={() => fileInput?.click()}>Choose file</button>
            </div>
          {/if}
          <input bind:this={fileInput} class="visually-hidden" type="file" tabindex="-1" aria-hidden="true" accept=".md,.zip,.tar,.gz,.tgz" onchange={event => { chooseFile(event.currentTarget.files?.[0]); event.currentTarget.value = ""; }} />
        {:else if tab === "folder"}
          {#if folder}
            <div class="picked"><span class="picked-icon"><Icon name="folder" size={15} /></span><span class="picked-text"><strong>{folder.label}</strong><small>{folder.count.toLocaleString()} {folder.count === 1 ? "file" : "files"} · {formatSize(folder.file.size)}</small></span><button class="btn ghost sm" type="button" onclick={() => folderInput?.click()}>Change</button></div>
          {:else}
            <div class="drop">
              <span class="drop-icon"><Icon name="folder" size={16} /></span>
              <strong>Choose a skill folder</strong>
              <small>SKILL.md at its top level. Paths inside are kept.</small>
              <button class="btn sm" type="button" onclick={() => folderInput?.click()}>Choose folder</button>
            </div>
          {/if}
          <input bind:this={folderInput} class="visually-hidden" type="file" tabindex="-1" aria-hidden="true" webkitdirectory multiple onchange={event => chooseFolder(event.currentTarget)} />
        {:else}
          {#if registry}
            <label class="field-label" for={`${uid}-spec`}>Registry package</label>
            <input id={`${uid}-spec`} class="input" bind:value={spec} spellcheck="false" autocomplete="off" placeholder="@scope/skill-name@version" />
            <p class="hint">Installed with Oh My Pi’s skill registry on {machineLabel}. <button class="link secondary-source" type="button" onclick={() => registry = false}>Use a link instead</button></p>
          {:else}
            <label class="field-label" for={`${uid}-url`}>Link to a SKILL.md or archive</label>
            <input id={`${uid}-url`} class="input" type="url" bind:value={url} spellcheck="false" autocomplete="off" placeholder="https://example.com/skill.tar.gz" />
            <p class="hint">{machineLabel} downloads it. Public http(s) addresses only. <button class="link secondary-source" type="button" onclick={() => registry = true}>Use a registry package</button></p>
          {/if}
        {/if}
        {#if selectionError}<p class="error" role="alert">{selectionError}</p>{/if}
      </div>
      <p class="limits">Up to 64 MiB in total, 16 MiB per file and 10,000 files.</p>
      <label class="trust"><input type="checkbox" bind:checked={trusted} /><span>I trust this skill. Its instructions and scripts run with my permissions on {machineLabel}.</span></label>
      <button class="btn primary wide" type="submit" disabled={!source || !trusted}>Install skill</button>
    </form>
  {:else if install.state === "uploading" || install.state === "accepted"}
    <div class="result" role="status">
      <span class="mark"><span class="spinner"></span></span>
      <h2 id={`${uid}-title`}>Installing {install.source.label}</h2>
      <p class="lede">{install.state === "uploading" ? `Uploading to ${machineLabel}…` : `${machineLabel} is unpacking and checking it.`}</p>
      <div class="progress" role="progressbar" aria-label="Upload" aria-valuemin="0" aria-valuemax="100" aria-valuenow={Math.round(install.progress * 100)}><span style:width={`${install.progress * 100}%`}></span></div>
      <p class="hint">You can close this; the install continues and shows in the Custom list.</p>
    </div>
  {:else if install.state === "applied"}
    <div class="result" role="status">
      <span class="mark ok"><Icon name="check" size={26} /></span>
      <h2 id={`${uid}-title`}>{install.installed ? `Installed ${install.installed.name}` : "Installed"}</h2>
      <p class="lede">New sessions on {machineLabel} can use it.</p>
      <div class="actions">
        {#if install.installed}{@const installed = install.installed}<button class="btn" type="button" onclick={() => onview(installed)}>View skill</button>{/if}
        <button class="btn primary" type="button" onclick={close}>Done</button>
      </div>
    </div>
  {:else}
    <div class="result" role="alert">
      <span class="mark bad"><Icon name="warn" size={26} /></span>
      <h2 id={`${uid}-title`}>Couldn’t install {install.source.label}</h2>
      <p class="reason">{install.error}</p>
      <div class="actions">
        <button class="btn" type="button" onclick={close}>Close</button>
        <button class="btn primary" type="button" onclick={retry}>Try again</button>
      </div>
    </div>
  {/if}
</dialog>

<style>
  .install-dialog { position: fixed; margin: auto; width: min(520px, calc(100vw - 28px)); max-height: calc(100dvh - 40px); overflow-y: auto; box-sizing: border-box; padding: 32px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--panel); color: var(--text); box-shadow: var(--shadow); }
  .install-dialog::backdrop { background: color-mix(in srgb, var(--bg) 65%, transparent); backdrop-filter: blur(6px); }
  .close { position: absolute; top: 12px; right: 12px; }
  h2 { margin: 0; padding-right: 20px; font-size: var(--fs-lg); letter-spacing: -.025em; overflow-wrap: anywhere; }
  p { margin: 0; font-size: var(--fs-sm); line-height: 1.6; overflow-wrap: anywhere; }
  .lede { margin: 8px 0 24px; color: var(--muted); }
  form { display: grid; gap: 16px; min-width: 0; }
  .segmented { display: flex; padding: 2px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel); }
  .segmented button { flex: 1; padding: 5px 11px; border: 0; border-radius: var(--radius-sm); background: transparent; color: var(--muted); font-size: var(--fs-sm); white-space: nowrap; }
  .segmented button:hover { color: var(--text); }
  .segmented button.active { background: var(--panel-active); color: var(--text); }
  .panel { display: grid; gap: 8px; min-width: 0; }
  .drop { display: flex; flex-direction: column; align-items: center; gap: 4px; padding: 24px 16px; border: 1px dashed var(--border-strong); border-radius: var(--radius-lg); background: var(--panel-raised); text-align: center; transition: border-color 120ms ease, background 120ms ease; }
  .drop.dragging { border-color: var(--accent); background: var(--accent-soft); }
  .drop-icon, .picked-icon { display: inline-flex; align-items: center; justify-content: center; flex-shrink: 0; width: 32px; height: 32px; border-radius: var(--radius-lg); background: var(--panel); color: var(--muted); }
  .drop-icon { margin-bottom: 6px; }
  .drop strong { font-size: var(--fs-md); font-weight: 500; }
  .drop small, .picked small { color: var(--muted); font-size: var(--fs-xs); }
  .drop .btn { margin-top: 10px; }
  .picked { display: flex; align-items: center; gap: 12px; min-width: 0; padding: 12px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--panel-raised); }
  .picked-text { display: flex; flex: 1; flex-direction: column; gap: 2px; min-width: 0; }
  .picked-text strong { overflow: hidden; font-size: var(--fs-md); font-weight: 500; text-overflow: ellipsis; white-space: nowrap; }
  .field-label { font-size: var(--fs-sm); }
  .input { width: 100%; min-width: 0; box-sizing: border-box; }
  .hint, .limits { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .link { padding: 0; border: 0; background: transparent; color: var(--text-2); font: inherit; text-decoration: underline; text-underline-offset: 3px; cursor: pointer; }
  .link:hover { color: var(--accent); }
  .error { color: var(--bad); font-size: var(--fs-xs); }
  .trust { display: flex; align-items: flex-start; gap: 8px; color: var(--text-2); font-size: var(--fs-sm); line-height: 1.5; }
  .trust input { flex-shrink: 0; margin: 3px 0 0; accent-color: var(--accent); }
  .wide { width: 100%; min-height: 42px; justify-content: center; }
  .result { display: flex; flex-direction: column; align-items: center; text-align: center; }
  .result h2 { padding: 0; }
  .result .lede { margin-bottom: 20px; }
  .mark { display: grid; place-items: center; width: 64px; height: 64px; margin: 4px 0 20px; border-radius: var(--radius-lg); background: var(--panel-raised); color: var(--muted); }
  .mark .spinner { font-size: 26px; width: 18px; height: 28px; }
  .mark.ok { background: var(--ok-soft); color: var(--ok); }
  .mark.bad { background: var(--bad-soft); color: var(--bad); }
  .progress { width: 100%; height: 6px; overflow: hidden; border-radius: 999px; background: var(--panel-raised); }
  .progress span { display: block; height: 100%; background: var(--accent); transition: width 160ms ease; }
  .result .hint { margin-top: 14px; }
  .reason { margin: 8px 0 24px; padding: 10px 12px; width: 100%; box-sizing: border-box; border-radius: var(--radius); background: var(--bad-soft); color: var(--text); text-align: left; }
  .actions { display: flex; flex-wrap: wrap; justify-content: center; gap: 8px; }
  button:focus-visible, input:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  @media (max-width: 520px) { .install-dialog { padding: 26px 20px; } }
</style>
