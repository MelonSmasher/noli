<script lang="ts">
  import { onDestroy } from "svelte";
  import { clientCall } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { ciIdentity, ciSelection, type ForgeCiInspectionContext } from "$lib/forge-ci";
  import { ciApprovalSubject, ciControls } from "$lib/forge-ci-actions";
  import { approvalSubjectKey } from "@melonsmasher/noli-presentation/forge";
  import type { ForgeApprovalSubject, ForgeApprovalView, ForgeCacheContext, ForgeCiAction, ForgeCiActionsResponse, ForgeCiConfig, ForgeCiConfigMode, ForgeCiInputValue, ForgeCiJob, ForgeCiRun, ForgeFreshness, ForgeMutationRecord, ForgeResourceHandle } from "@melonsmasher/noli-contracts";

  let { context, partition, run, job, freshness, onchanged, onprepared }: { context: ForgeCiInspectionContext; partition: ForgeCacheContext; run?: ForgeCiRun; job?: ForgeCiJob; freshness: ForgeFreshness; onchanged?: () => void; onprepared?: (operationId: string) => void } = $props();
  let open = $state(false);
  let busy = $state(false);
  let error = $state("");
  let options = $state<ForgeCiActionsResponse | null>(null);
  let workflowId = $state("");
  let values = $state<Record<string, string>>({});
  let inputValues = $state<Record<string, string>>({});
  let triggerMode = $state<"api" | "private_token">("api");
  let triggerId = $state("");
  let triggerToken = $state("");
  let privateSelection = $state("");
  let configResult = $state<ForgeCiConfig | null>(null);
  let approval = $state<ForgeApprovalView | null>(null);
  let operation = $state<ForgeMutationRecord | null>(null);
  let epoch = 0;
  let alive = true;
  let selectionCleanup: { machineId: string; id: string } | null = null;
  onDestroy(() => { alive = false; epoch++; triggerToken = ""; if (selectionCleanup) void revokePrivateSelection(selectionCleanup.machineId, selectionCleanup.id); });
  const connected = $derived(store.isConnected(context.machineId));
  const server = $derived(store.servers[context.machineId]);
  const publication = $derived(server?.info?.forges);
  const forge = $derived(publication?.find(value => value.origin.id === partition.repository.origin));
  const account = $derived(forge?.accounts.find(value => value.id === partition.account));
  const thread = $derived(context.owner.type === "thread" ? store.open : null);
  const ownerAvailable = $derived(context.owner.type === "thread"
    ? thread?.machineId === context.machineId && thread.id === context.owner.thread_id && !store.openReadOnly && !store.viewingSuperseded && !store.closing
    : context.owner.account === partition.account && JSON.stringify(context.owner.repository) === JSON.stringify(partition.repository));
  const authorityReady = $derived(ownerAvailable && account?.state === "ready" && account.origin === partition.repository.origin
    && account.authorization_generation === partition.authorization_generation && forge?.origin.revision === partition.origin_revision
    && JSON.stringify(forge?.origin.ca_policy ?? null) === JSON.stringify(partition.ca_policy ?? null));
  const stamp = $derived(JSON.stringify([context, partition, run, job, freshness, server?.generation, server?.info?.server_id, publication, connected, ownerAvailable,
    context.owner.type === "thread" ? [store.openSummary?.binding_id, store.workspaceGit?.head, store.workspaceGit?.target] : null]));
  const source = $derived({ server, publication, stamp, context, owner: context.owner, partition, account, thread });
  let inspected = $state.raw<typeof source | null>(null);
  const current = $derived(connected && authorityReady && freshness.state === "fresh" && (!run || run.attempt === run.latest_attempt) && !job?.retried);
  const controls = $derived(ciControls(run, job, freshness));
  const github = $derived(options?.target.repository.provider === "github" || run?.handle.repository.provider === "github");
  const fields = $derived(github ? options?.workflow?.inputs.map(input => ({ name: input.name, required: input.required, choices: input.permitted_values })) ?? []
    : Object.entries(options?.policy.pipeline_variables ?? {}).map(([name, choices]) => ({ name, required: false, choices })));
  const pipelineFields = $derived(!github ? options?.pipeline_inputs ?? [] : []);
  const triggerReady = $derived(current && inspected === source && !run && !!options && !!context.selection?.git_ref && !!context.selection?.sha && (!github || !!options.workflow)
    && fields.every(field => !field.required || values[field.name] != null && values[field.name] !== "")
    && pipelineFields.every(field => !field.required || inputValues[field.name] != null && inputValues[field.name] !== "")
    && (github || triggerMode === "api" || !!privateSelection));

  $effect.pre(() => {
    source;
    if (selectionCleanup) void revokePrivateSelection(selectionCleanup.machineId, selectionCleanup.id);
    selectionCleanup = null;
    epoch++; inspected = null; options = null; approval = null; operation = null; values = {}; inputValues = {}; workflowId = "";
    triggerMode = "api"; triggerId = ""; triggerToken = ""; privateSelection = ""; configResult = null;
    busy = false; error = ""; open = false;
    return () => { epoch++; };
  });

  function owns(token: number, captured: typeof source) {
    return alive && token === epoch && captured === source && current;
  }
  function matchesTarget(target: ForgeResourceHandle, expected: ForgeResourceHandle) {
    return ciIdentity(target) === ciIdentity(expected) && target.web_url === expected.web_url;
  }
  function targetInPartition(target: ForgeResourceHandle, captured: typeof source) {
    return target.account === captured.partition.account && target.origin === captured.partition.repository.origin
      && JSON.stringify(target.repository) === JSON.stringify(captured.partition.repository.id);
  }
  function matchesInput(actual: unknown, expected: unknown): boolean {
    if (actual === expected) return true;
    if (Array.isArray(expected)) return Array.isArray(actual) && actual.length === expected.length && expected.every((value, index) => matchesInput(actual[index], value));
    if (!actual || !expected || typeof actual !== "object" || typeof expected !== "object" || Array.isArray(actual)) return false;
    const left = actual as Record<string, unknown>, right = expected as Record<string, unknown>;
    const names = Object.keys(right);
    return Object.keys(left).length === names.length && names.every(name => Object.hasOwn(left, name) && matchesInput(left[name], right[name]));
  }
  function matchesChoices(actual: Record<string, ForgeCiInputValue | undefined>, expected: Record<string, ForgeCiInputValue | undefined>) {
    return matchesInput(actual, expected);
  }
  function matchesAction(actual: ForgeCiAction, expected: ForgeCiAction) {
    if (actual.action !== expected.action) return false;
    switch (expected.action) {
      case "trigger_workflow": return actual.action === "trigger_workflow" && actual.workflow_id === expected.workflow_id
        && actual.git_ref === expected.git_ref && actual.sha === expected.sha && actual.declaration_sha === expected.declaration_sha
        && matchesChoices(actual.inputs, expected.inputs);
      case "trigger_pipeline": return actual.action === "trigger_pipeline" && actual.git_ref === expected.git_ref
        && actual.sha === expected.sha && matchesChoices(actual.variables, expected.variables)
        && matchesChoices(actual.inputs ?? {}, expected.inputs ?? {}) && JSON.stringify(actual.trigger ?? { kind: "api" }) === JSON.stringify(expected.trigger ?? { kind: "api" });
      case "approve_environment": return actual.action === "approve_environment" && JSON.stringify(actual.run) === JSON.stringify(expected.run)
        && actual.environment_id === expected.environment_id && (actual.deployment_id ?? null) === (expected.deployment_id ?? null);
      default: return JSON.stringify(actual) === JSON.stringify(expected);
    }
  }
  function matchesOperation(value: ForgeMutationRecord, captured: typeof source, subject: ForgeApprovalSubject, target: ForgeResourceHandle, action: ForgeCiAction) {
    const { actor, context: actual } = value.identity;
    const selected = captured.account;
    return !!selected && selected.state === "ready" && actor.account === selected.id && actor.origin === selected.origin
      && actor.user_id === selected.user_id && actor.login === selected.login && actor.authorization_generation === selected.authorization_generation
      && (actor.binding_generation ?? null) === (captured.partition.binding_generation ?? null)
      && JSON.stringify(actual) === JSON.stringify(captured.partition)
      && approvalSubjectKey(value.identity.subject) === approvalSubjectKey(subject)
      && matchesTarget(value.identity.target, target) && targetInPartition(value.identity.target, captured)
      && value.identity.payload.kind === "ci" && matchesAction(value.identity.payload.action, action)
      && value.identity.precondition.kind === "ci";
  }
  function matchesApproval(view: ForgeApprovalView, captured: typeof source, subject: ForgeApprovalSubject) {
    const binding = view.approval.binding;
    return binding.owner.server_id === captured.server?.info?.server_id
      && approvalSubjectKey(binding.owner.subject) === approvalSubjectKey(subject)
      && binding.operation_id === view.operation.identity.operation_id;
  }
  async function inspect(selected = workflowId) {
    if (!current || busy) return;
    const token = ++epoch; const captured = source;
    const machineId = context.machineId; const owner = $state.snapshot(captured.owner);
    const selection = ciSelection(run ? { ...context.selection, run: run.handle, attempt: run.attempt, sha: run.sha } : context.selection);
    busy = true; error = "";
    try {
      const { result } = await clientCall(machineId, { command: "forge.ci_actions", owner, request: { op: "inspect", selection, workflow_id: selected || null } });
      if (!owns(token, captured)) return;
      if (!targetInPartition(result.target, captured)) throw new Error("CI actions belong to another repository or account. Refresh CI.");
      inspected = captured; options = result; workflowId = selected; values = {}; inputValues = {}; configResult = null;
    } catch (cause) { if (owns(token, captured)) error = cause instanceof Error ? cause.message : "Could not inspect CI actions."; }
    finally { if (owns(token, captured)) busy = false; }
  }
  async function propose(action: ForgeCiAction) {
    if (!current || inspected !== source || !options || busy || operation && ["prepared", "dispatched", "unknown"].includes(operation.state)) return;
    const token = ++epoch; const captured = source;
    const machineId = context.machineId; const subject = ciApprovalSubject($state.snapshot(captured.owner));
    const proposed = $state.snapshot(action);
    const target = $state.snapshot("job" in proposed ? proposed.job.handle : "run" in proposed ? proposed.run.handle : options.target);
    busy = true; error = "";
    try {
      if (!targetInPartition(target, captured)) throw new Error("The CI target changed. Refresh CI before requesting approval.");
      const { result } = await clientCall(machineId, { command: "forge.approvals", subject, request: { op: "prepare", proposal: { target, payload: { kind: "ci", action: proposed }, precondition: { kind: "ci" } } } });
      if (!owns(token, captured)) return;
      if (result.op !== "approval") throw new Error("CI approval returned an unexpected result.");
      if (!matchesOperation(result.data.operation, captured, subject, target, proposed) || !matchesApproval(result.data, captured, subject)) throw new Error("The approval account or CI target changed. Check approval history.");
      approval = result.data; operation = result.data.operation;
      if (owns(token, captured)) onprepared?.(result.data.operation.identity.operation_id);
    } catch (cause) { if (owns(token, captured)) error = cause instanceof Error ? cause.message : "Could not request CI approval."; }
    finally { if (owns(token, captured)) busy = false; }
  }
  function trigger() {
    if (!triggerReady || !options || !context.selection?.git_ref || !context.selection.sha) return;
    const selected = Object.fromEntries(fields.filter(field => values[field.name] !== undefined && values[field.name] !== "").map(field => [field.name, values[field.name]]));
    if (github && options.workflow) void propose({ action: "trigger_workflow", workflow_id: options.workflow.id, git_ref: options.workflow.git_ref, sha: options.workflow.sha, declaration_sha: options.workflow.declaration_sha, inputs: selected });
    else if (!github) {
      const inputs: Record<string, ForgeCiInputValue> = {};
      for (const field of pipelineFields) {
        const value = inputValues[field.name];
        if (value == null || value === "") continue;
        if (field.input_type.kind === "boolean") inputs[field.name] = value === "true";
        else if (field.input_type.kind === "number") {
          try { const parsed: unknown = JSON.parse(value); if (typeof parsed !== "number" || !Number.isFinite(parsed)) throw new Error(); inputs[field.name] = parsed; }
          catch { error = `Choose a valid numeric value for ${field.name}.`; return; }
        } else if (field.input_type.kind === "array") {
          try { const parsed: unknown = JSON.parse(value); if (!Array.isArray(parsed)) throw new Error(); inputs[field.name] = parsed; }
          catch { error = `Choose a valid array value for ${field.name}.`; return; }
        } else inputs[field.name] = value;
      }
      void propose({ action: "trigger_pipeline", git_ref: context.selection.git_ref, sha: context.selection.sha, variables: selected, inputs,
        trigger: triggerMode === "private_token" ? { kind: "private_token", selection_id: privateSelection } : { kind: "api" } });
    }
  }
  async function revokePrivateSelection(machineId: string, selectionId: string) {
    try { await clientCall(machineId, { command: "forge", request: { op: "revoke_ci_trigger", selection_id: selectionId } }); return true; }
    catch { return false; }
  }
  async function revokeSelectedTrigger() {
    if (busy || !privateSelection) return;
    const selected = privateSelection; const captured = source; const token = ++epoch;
    privateSelection = ""; selectionCleanup = null; busy = true; error = "";
    const revoked = await revokePrivateSelection(captured.context.machineId, selected);
    if (!owns(token, captured)) return;
    busy = false;
    if (!revoked) {
      privateSelection = selected; selectionCleanup = { machineId: captured.context.machineId, id: selected };
      error = "Could not revoke the private selection. It remains active until disconnect or expiry.";
    }
  }
  async function selectPrivateTrigger() {
    if (!current || inspected !== source || !options || busy || !context.selection?.git_ref || !context.selection.sha || !triggerToken || !triggerId) return;
    const token = ++epoch; const captured = source;
    const secret = triggerToken; triggerToken = "";
    busy = true; error = "";
    try {
      const { result } = await clientCall(captured.context.machineId, { command: "forge", request: { op: "select_ci_trigger", repository: $state.snapshot(captured.partition.repository),
        subject: ciApprovalSubject($state.snapshot(captured.owner)), git_ref: context.selection.git_ref, sha: context.selection.sha, trigger_id: triggerId, token: secret } });
      if (result.op !== "select_ci_trigger") throw new Error("Private trigger selection returned an unexpected result.");
      if (!owns(token, captured)) { void revokePrivateSelection(captured.context.machineId, result.result.selection_id); return; }
      privateSelection = result.result.selection_id;
      selectionCleanup = { machineId: captured.context.machineId, id: privateSelection };
    } catch (cause) { if (owns(token, captured)) error = cause instanceof Error ? cause.message : "Could not select a private CI trigger token."; }
    finally { if (owns(token, captured)) busy = false; }
  }
  async function readConfig(mode: ForgeCiConfigMode) {
    if (!current || inspected !== source || busy || !context.selection?.git_ref || !context.selection.sha) return;
    const token = ++epoch; const captured = source;
    busy = true; error = ""; configResult = null;
    try {
      const { result } = await clientCall(context.machineId, { command: "forge.ci_actions", owner: $state.snapshot(captured.owner),
        request: { op: "config", git_ref: context.selection.git_ref, sha: context.selection.sha, mode } });
      if (!owns(token, captured)) return;
      if (!targetInPartition(result.target, captured) || !result.config || result.config.git_ref !== captured.context.selection?.git_ref || result.config.sha !== captured.context.selection?.sha) throw new Error("CI configuration belongs to another ref or account.");
      configResult = result.config;
    } catch (cause) { if (owns(token, captured)) error = cause instanceof Error ? cause.message : "Could not read CI configuration."; }
    finally { if (owns(token, captured)) busy = false; }
  }
  async function refreshOperation() {
    if (!operation || inspected !== source || operation.identity.payload.kind !== "ci" || busy || !current) return;
    const token = ++epoch; const captured = source;
    const previous = $state.snapshot(operation); const machineId = context.machineId;
    const subject = ciApprovalSubject($state.snapshot(captured.owner));
    busy = true; error = "";
    try {
      const request = previous.state === "unknown" || previous.state === "dispatched" ? { op: "reconcile" as const, operation_id: previous.identity.operation_id }
        : { op: "read" as const, operation_id: previous.identity.operation_id };
      const { result } = await clientCall(machineId, { command: "forge.approvals", subject, request });
      if (!owns(token, captured)) return;
      const value = result.op === "approval" ? result.data.operation : result.op === "operation" ? result.data : null;
      if (!value || previous.identity.payload.kind !== "ci" || value.identity.operation_id !== previous.identity.operation_id
        || !matchesOperation(value, captured, subject, previous.identity.target, previous.identity.payload.action)
        || result.op === "approval" && !matchesApproval(result.data, captured, subject)) throw new Error("The CI operation belongs to another account or target. Check approval history.");
      operation = value;
      if (result.op === "approval") approval = result.data;
      if (owns(token, captured) && value.state === "acknowledged") onchanged?.();
    } catch (cause) { if (owns(token, captured)) error = cause instanceof Error ? cause.message : "Could not check the CI operation."; }
    finally { if (owns(token, captured)) busy = false; }
  }
</script>

<div class="ci-controls">
  <button class="btn ghost sm" type="button" disabled={!current || busy} aria-expanded={open} onclick={() => { open = !open; if (open && !options) void inspect(); }}>{run ? job ? "Job actions" : "Run actions" : "Trigger CI"}</button>
  {#if open}
    <div class="ci-action-body" aria-busy={busy}>
      {#if error}<p role="alert" class="failure">{error}</p>{/if}
      {#if busy}<p role="status">Loading CI actions…</p>{/if}
      {#if options && inspected === source}
        {#if !run}
          {#if !context.selection?.git_ref || !context.selection?.sha}<p>Inspect a ref to capture its commit before triggering CI.</p>{/if}
          {#if github}
            <label>Workflow<select value={workflowId} disabled={busy} onchange={event => inspect(event.currentTarget.value)}><option value="">Choose a workflow</option>{#each options.workflows as workflow (workflow.id)}<option value={workflow.id}>{workflow.name}</option>{/each}</select></label>
          {/if}
          {#each fields as field (field.name)}
            <label>{field.name}{field.required ? " (required)" : ""}<select disabled={busy || !field.choices?.length} value={values[field.name] ?? ""} onchange={event => values = { ...values, [field.name]: event.currentTarget.value }}><option value="">{field.required ? "Choose a permitted value" : "Use provider default"}</option>{#each field.choices ?? [] as choice}<option value={choice}>{choice}</option>{/each}</select></label>
            {#if !field.choices?.length}<small>No nonsecret values are permitted for this input.</small>{/if}
          {/each}
          {#if !github}
            {#each pipelineFields as field (field.name)}
              <label>Input {field.name} ({field.input_type.kind}){field.required ? " (required)" : ""}<select disabled={busy || !field.permitted_values.length} value={inputValues[field.name] ?? ""} onchange={event => inputValues = { ...inputValues, [field.name]: event.currentTarget.value }}><option value="">{field.required ? "Choose a permitted value" : "Use provider default"}</option>{#each field.permitted_values as choice}<option value={choice}>{choice}</option>{/each}</select></label>
            {/each}
            <label>Pipeline source<select bind:value={triggerMode} disabled={busy || !!operation}><option value="api">Pipeline API</option><option value="private_token">Trigger API with private token</option></select></label>
            {#if triggerMode === "private_token"}
              {#if privateSelection}
                <p role="status">Private trigger token selected for this account and ref.</p>
                <button class="btn ghost sm" type="button" disabled={busy} onclick={revokeSelectedTrigger}>Revoke private selection</button>
              {:else}
                <label>Native trigger ID<input bind:value={triggerId} inputmode="numeric" autocomplete="off" disabled={busy} /></label>
                <label>Private trigger token<input bind:value={triggerToken} type="password" autocomplete="off" disabled={busy} /></label>
                <button class="btn ghost sm" type="button" disabled={busy || !triggerId || !triggerToken} onclick={selectPrivateTrigger}>Select private token</button>
                <small>Local administrators only. The token stays on this machine and never enters an agent proposal or timeline.</small>
              {/if}
            {/if}
            <div class="ci-action-buttons"><button class="btn ghost sm" type="button" disabled={busy || !context.selection?.sha} onclick={() => readConfig({ kind: "config" })}>View CI config</button><button class="btn ghost sm" type="button" disabled={busy || !context.selection?.sha} onclick={() => readConfig({ kind: "compile" })}>Compile CI config</button><button class="btn ghost sm" type="button" disabled={busy || !context.selection?.sha} onclick={() => readConfig({ kind: "lint" })}>Lint CI config</button></div>
            {#if configResult}
              <div class="ci-config-result" role="status"><p>{configResult.path} at {configResult.sha.slice(0, 12)}{configResult.valid == null ? "" : configResult.valid ? ": valid" : ": invalid"}</p>{#each configResult.errors as message}<p class="failure">{message}</p>{/each}{#each configResult.warnings as message}<p>{message}</p>{/each}{#if configResult.content}<pre>{configResult.content}</pre>{/if}{#if configResult.jobs.length}<p>Jobs: {configResult.jobs.join(", ")}</p>{/if}</div>
            {/if}
          {/if}
          <button class="btn sm" type="button" disabled={busy || !triggerReady || !!operation} onclick={trigger}>Request approval</button>
          <small>Manage permitted inputs in Settings &gt; Source control &gt; CI inputs.</small>
        {:else}
          <div class="ci-action-buttons">
            {#each controls as control (control.label)}<div class="ci-action"><span>{control.label}</span><button class="btn ghost sm" type="button" disabled={busy || !!operation} onclick={() => propose(control.action)}>Request approval</button></div>{/each}
            {#if !job}{#each options.environments as environment (environment.environment_id + ":" + (environment.deployment_id ?? ""))}<div class="ci-action"><span>Approve environment {environment.name}</span><button class="btn ghost sm" type="button" disabled={busy || !!operation || environment.can_approve === false} onclick={() => propose({ action: "approve_environment", run, environment_id: environment.environment_id, deployment_id: environment.deployment_id })}>Request approval</button></div>{/each}{/if}
          </div>
          {#if job && github && job.status !== "completed"}<p>GitHub can't cancel or play a single job.</p>{/if}
          {#if !job && !github}<small>Retry a specific job to retain the original and new job IDs.</small>{/if}
          {#if controls.some(control => control.highest) || !job && options.environments.length}<small>Manual play and environment approval require the highest approval tier.</small>{/if}
          {#if !job && options.environments.some(environment => environment.can_approve == null)}<small>GitLab checks deployment approver permission when sending. Approval does not play the deployment job.</small>{/if}
        {/if}
        {#each options.limitations as limitation}<p>{limitation}</p>{/each}
      {/if}
      {#if operation && inspected === source}
        <div class="ci-operation" role="status">
          {#if operation.state === "prepared"}
            <p>{approval?.approval.state === "denied" ? "CI action denied. Nothing was sent." : approval?.approval.state === "approved" ? "Approved. Check outcome to confirm." : "Awaiting approval in the input dock. Nothing was sent."}</p>
          {:else if operation.state === "unknown" || operation.state === "dispatched"}<p>Outcome not confirmed. Check the original operation without retrying it.</p>
          {:else if operation.state === "acknowledged"}<p>CI action confirmed.</p>
          {:else}<p>{operation.detail ?? "CI action was not sent. Refresh its target before making a new request."}</p>{/if}
          <details><summary>Operation details</summary><small>{operation.identity.operation_id}</small></details>
          <div class="ci-action-buttons">
            <button class="btn ghost sm" type="button" disabled={busy} onclick={() => refreshOperation()}>Check outcome</button>
            {#if operation.state === "unknown"}<button class="btn ghost sm" type="button" disabled={busy || !current} onclick={() => { if (alive && current && inspected === source) onchanged?.(); }}>Refresh run history</button>{/if}
          </div>
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .ci-controls { min-width: 0; }
  .ci-action-body { display: grid; gap: 8px; padding: 8px 0; max-width: 560px; }
  .ci-action-body p { margin: 0; overflow-wrap: anywhere; }
  .ci-action-body label { display: grid; gap: 4px; }
  select { min-width: 0; width: 100%; }
  .ci-action { display: flex; gap: 6px; align-items: center; flex-wrap: wrap; }
  .ci-action + .ci-action { border-left: 1px solid var(--border); padding-left: 6px; }
  .ci-action-buttons { display: flex; flex-wrap: wrap; gap: 6px; }
  .ci-operation { border-top: 1px solid var(--border); padding-top: 8px; display: grid; gap: 6px; }
  .ci-config-result { min-width: 0; }
  .ci-config-result pre { max-height: 320px; overflow: auto; white-space: pre-wrap; overflow-wrap: anywhere; }
  small { color: var(--muted); overflow-wrap: anywhere; }
  .failure { color: var(--bad); }
  summary { cursor: pointer; }
  button:focus-visible, summary:focus-visible, input:focus-visible, select:focus-visible { outline: 2px solid var(--text-2); outline-offset: 2px; }
</style>
