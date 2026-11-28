<script lang="ts" module>
  /** Ids a row hands its control, so the title labels it and the description describes it. */
  export type SettingsControlIds = { id: string; describedby: string | undefined };
</script>

<script lang="ts">
  import type { Snippet } from "svelte";
  import MixedSetting from "./MixedSetting.svelte";

  // One row anatomy for every setting: title, description, status, mixed and inheritance on the
  // left; the control on the right, or below it when the row is narrow. The title is a <label>
  // for the control, so clicking it focuses or toggles the control. Rows whose control is an
  // action (Delete, Restore) set `labelled={false}`: a button keeps its own name.
  let { id, title, description, controlId, labelled = true, control, status, mixed, preference, resetAction, tone, children }: {
    id?: string;
    title: string | Snippet;
    description?: string | Snippet;
    controlId?: string;
    labelled?: boolean;
    control?: Snippet<[SettingsControlIds]>;
    status?: Snippet;
    /** A `settingsScope` path; shows the per-machine values when they differ. */
    mixed?: string;
    preference?: Snippet;
    resetAction?: Snippet;
    tone?: "danger";
    children?: Snippet;
  } = $props();
  const uid = $props.id();
  const ids = $derived<SettingsControlIds>({ id: controlId ?? `${uid}-control`, describedby: description ? `${controlId ?? uid}-description` : undefined });
</script>

<div class="settings-row" class:danger={tone === "danger"} class:nested={!!children} {id} data-slot="settings-row">
  <div class="main">
    <div class="text">
      <div class="title-line">
        {#if labelled && control}
          <label class="title" for={ids.id}>{#if typeof title === "string"}{title}{:else}{@render title()}{/if}</label>
        {:else}
          <span class="title">{#if typeof title === "string"}{title}{:else}{@render title()}{/if}</span>
        {/if}
        {@render resetAction?.()}
      </div>
      {#if description}<p class="description" id={ids.describedby}>{#if typeof description === "string"}{description}{:else}{@render description()}{/if}</p>{/if}
      {#if status}<div class="status">{@render status()}</div>{/if}
      {#if mixed}<MixedSetting path={mixed} />{/if}
      {@render preference?.()}
    </div>
    {#if control}<div class="control">{@render control(ids)}</div>{/if}
  </div>
  {@render children?.()}
</div>

<style>
  .settings-row { container-type: inline-size; min-width: 0; padding: 12px 16px; outline: none; scroll-margin-top: 16px; }
  .settings-row.nested { padding-bottom: 12px; }
  .main { display: flex; flex-direction: column; gap: 10px; }
  .text { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
  .title-line { display: flex; align-items: center; gap: 6px; min-height: 20px; }
  .title { color: var(--text); font-size: var(--fs-md); font-weight: 500; overflow-wrap: anywhere; }
  label.title { cursor: default; }
  .danger .title { color: var(--bad); }
  .description { max-width: 580px; margin: 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; overflow-wrap: anywhere; }
  .status { padding-top: 1px; color: var(--muted); font-size: var(--fs-xs); }
  .status:empty, .description:empty { display: none; }
  .control { display: flex; align-items: center; gap: 8px; min-width: 0; }
  .control :global(.select), .control :global(input.input:not([type="number"])) { width: 100%; min-width: 0; }
  @container (min-width: 32rem) {
    .main { display: grid; grid-template-columns: minmax(0, 1fr) minmax(10rem, auto); align-items: center; gap: 32px; }
    .control { justify-content: flex-end; }
    .control :global(.select), .control :global(input.input:not([type="number"])) { width: 240px; }
  }
</style>
