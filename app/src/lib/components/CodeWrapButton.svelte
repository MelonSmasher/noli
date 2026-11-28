<script lang="ts">
  import { codeWrap } from "$lib/markdown-reading.svelte";
  let { container }: { container: HTMLElement | null } = $props();
  $effect(() => { container?.classList.toggle("code-wrap-enabled", codeWrap.enabled); });
</script>

<button type="button" class="code-wrap-button" aria-label="Wrap code lines" aria-pressed={codeWrap.enabled}
  data-tooltip={codeWrap.enabled ? "Unwrap code lines" : "Wrap code lines"} onclick={() => codeWrap.toggle()}>
  <svg width="15" height="15" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><path d="M2 3h12M2 7h9a3 3 0 0 1 0 6H8m2-2-2 2 2 2M2 11h3" /></svg>
</button>
