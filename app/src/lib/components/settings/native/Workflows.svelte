<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { onDestroy, untrack } from "svelte";
  import type { NativeSettingsController } from "$lib/native-settings.svelte";
  import type { NativePage } from "$lib/native-settings";
  import { store } from "$lib/store.svelte";
  let { controller, page }: { controller: NativeSettingsController; page: NativePage } = $props();
  type Field = { name: string; type: string; required: boolean; secret?: boolean; description?: string; min?: number; max?: number; multiline?: boolean; maxLength?: number };
  type Workflow = { name: string; available: boolean; confirmation: boolean; readOnly: boolean; description: string; parameters: string[]; fields?: Field[]; prerequisite?: string };
  let workflows = $state<Workflow[]>([]);
  let selected = $state("");
  let values = $state<Record<string, string>>({});
  let trusted = $state(false);
  let busy = $state(false);
  let error = $state("");
  let result = $state("");
  let generation = 0;
  let alive = true;
  onDestroy(() => { alive = false; ++generation; });
  function target() {
    const owner = controller, machine = controller.machineId, profile = controller.profile, currentPage = page, token = generation;
    return { owner, machine, profile, current: () => alive && owner === controller && machine === controller.machineId && profile === controller.profile && currentPage === page && token === generation };
  }
  const prefixes = $derived(page === "tools" ? ["plugins.", "marketplaces.", "mcp.", "lsp.", "dap."] : page === "knowledge" ? ["memory."] : page === "behavior" ? ["plan."] : page === "runtime" ? ["dependencies."] : []);
  const visible = $derived(workflows.filter(item => prefixes.some(prefix => item.name.startsWith(prefix))));
  const workflow = $derived(visible.find(item => item.name === selected));
  const fields: Field[] = $derived(workflow?.fields ?? workflow?.parameters.map(name => ({ name, type: name === "trust" ? "boolean" : name === "value" ? "json" : "string", required: true, secret: name === "secret" })) ?? []);
  const local = $derived((store.machine(controller.machineId)?.machine.transport.kind ?? (controller.machineId === "local" ? "local" : "")) === "local");
  const requiresLocal = $derived(!local && !!workflow && ((workflow.name.startsWith("credentials.") && !["credentials.list", "credentials.disabled"].includes(workflow.name)) || trusted || fields.some(field => field.name === "trust" && field.required)));
  $effect(() => {
    controller; controller.machineId; controller.profile; page;
    untrack(() => { ++generation; workflows = []; selected = ""; values = {}; trusted = false; result = ""; error = ""; busy = false; void load(); });
  });
  async function load() {
    const scope = target();
    error = "";
    try {
      const response = await scope.owner.request({ action: "workflow", workflow: "inventory", parameters: {}, confirmed: false });
      if (!scope.current()) return;
      if (response.kind !== "workflow") throw new Error("Unexpected workflow inventory.");
      const data = response.data as { workflows?: Workflow[] };
      if (!Array.isArray(data.workflows)) throw new Error("Invalid native workflow inventory.");
      workflows = data.workflows;
    } catch (cause) { if (scope.current()) error = cause instanceof Error ? cause.message : String(cause); }
  }
  async function run() {
    if (!workflow?.available || busy || requiresLocal) return;
    if (workflow.confirmation && !window.confirm(`${workflow.description} Proceed in this machine’s Oh My Pi environment?`)) return;
    const scope = target(), action = workflow, actionFields = fields;
    busy = true; error = ""; result = "";
    try {
      const parameters: Record<string, unknown> = {};
      for (const field of actionFields) {
        if (field.name === "trust") { parameters[field.name] = trusted; continue; }
        const text = values[field.name] ?? "";
        if (!field.required && !text.trim()) continue;
        if (field.type === "json") parameters[field.name] = JSON.parse(text);
        else if (["integer", "number"].includes(field.type)) {
          if (!text.trim()) throw new Error(`Enter a valid ${field.name}.`);
          const value = Number(text);
          if (!Number.isFinite(value) || (field.type === "integer" && !Number.isInteger(value))) throw new Error(`Enter a valid ${field.name}.`);
          parameters[field.name] = value;
        } else if (field.type === "boolean") parameters[field.name] = text === "true";
        else parameters[field.name] = text;
      }
      const response = await scope.owner.request({ action: "workflow", workflow: action.name, parameters, confirmed: action.confirmation });
      if (!scope.current()) return;
      if (response.kind !== "workflow") throw new Error("Unexpected workflow result.");
      const output = JSON.stringify(response.data, null, 2);
      if (!action.readOnly) {
        await scope.owner.load(scope.machine, scope.profile);
        if (!scope.current()) return;
        if (scope.owner.error) throw new Error(`The native action completed, but settings readback failed: ${scope.owner.error}`);
      }
      result = output;
    } catch (cause) { if (scope.current()) error = cause instanceof Error ? cause.message : String(cause); }
    finally { if (scope.current()) { const secretNames = new Set(actionFields.filter(field => field.secret).map(field => field.name)); values = Object.fromEntries(Object.entries(values).filter(([key]) => !secretNames.has(key))); busy = false; } }
  }
</script>
{#if visible.length || error}
  <details class="workflows"><summary>Native actions & diagnostics</summary>
    <button class="btn ghost sm" disabled={busy} onclick={load}>Refresh native actions</button>
    <label>Action<select use:styledSelect class="select" bind:value={selected} disabled={busy} onchange={() => { values = {}; result = ""; trusted = false; error = ""; }}><option value="">Choose an action</option>{#each visible as item}<option value={item.name}>{item.name}{item.available ? "" : " — unavailable"}</option>{/each}</select></label>
    {#if workflow}<p>{workflow.description}</p>
      {#if requiresLocal}<p>Confirm on execution machine: credential mutations and code-execution trust must be approved there.</p>{/if}
      {#if !workflow.available}<p class="error">{workflow.prerequisite}</p>
      {:else}<form onsubmit={(event) => { event.preventDefault(); void run(); }}>
        {#each fields as field}{#if field.name === "trust"}<label class="trust"><input type="checkbox" bind:checked={trusted} disabled={busy || !local} />I trust this plugin or dependency to execute code when approved on the execution machine.</label>{:else if field.type === "boolean"}<label>{field.description ?? field.name}<select use:styledSelect class="select" bind:value={values[field.name]} disabled={busy || requiresLocal} required={field.required}><option value="">Choose…</option><option value="true">Enabled</option><option value="false">Disabled</option></select></label>{:else}<label>{field.description ?? field.name}{#if field.multiline || field.type === "json"}<textarea class="input" bind:value={values[field.name]} disabled={busy || requiresLocal} required={field.required} maxlength={field.maxLength} rows="4" spellcheck="false"></textarea>{:else}<input class="input" type={field.secret ? "password" : ["integer", "number"].includes(field.type) ? "number" : "text"} bind:value={values[field.name]} disabled={busy || requiresLocal} autocomplete={field.secret ? "new-password" : "off"} required={field.required} min={field.min} max={field.max} maxlength={field.maxLength} step={field.type === "integer" ? 1 : "any"} />{/if}</label>{/if}{/each}
        <button class="btn" type="submit" disabled={busy || requiresLocal || (workflow.parameters.includes("trust") && !trusted)}>{busy ? "Working…" : workflow.readOnly ? "Run diagnostic" : "Apply native action"}</button>
      </form>{/if}
    {/if}
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    {#if result}<div role="region" aria-label="Native action result"><pre>{result}</pre></div>{/if}
    {#if result && workflow && !workflow.readOnly && /^(plugins|marketplaces|dependencies)\./.test(workflow.name)}<p role="status">Changes are saved in this machine’s native environment. Start a new OMP session to load them.</p>{/if}
  </details>
{/if}
<style>
  .workflows { margin-top: 24px; padding-top: 16px; border-top: 1px solid var(--border); }
  summary { font-size: var(--fs-sm); font-weight: 600; cursor: pointer; margin-bottom: 16px; }
  label { display: flex; flex-direction: column; gap: 6px; font-size: var(--fs-xs); margin: 12px 0; max-width: 480px; }
  .trust { flex-direction: row; align-items: start; }
  p { color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }
  pre { overflow: auto; max-height: 320px; padding: 12px; border: 1px solid var(--border); border-radius: var(--radius); font-size: var(--fs-xs); white-space: pre-wrap; overflow-wrap: anywhere; }
  .error { color: var(--text); border-left: 2px solid var(--muted); padding-left: 10px; }
</style>
