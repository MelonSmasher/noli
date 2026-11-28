<script lang="ts">
  import finder from "$lib/assets/finder.png";
  import explorer from "$lib/assets/explorer.svg";
  import zed from "$lib/assets/zed.png";
  let { id, name, size = 16 }: { id: string; name?: string; size?: number } = $props();
</script>

{#if id === "zed" || (id === "files" && (name === "Finder" || name === "File Explorer"))}
  <img src={id === "zed" ? zed : name === "Finder" ? finder : explorer} width={size} height={size} alt="" aria-hidden="true" />
{:else}
<svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
  {#if id === "vscode" || id === "code" || id === "vscode-insiders"}
    <path fill="#23a9f2" d="m17 1 6 3v16l-6 3L7 15l-4 3-3-2 5-4-5-4 3-2 4 3zm0 6-7 5 7 5z" />
  {:else if id === "cursor"}
    <path fill="currentColor" d="m12 1 10 6v11l-10 5-10-5V7zm0 3L5 8l7 4 7-4zm-8 6v7l7 4v-7z" />
  {:else if id === "windsurf"}
    <path fill="#40d9c0" d="M2 6h5v9l4-4V6h5v8l6-6v7l-7 7h-4v-5l-5 5H2z" />
  {:else if id === "sublime"}
    <path fill="#ff9800" d="m3 5 18-4v6L9 10l12 3v6L3 23v-6l12-3-12-3z" />
  {:else if id === "files"}
    <path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" d="M2 6a2 2 0 0 1 2-2h5l3 3h8a2 2 0 0 1 2 2v11H2z" />
  {:else if id === "vim" || id === "nvim" || id === "neovim"}
    <path fill="#459b50" d="m12 1 11 11-11 11L1 12z" /><path fill="white" d="M5 6h4l2 10 5-10h4l-9 14H8z" />
  {:else}
    <g stroke="currentColor" fill="none" stroke-width="1.8"><rect x="2" y="3" width="20" height="18" rx="3" /><path d="m6 8 4 4-4 4m7 0h5" /></g>
  {/if}
</svg>
{/if}

<style>
  img { display: block; flex-shrink: 0; object-fit: contain; }
</style>
