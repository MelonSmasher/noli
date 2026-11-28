<script lang="ts">
  import Markdown from "./Markdown.svelte";
  import { structuredReport } from "@melonsmasher/noli-presentation/timeline";
  let { source }: { source: string } = $props();
  const fields = $derived.by(() => {
    const report = structuredReport(source);
    return report ? Object.entries(report) : null;
  });
</script>

{#if fields}
  <dl class="report-fields">
    {#each fields as [name, value] (name)}
      <div><dt>{name}</dt><dd>{#if typeof value === "string"}<Markdown source={value} />{:else if value !== null && typeof value === "object"}<pre>{JSON.stringify(value, null, 2)}</pre>{:else}<span>{value === null ? "null" : String(value)}</span>{/if}</dd></div>
    {/each}
  </dl>
{:else}
  <Markdown {source} message />
{/if}

<style>
  .report-fields { display: flex; flex-direction: column; gap: 12px; margin: 0; }
  .report-fields > div + div { padding-top: 12px; border-top: 1px solid var(--border); }
  dt { color: var(--muted); font: 600 var(--fs-xs) var(--mono); margin-bottom: 4px; overflow-wrap: anywhere; }
  dd { margin: 0; min-width: 0; overflow-wrap: anywhere; }
  pre { margin: 0; max-height: 320px; overflow: auto; white-space: pre-wrap; font: var(--fs-xs)/1.5 var(--mono); color: var(--text-2); }
</style>
