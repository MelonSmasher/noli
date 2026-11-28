<script lang="ts">
  import type { TaskSnapshotChange } from "@melonsmasher/noli-contracts";
  import { snapshotChangeLabel, snapshotFieldSides, snapshotRepositoryText, taskSnapshotStatus } from "@melonsmasher/noli-presentation/timeline";
  import { clockTime } from "$lib/format";
  import Icon from "./Icon.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";

  let { change, open = false, onOpenChange }: { change: TaskSnapshotChange; open?: boolean; onOpenChange?: (open: boolean) => void } = $props();
  const label = $derived(snapshotChangeLabel(change));
</script>

<details class="issue-change" {open} ontoggle={(event) => onOpenChange?.(event.currentTarget.open)}>
  <summary class="activity-head"><span class="activity-icon"><Icon name="tasks" size={16} /></span><span class="activity-label"><span class="label">{label}</span><time>{clockTime(change.observed_ms)}</time></span><StatusGlyph status={taskSnapshotStatus(change)} label={label} /><span class="caret activity-caret" aria-hidden="true"><Icon name="chevron" size={12} /></span></summary>
  <div class="change-body">
    <p class="context">External issue context. Your instructions are unchanged.</p>
    {#if change.notice.lifecycle.includes("unavailable")}
      <p>The issue was deleted or is no longer visible. This attempt is retained.</p>
    {/if}
    {#if change.notice.lifecycle.includes("permission_lost")}
      <p>The acting account cannot read this issue. No new content was accepted.</p>
    {/if}
    {#if change.notice.lifecycle.includes("reopened")}
      <p>The existing attempt continues. Reopening did not start another attempt.</p>
    {/if}
    {#if change.notice.lifecycle.includes("transferred")}
      <section aria-label="Issue location changed">
        <h4>Repository</h4>
        <!-- svelte-ignore a11y_no_noninteractive_tabindex (Named read-only regions need keyboard focus so long values can be scrolled.) -->
        <div class="sides">
          <div class="before"><span class="side-label">Before</span><pre tabindex="0" role="region" aria-label="Repository before">{snapshotRepositoryText(change.before_issue.repository)}</pre><pre tabindex="0" role="region" aria-label="Issue URL before">{change.before_issue.web_url}</pre></div>
          <div class="after"><span class="side-label">After</span><pre tabindex="0" role="region" aria-label="Repository after">{snapshotRepositoryText(change.after_issue.repository)}</pre><pre tabindex="0" role="region" aria-label="Issue URL after">{change.after_issue.web_url}</pre></div>
        </div>
      </section>
    {/if}
    {#each change.fields as field (field.field)}
      {@const sides = snapshotFieldSides(field)}
      <section aria-label={`${sides.label} changed`}>
        <h4>{sides.label}</h4>
        <!-- svelte-ignore a11y_no_noninteractive_tabindex (Named read-only regions need keyboard focus so long values can be scrolled.) -->
        <div class="sides">
          <div class="before">
            <span class="side-label">Before</span>
            {#if sides.before.values?.length}<ul>{#each sides.before.values as value, index}<li><pre tabindex="0" role="region" aria-label={`${sides.label} before ${index + 1}`}>{value}</pre></li>{/each}</ul>{:else if sides.before.absence}<span class="absence">{sides.before.absence === "not_set" ? "Not set" : "Empty"}</span>{:else}<pre tabindex="0" role="region" aria-label={`${sides.label} before`}>{sides.before.text}</pre>{/if}
          </div>
          <div class="after">
            <span class="side-label">After</span>
            {#if sides.after.values?.length}<ul>{#each sides.after.values as value, index}<li><pre tabindex="0" role="region" aria-label={`${sides.label} after ${index + 1}`}>{value}</pre></li>{/each}</ul>{:else if sides.after.absence}<span class="absence">{sides.after.absence === "not_set" ? "Not set" : "Empty"}</span>{:else}<pre tabindex="0" role="region" aria-label={`${sides.label} after`}>{sides.after.text}</pre>{/if}
          </div>
        </div>
      </section>
    {/each}
    {#if change.fields.length === 0 && change.notice.lifecycle.every((kind) => kind === "changed")}<p>Issue revision changed. The tracked fields are unchanged.</p>{/if}
    <details class="revision"><summary>Revision</summary><dl>
      <dt>Before</dt><dd>{change.before_revision.updated_ms}:{change.before_revision.content_hash}</dd>
      <dt>After</dt><dd>{change.notice.revision.updated_ms}:{change.notice.revision.content_hash}</dd>
    </dl></details>
  </div>
</details>

<style>
  .issue-change { width: 100%; min-width: 0; color: var(--text); }
  summary { cursor: pointer; list-style: none; border-radius: 9px; font-size: var(--fs-sm); color: var(--text-2); }
  summary::-webkit-details-marker { display: none; }
  summary:hover { background: var(--panel-hover); }
  .label { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  time { flex-shrink: 0; font-size: var(--fs-xs); color: var(--muted); white-space: nowrap; }
  .caret { color: var(--faint); transition: transform 150ms ease; }
  .issue-change[open] > summary .caret { transform: rotate(180deg); }
  .change-body { padding: 8px 12px 0 47px; }
  .revision > summary { display: list-item; list-style: revert; font-size: var(--fs-xs); }
  p { margin: 0 0 10px; font-size: var(--fs-sm); }
  .context { color: var(--muted); }
  section { margin-bottom: 12px; }
  h4 { margin: 0 0 4px; font-size: var(--fs-sm); font-weight: 600; }
  .sides { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); gap: 8px; }
  .before, .after { min-width: 0; padding: 8px; border-radius: var(--radius-sm); }
  .before { background: var(--diff-del); }
  .after { background: var(--diff-add); }
  .side-label { display: block; font-size: var(--fs-xs); color: var(--text-2); margin-bottom: 4px; }
  pre { font-family: var(--mono); font-size: var(--fs-sm); line-height: 1.5; white-space: pre-wrap; overflow-wrap: anywhere; max-height: 320px; overflow-y: auto; margin: 0; tab-size: 4; }
  ul { margin: 0; padding-left: 16px; }
  li + li { margin-top: 4px; }
  .absence { color: var(--muted); font-size: var(--fs-sm); font-style: italic; }
  .revision { font-size: var(--fs-xs); }
  dl { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: 4px 8px; margin: 6px 0; }
  dt { color: var(--muted); }
  dd { margin: 0; overflow-wrap: anywhere; font-family: var(--mono); }
  @media (max-width: 600px) { .sides { grid-template-columns: minmax(0, 1fr); } }
</style>
