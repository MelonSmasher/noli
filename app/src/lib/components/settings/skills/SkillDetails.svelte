<script lang="ts">
  import { onMount } from "svelte";
  import { formatSize } from "$lib/format";
  import { boundedSkillText, failureMessage, skillDetail, skillDocument, skillMetadata, skillSourceLabel, type Skill, type SkillFile, type SkillWorkflow } from "$lib/skills";
  import Icon from "../../Icon.svelte";
  import Markdown from "../../Markdown.svelte";
  import CodeBlock from "../../CodeBlock.svelte";
  import SettingsLoading from "../SettingsLoading.svelte";
  import SettingsNotice from "../SettingsNotice.svelte";

  // A skill's SKILL.md, metadata and files, read from the selected machine. Closing returns
  // focus to whatever opened it (the page owns that).
  let { skill, machineLabel, workflow, onclose }: { skill: Skill; machineLabel: string; workflow: SkillWorkflow; onclose: () => void } = $props();
  const FILES_SHOWN = 200;
  let dialog = $state<HTMLDialogElement | null>(null);
  let files = $state.raw<SkillFile[] | null>(null);
  let manifest = $state("");
  let path = $state("SKILL.md");
  let text = $state<string | null>(null);
  let error = $state("");
  let fileQuery = $state("");
  let alive = true;
  let request = 0;
  const uid = $props.id();

  const document_ = $derived(skillDocument(manifest));
  const metadata = $derived(skillMetadata(document_.frontmatter).filter(entry => entry.key !== "name" && entry.key !== "description"));
  const total = $derived(files?.reduce((sum, file) => sum + file.size, 0) ?? 0);
  const matching = $derived(files?.filter(file => file.path.toLowerCase().includes(fileQuery.trim().toLowerCase())) ?? []);
  const language = $derived(path.includes(".") ? path.split(".").at(-1)!.toLowerCase() : "plaintext");

  onMount(() => {
    dialog?.showModal();
    void load();
    return () => { alive = false; };
  });
  async function load() {
    const token = ++request;
    error = "";
    try {
      const detail = skillDetail(await workflow("skills.detail", { id: skill.id }));
      if (!alive || token !== request) return;
      files = detail.files; manifest = detail.content; path = "SKILL.md"; text = detail.content;
    } catch (cause) { if (alive && token === request) error = failureMessage(cause); }
  }
  async function open(file: SkillFile) {
    if (file.path === path && text !== null) return;
    const token = ++request;
    path = file.path; error = "";
    if (file.path === "SKILL.md") { text = manifest; return; }
    text = null;
    try {
      const result = await workflow("skills.file", { id: skill.id, path: file.path });
      if (!alive || token !== request) return;
      if (!result || typeof result !== "object" || !("path" in result) || result.path !== file.path || !("content" in result)) throw new Error("The machine returned a different skill file.");
      text = boundedSkillText(result.content);
    } catch (cause) { if (alive && token === request) error = failureMessage(cause); }
  }
  function close() {
    dialog?.close();
  }
</script>

<dialog bind:this={dialog} class="skill-sheet" aria-labelledby={`${uid}-title`} onclose={onclose} onclick={event => { if (event.target === dialog) close(); }}>
  <header class="sheet-head">
    <div class="heading">
      <h2 id={`${uid}-title`}>{skill.name}</h2>
      <span class="chip">{skillSourceLabel(skill.source)}</span>
    </div>
    <button class="btn ghost sm icon" type="button" aria-label="Close" onclick={close}><Icon name="x" size={16} /></button>
  </header>
  <div class="sheet-body">
    {#if skill.description}<p class="summary">{skill.description}</p>{/if}
    <dl class="meta">
      <dt>Status</dt><dd>{skill.enabled ? "Enabled" : "Disabled"}</dd>
      <dt>Machine</dt><dd>{machineLabel}</dd>
      {#if skill.version}<dt>Version</dt><dd class="mono">{skill.version}</dd>{/if}
      {#if files}<dt>Files</dt><dd>{files.length.toLocaleString()} {files.length === 1 ? "file" : "files"} · {formatSize(total)}</dd>{/if}
      {#each metadata as entry (entry.key)}<dt>{entry.key.charAt(0).toUpperCase() + entry.key.slice(1).replace(/[-_]/g, " ")}</dt><dd>{entry.value}</dd>{/each}
    </dl>
    {#if files === null && !error}
      <div class="box"><SettingsLoading label="Loading skill…" /></div>
    {:else if files === null}
      <div class="box"><SettingsNotice tone="bad">{error} <button class="btn ghost sm" type="button" onclick={load}>Try again</button></SettingsNotice></div>
    {:else}
      <section class="block" aria-labelledby={`${uid}-files`}>
        <div class="block-head"><h3 id={`${uid}-files`}>Files</h3>{#if files.length > 12}<input class="input filter" type="search" aria-label="Filter files" placeholder="Filter files" bind:value={fileQuery} />{/if}</div>
        <div class="files box">
          {#each matching.slice(0, FILES_SHOWN) as file (file.path)}
            <button class="file" type="button" aria-current={path === file.path ? "true" : undefined} onclick={() => open(file)}><span class="path" data-tooltip={file.path}>{file.path}</span><span class="size">{formatSize(file.size)}</span></button>
          {:else}
            <p class="none">No files match.</p>
          {/each}
        </div>
        {#if matching.length > FILES_SHOWN}<p class="note">Showing {FILES_SHOWN} of {matching.length.toLocaleString()}. Filter to find others.</p>{/if}
      </section>
      <section class="block" aria-labelledby={`${uid}-file`}>
        <div class="block-head"><h3 id={`${uid}-file`} class="file-name">{path}</h3></div>
        {#if error}
          <div class="box"><SettingsNotice tone="bad">{error}</SettingsNotice></div>
        {:else if text === null}
          <div class="box"><SettingsLoading label="Loading file…" /></div>
        {:else if path === "SKILL.md"}
          <div class="document"><Markdown source={document_.body} /></div>
        {:else}
          <div class="file-text"><CodeBlock {text} {language} /></div>
        {/if}
        <p class="note">Text files up to 1 MiB can be shown here.</p>
      </section>
    {/if}
  </div>
</dialog>

<style>
  .skill-sheet { position: fixed; inset: 0 0 0 auto; width: min(680px, 100vw); height: 100dvh; max-width: 100vw; max-height: 100dvh; margin: 0; padding: 0; overflow: hidden; box-sizing: border-box; border: 0; border-left: 1px solid var(--border); background: var(--panel); color: var(--text); box-shadow: var(--shadow); transition: transform 180ms ease, opacity 180ms ease; }
  .skill-sheet[open] { display: flex; flex-direction: column; }
  @starting-style { .skill-sheet[open] { transform: translateX(24px); opacity: 0; } }
  .skill-sheet::backdrop { background: color-mix(in srgb, var(--bg) 55%, transparent); backdrop-filter: blur(3px); }
  .sheet-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 16px 20px 16px 24px; border-bottom: 1px solid var(--border); }
  .heading { display: flex; align-items: center; gap: 10px; min-width: 0; }
  h2 { min-width: 0; margin: 0; overflow: hidden; font-size: var(--fs-lg); font-weight: 600; letter-spacing: -.02em; text-overflow: ellipsis; white-space: nowrap; }
  .chip { flex-shrink: 0; color: var(--muted); }
  .sheet-body { display: flex; flex: 1; flex-direction: column; gap: 24px; min-height: 0; overflow-y: auto; padding: 20px 24px 32px; }
  .summary { margin: 0; color: var(--text-2); font-size: var(--fs-md); line-height: 1.55; overflow-wrap: anywhere; }
  .meta { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: 8px 20px; margin: 0; padding: 14px 16px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--panel-raised); font-size: var(--fs-sm); }
  dt { color: var(--muted); }
  dd { margin: 0; min-width: 0; color: var(--text); overflow-wrap: anywhere; white-space: pre-line; }
  .block { display: flex; flex-direction: column; gap: 10px; min-width: 0; }
  .block-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; min-height: 26px; }
  h3 { margin: 0; color: var(--text-2); font-size: var(--fs-md); font-weight: 500; }
  .file-name { min-width: 0; overflow: hidden; font-family: var(--mono); font-size: var(--fs-sm); text-overflow: ellipsis; white-space: nowrap; }
  .filter { width: 180px; min-width: 0; }
  .box { min-width: 0; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--panel); }
  .files { display: flex; flex-direction: column; max-height: 240px; overflow-y: auto; padding: 4px; }
  .file { display: flex; align-items: center; justify-content: space-between; gap: 16px; min-width: 0; padding: 6px 10px; border: 0; border-radius: var(--radius); background: transparent; color: var(--text-2); text-align: left; }
  .file:hover { background: var(--panel-hover); color: var(--text); }
  .file[aria-current="true"] { background: var(--panel-active); color: var(--text); }
  .file:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .path { min-width: 0; overflow: hidden; font-family: var(--mono); font-size: var(--fs-sm); text-overflow: ellipsis; white-space: nowrap; }
  .size { flex-shrink: 0; color: var(--muted); font-size: var(--fs-xs); font-variant-numeric: tabular-nums; }
  .none, .note { margin: 0; color: var(--muted); font-size: var(--fs-xs); }
  .none { padding: 8px 10px; }
  .document { max-width: 68ch; min-width: 0; font-size: var(--fs-md); line-height: 1.6; overflow-wrap: anywhere; }
  .file-text { min-width: 0; }
  @media (prefers-reduced-motion: reduce) { .skill-sheet { transition: none; } }
  @media (max-width: 520px) {
    .sheet-head { padding: 14px 14px 14px 18px; }
    .sheet-body { padding: 16px 18px 28px; }
    .filter { width: 140px; }
  }
</style>
