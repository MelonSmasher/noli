<script lang="ts">
  import type { Snippet } from "svelte";
  import type { IconName } from "@melonsmasher/noli-presentation/brand";
  import Icon from "../Icon.svelte";

  // An empty or unavailable group: icon, one title, one line and the next step.
  let { icon = "list", title, description, action }: {
    icon?: IconName;
    title: string;
    description?: string | Snippet;
    action?: Snippet;
  } = $props();
</script>

<div class="settings-empty">
  <span class="media"><Icon name={icon} size={16} /></span>
  <p class="title">{title}</p>
  {#if description}<p class="description">{#if typeof description === "string"}{description}{:else}{@render description()}{/if}</p>{/if}
  {#if action}<div class="action">{@render action()}</div>{/if}
</div>

<style>
  .settings-empty { display: flex; flex-direction: column; align-items: center; gap: 4px; padding: 24px 16px; text-align: center; }
  .media { display: inline-flex; align-items: center; justify-content: center; width: 32px; height: 32px; margin-bottom: 6px; border-radius: var(--radius-lg); background: var(--panel-raised); color: var(--muted); }
  p { margin: 0; max-width: 420px; }
  .title { color: var(--text); font-size: var(--fs-md); font-weight: 500; }
  .description { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; overflow-wrap: anywhere; }
  .action { display: flex; flex-wrap: wrap; justify-content: center; gap: 8px; margin-top: 10px; }
</style>
