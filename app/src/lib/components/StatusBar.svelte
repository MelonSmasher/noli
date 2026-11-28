<script lang="ts">
  import SessionStatistics from "./SessionStatistics.svelte";
  import type { SubagentInfo as Subagent } from "@melonsmasher/noli-contracts";
  let { agentsOpen = false, selectedAgent = null, childSelected = false }: { agentsOpen?: boolean; selectedAgent?: Subagent | null; childSelected?: boolean } = $props();
</script>

<footer class="status-bar" aria-label="Session status bar">
  <SessionStatistics {agentsOpen} {selectedAgent} {childSelected} />
</footer>

<style>
  .status-bar { container-type: inline-size; position: relative; z-index: 50; box-sizing: border-box; height: 28px; flex-shrink: 0; display: flex; align-items: center; padding: 0 12px 0 0; background: var(--bg); color: var(--muted); font-size: 11px; }
</style>
