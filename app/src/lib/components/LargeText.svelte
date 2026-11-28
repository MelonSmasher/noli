<script lang="ts">
  import { chunkLines, textChunks } from "$lib/large-text";
  // Very large plain text (see large-text.ts). The parent sets a monospace
  // font and line height; `wrap` wraps long lines, otherwise they scroll.
  let { text, wrap = true }: { text: string; wrap?: boolean } = $props();
  let body: HTMLDivElement;

  // Sole owner of the body's DOM. Unchanged leading chunks keep their nodes
  // (and with them their laid-out size, selection and find marks); nodes
  // from the first changed chunk on are replaced, so a growing reply
  // replaces only its tail. A chunk never laid out reserves its estimated
  // height, from one measurement of the font's character box.
  let installed: string[] = [];
  let box: { columns: number; line: number } | null = null;
  $effect(() => {
    const next = textChunks(text);
    if (!box) {
      const probe = document.createElement("span");
      probe.style.cssText = "display:inline-block;width:auto;min-width:0;white-space:pre;content-visibility:visible";
      probe.textContent = "0".repeat(64);
      body.append(probe);
      const { width, height } = probe.getBoundingClientRect();
      probe.remove();
      // A hidden body has no box; estimates then assume an ordinary one.
      box = width ? { columns: Math.max(20, Math.floor(body.clientWidth / (width / 64))), line: height } : { columns: 100, line: 18 };
    }
    const { columns, line } = box;
    let same = 0;
    while (same < installed.length && same < next.length && installed[same] === next[same]) same++;
    while (body.childElementCount > same) body.lastElementChild!.remove();
    const added = document.createDocumentFragment();
    for (const chunk of next.slice(same)) {
      const node = document.createElement("span");
      node.style.containIntrinsicHeight = `auto ${chunkLines(chunk, wrap ? columns : null) * line}px`;
      node.textContent = chunk;
      added.append(node);
    }
    body.append(added);
    installed = next;
  });
</script>

<div bind:this={body} class="large-text-body" class:wrap></div>

<style>
  /* Plain text needs no kerning or ligatures; shaping them dominated its layout. */
  .large-text-body { font-kerning: none; font-variant-ligatures: none; text-rendering: optimizeSpeed; }
  /* Inline blocks, one per line: a copied selection gains no line breaks between chunks. */
  .large-text-body > :global(span) { display: inline-block; vertical-align: top; min-width: 100%; width: max-content; white-space: pre; content-visibility: auto; }
  .large-text-body.wrap > :global(span) { width: 100%; white-space: pre-wrap; overflow-wrap: anywhere; }
</style>
