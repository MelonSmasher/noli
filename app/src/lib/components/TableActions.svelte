<script lang="ts">
  import { tableText } from "$lib/markdown-reading.svelte";
  import { onDestroy } from "svelte";
  import { saveTextFile } from "$lib/api";
  let { table }: { table: HTMLTableElement } = $props();
  let status = $state("");
  let timer: ReturnType<typeof setTimeout> | undefined;
  let saving = $state(false);
  async function copy(format: "markdown" | "tsv") {
    clearTimeout(timer);
    try {
      await navigator.clipboard.writeText(tableText(table, format));
      status = `Table copied as ${format === "markdown" ? "Markdown" : "TSV"}`;
    } catch { status = "Could not copy table. Try again."; }
    timer = setTimeout(() => status = "", 2000);
  }
  async function exportCsv() {
    if (saving) return;
    clearTimeout(timer);
    saving = true;
    status = "Choosing where to save…";
    try {
      status = await saveTextFile("csv", tableText(table, "csv")) ? "Table saved as CSV" : "CSV export cancelled";
    } catch { status = "Could not save CSV. Try again."; }
    finally { saving = false; }
  }
  onDestroy(() => clearTimeout(timer));
</script>

<div class="table-actions" role="group" aria-label="Table reading controls">
  <button type="button" aria-label="Copy table as Markdown" onclick={() => copy("markdown")}>Copy Markdown</button>
  <button type="button" aria-label="Copy table as TSV" onclick={() => copy("tsv")}>Copy TSV</button>
  <button type="button" aria-label="Export table as CSV" disabled={saving} onclick={exportCsv}>Export CSV</button>
  <span class="table-status" role="status">{status}</span>
</div>

<style>
  .table-actions { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; padding: 3px 0; user-select: none; }
  button { color: var(--muted); background: transparent; border: 1px solid transparent; border-radius: var(--radius-sm); padding: 3px 6px; font: var(--fs-xs)/1.4 var(--font); cursor: pointer; }
  button:hover { color: var(--text); background: var(--panel-hover); }
  button:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .table-status { color: var(--muted); font-size: var(--fs-xs); }
</style>
