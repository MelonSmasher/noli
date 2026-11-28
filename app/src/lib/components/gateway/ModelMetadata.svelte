<script lang="ts">
  import type { ModelRuleDto } from "@melonsmasher/noli-contracts";
  import { optionalLimit } from "./compatible-form";
  import { updateModelRule } from "./policy-form";
  let { rule, disabled, onsave }: { rule: ModelRuleDto | undefined; disabled: boolean; onsave: (rule: ModelRuleDto) => Promise<void> } = $props();
  let name = $state("");
  let alias = $state("");
  let context = $state("");
  let output = $state("");
  let concurrent = $state("");
  let error = $state("");
  $effect(() => { name = rule?.display_name ?? ""; alias = rule?.alias ?? ""; context = rule?.capabilities?.context_window?.toString() ?? ""; output = rule?.capabilities?.max_output_tokens?.toString() ?? ""; concurrent = rule?.max_concurrent?.toString() ?? ""; error = ""; });
  async function save() {
    try {
      const capabilities = { ...rule?.capabilities, context_window: optionalLimit(context), max_output_tokens: optionalLimit(output) };
      const patch = { display_name: name.trim() || null, alias: alias.trim() || null, capabilities: capabilities.context_window || capabilities.max_output_tokens ? capabilities : null, max_concurrent: optionalLimit(concurrent) };
      await onsave(updateModelRule(rule, patch));
    } catch (failure) { error = failure instanceof Error ? failure.message : String(failure); }
  }
</script>
<details class="metadata-editor"><summary>Model metadata overrides</summary><p>Blank fields use discovered values.</p><fieldset {disabled}><div class="fields"><label>Display name<input class="input" bind:value={name} placeholder="From discovery" /></label><label>Routing alias<input class="input" bind:value={alias} placeholder="No alias" /></label><label>Context tokens<input class="input" type="number" min="1" step="1" value={context} oninput={event => context = event.currentTarget.value} placeholder="From discovery" /></label><label>Maximum output tokens<input class="input" type="number" min="1" step="1" value={output} oninput={event => output = event.currentTarget.value} placeholder="From discovery" /></label><label>Concurrent requests per account<input class="input" type="number" min="1" step="1" value={concurrent} oninput={event => concurrent = event.currentTarget.value} placeholder="Unlimited" /></label></div><button class="btn sm" type="button" onclick={() => void save()}>Save metadata</button></fieldset>{#if error}<p class="error" role="alert">{error}</p>{/if}</details>
<style>
  .metadata-editor { margin-top: 12px; padding-top: 12px; border-top: 1px solid var(--border); } summary { cursor: pointer; font-size: var(--fs-xs); font-weight: 500; }
  p { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; } fieldset { border: 0; padding: 0; margin: 0; min-width: 0; }
  .fields { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 12px; margin: 12px 0; } label { display: flex; flex-direction: column; gap: 6px; font-size: var(--fs-xs); color: var(--muted); }
  input { min-width: 0; } .error { color: var(--bad); }
  @media (max-width: 600px) { .fields { grid-template-columns: minmax(0, 1fr); } }
</style>
