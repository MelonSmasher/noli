<script lang="ts">
  import hljs from "highlight.js/lib/common";
  import DOMPurify from "dompurify";
  import CopyCodeButton from "./CopyCodeButton.svelte";
  import LargeText from "./LargeText.svelte";
  import { LARGE_TEXT_CHARS } from "$lib/large-text";
  import CodeWrapButton from "./CodeWrapButton.svelte";
  import { codeWrap } from "$lib/markdown-reading.svelte";
  import { heldWhileHidden, surfaceVisibility } from "$lib/surface";
  let { text, language = "plaintext", diff = false }: { text: string; language?: string; diff?: boolean } = $props();
  let container = $state<HTMLDivElement | null>(null);
  const purify = DOMPurify();
  // A live tool's output can grow while its conversation is hidden; keep the
  // last highlight until the surface is shown, then highlight current text once.
  const present = heldWhileHidden<{ kind: string; html: string }[] | string>(surfaceVisibility());
  // Each diff line is highlighted by itself, so a line's HTML depends only on
  // its kind, language and text. A streaming edit preview resends the whole
  // diff per update; lines from the previous render are reused, so an update
  // highlights and sanitizes only the lines it changed. Output too large to
  // lay out at once is not highlighted: it is shown as chunked plain text
  // (see large-text.ts).
  let previous = new Map<string, string>();
  const lines = $derived(present(() => {
    if (!diff && text.length > LARGE_TEXT_CHARS) { previous = new Map(); return text; }
    const lang = hljs.getLanguage(language) ? language : "plaintext";
    if (!diff) { previous = new Map(); return [{ kind: "plain", html: purify.sanitize(hljs.highlight(text, { language: lang }).value) }]; }
    const next = new Map<string, string>();
    const result = text.split("\n").map(line => {
      const kind = line.startsWith("+") ? "add" : line.startsWith("-") ? "remove" : /^(PUT |CUT |@@|REM |MV )/.test(line) ? "hunk" : "plain";
      const key = `${kind}\u0000${lang}\u0000${line}`;
      const html = next.get(key) ?? previous.get(key) ?? purify.sanitize(hljs.highlight(line, {language: kind === "hunk" ? "plaintext" : lang}).value);
      next.set(key, html);
      return { kind, html };
    });
    previous = next;
    return result;
  }));
</script>
<div class="code-copy-container" bind:this={container}>
<pre class:diff><code>{#if typeof lines === "string"}<LargeText text={lines} wrap={codeWrap.enabled} />{:else}{#each lines as line, index (index)}<span class={line.kind}>{@html line.html}{#if diff && !line.html}{'\u200b'}{/if}</span>{/each}{/if}</code></pre>
  <CopyCodeButton getText={() => text} />
  <CodeWrapButton {container} />
</div>
<style>
  pre { margin: 0; padding: 12px 80px 12px 14px; max-height: 480px; overflow: auto; background: color-mix(in srgb, var(--bg) 75%, var(--panel)); border-radius: 8px; font: var(--fs-sm)/1.65 var(--mono); tab-size: 2; }
  code { display: block; min-width: fit-content; }
  .diff { padding: 8px 80px 8px 0; }
  .diff span { display: block; padding: 0 14px; white-space: inherit; }
  .diff .add { background: color-mix(in srgb, var(--ok) 12%, transparent); border-left: 2px solid var(--ok); }
  .diff .remove { background: var(--bad-soft); border-left: 2px solid var(--bad); }
  .diff .hunk { color: var(--muted); background: var(--panel-hover); }
  :global(.hljs-keyword), :global(.hljs-selector-tag), :global(.hljs-literal) { color: var(--accent); }
  :global(.hljs-string), :global(.hljs-attr), :global(.hljs-addition) { color: var(--ok); }
  :global(.hljs-number), :global(.hljs-type), :global(.hljs-built_in) { color: var(--warn); }
  :global(.hljs-comment), :global(.hljs-meta) { color: var(--muted); }
  :global(.hljs-title), :global(.hljs-section) { color: var(--info, var(--accent)); }
</style>
