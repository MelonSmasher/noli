<script lang="ts">
  import type { Snippet } from "svelte";
  import type { IconName } from "@melonsmasher/noli-presentation/brand";
  import Icon from "../Icon.svelte";
  import SettingsGroup from "./SettingsGroup.svelte";

  // Every settings page is built from these: one heading style, one optional note, one group.
  // `id` makes the section a search target; `device` marks settings saved on this device
  // whatever machine the page's scope sentence names.
  let { id, title, hideTitle = false, icon, description, device = false, variant = "grouped", disabled, label, collapsed = false, titleAction, headerAction, footer, children }: {
    id?: string;
    title: string;
    hideTitle?: boolean;
    icon?: IconName;
    description?: string | Snippet;
    device?: boolean;
    variant?: "grouped" | "plain";
    disabled?: boolean;
    label?: string;
    /** Hides the group (a Show/Hide header action toggles it) without unmounting its rows. */
    collapsed?: boolean;
    titleAction?: Snippet;
    headerAction?: Snippet;
    /** Notes, errors and actions shown below the group. */
    footer?: Snippet;
    children: Snippet;
  } = $props();
  const uid = $props.id();
  const headingId = $derived(`${id ?? uid}-heading`);
</script>

<section class="settings-section" {id} aria-labelledby={headingId}>
  {#if hideTitle}
    <h2 class="sr-only" id={headingId}>{title}</h2>
  {:else}
    <div class="head">
      <div class="title">
        <h2 id={headingId}>{#if icon}<Icon name={icon} size={14} />{/if}{title}</h2>
        {#if device}<span class="device" data-tooltip="Saved on this device, whichever machine is selected"><Icon name="monitor" size={12} />This device</span>{/if}
        {@render titleAction?.()}
      </div>
      {#if headerAction}<div class="actions">{@render headerAction()}</div>{/if}
    </div>
  {/if}
  {#if description}
    <p class="description">{#if typeof description === "string"}{description}{:else}{@render description()}{/if}</p>
  {/if}
  <SettingsGroup {variant} {disabled} {label} hidden={collapsed}>{@render children()}</SettingsGroup>
  {@render footer?.()}
</section>

<style>
  .settings-section { display: flex; flex-direction: column; gap: 10px; min-width: 0; outline: none; scroll-margin-top: 16px; }
  .head { display: flex; align-items: center; justify-content: space-between; gap: 16px; min-height: 28px; padding: 0 14px; }
  .title { display: flex; align-items: center; gap: 8px; min-width: 0; }
  h2 { display: flex; align-items: center; gap: 8px; margin: 0; font-size: var(--fs-md); font-weight: 500; color: var(--text-2); }
  h2 :global(.icon) { color: var(--muted); }
  .actions { display: flex; align-items: center; justify-content: flex-end; gap: 6px; min-height: 28px; }
  .description { max-width: 600px; margin: -4px 0 2px; padding: 0 14px; color: var(--muted); font-size: var(--fs-xs); line-height: 1.55; }
  .device { display: inline-flex; align-items: center; gap: 4px; height: 18px; padding: 0 6px; border: 1px solid var(--border); border-radius: 999px; color: var(--muted); font-size: var(--fs-xs); white-space: nowrap; }
  .sr-only { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
</style>
