<script lang="ts">
  import { badgeHue, badgeInitials } from "$lib/badge";
  import Icon from "../Icon.svelte";

  let { src, label, identity }: { src?: string; label: string; identity: string } = $props();
  let failed = $state<string>();
  const image = $derived(src && src !== failed ? src : null);
</script>

<span class="project-icon" class:image={!!image} style:--h={badgeHue(identity)} aria-hidden="true">
  {#if image}<img src={image} alt="" onerror={() => { failed = src; }} />
  {:else if identity === "unassigned"}<Icon name="ghost" size={14} />
  {:else}{badgeInitials(label)}{/if}
</span>

<style>
  .project-icon { display: inline-flex; align-items: center; justify-content: center; width: 22px; height: 22px; flex-shrink: 0; border-radius: 5px; background: hsl(var(--h) 45% 50% / .18); color: hsl(var(--h) 60% 70%); font-size: 9px; font-weight: 700; }
  .image { background: transparent; }
  img { width: 100%; height: 100%; object-fit: contain; border-radius: inherit; }
</style>
