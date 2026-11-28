<script lang="ts">
  import { tick, untrack } from "svelte";
  import { clientCall, readForgeBoards } from "$lib/api";
  import { BoardReader, fieldValueLabel, groupBoardItems, projectFieldValue } from "$lib/forge-boards";
  import { issueFetchLabel, issueHandleKey, issueNumber, type IssueReadSelection } from "$lib/forge-issues";
  import type { ForgeApprovalView, ForgeBoardSummary, ForgeBoardDefinition, ForgeBoardsResponse, ForgeBoardItem, ForgeBoardMutation, ForgeProjectField, ForgeMutationRecord, ForgeResourceHandle } from "@melonsmasher/noli-contracts";
  import { styledSelect } from "$lib/styled-select";
  import { store } from "$lib/store.svelte";

  let { selection, offline, onissue, onprepared }: { selection: IssueReadSelection; offline: boolean; onissue: (handle: ForgeResourceHandle) => void; onprepared?: (operationId: string) => void } = $props();
  let choices = $state<ForgeBoardSummary[]>([]);
  let choicesNext = $state<string | null>(null);
  let selected = $state("");
  let definition = $state<ForgeBoardDefinition | null>(null);
  let result = $state<ForgeBoardsResponse | null>(null);
  let listId = $state("");
  let groupId = $state("");
  let busy = $state(false);
  let error = $state("");
  let notice = $state("");
  let edit = $state<ForgeBoardItem | null>(null);
  let editFieldId = $state("");
  let editText = $state("");
  let clear = $state(false);
  let targetList = $state("");
  let pending = $state<ForgeMutationRecord | null>(null);
  let pendingApproval = $state<ForgeApprovalView["approval"] | null>(null);
  let fieldControl = $state<HTMLSelectElement | HTMLInputElement | undefined>();
  let editTrigger: HTMLButtonElement | undefined;
  let epoch = 0;
  let outcomeEpoch = 0;
  let alive = true;
  $effect(() => () => { alive = false; epoch++; outcomeEpoch++; reader.reset(null); });
  let reconciling = false;
  let reconcileAgain = false;
  const server = $derived(store.servers[selection.machineId]);
  const publication = $derived(server?.info?.forges);
  const accounts = $derived(publication?.flatMap(connection => connection.accounts));
  const threadOwner = $derived(selection.owner.type === "thread" ? store.open : null);
  const connected = $derived(store.isConnected(selection.machineId));
  const sourceKey = $derived(JSON.stringify([selection, offline, connected, server?.info?.server_id, server?.generation, publication,
    selection.owner.type === "thread" ? [store.open?.key, store.openSummary?.binding_id, store.openReadOnly, store.viewingSuperseded, store.closing, store.workspaceGit?.target, store.workspaceGit?.head] : null]));
  const scope = $derived({ key: sourceKey, server, publication, accounts, threadOwner, connected });
  const reader = new BoardReader(readForgeBoards, () => publication);
  const choice = $derived(choices.find(value => JSON.stringify(value.id) === selected));
  const page = $derived(result?.snapshot.data.type === "items" ? result.snapshot.data.value : null);
  const fields = $derived(definition?.provider === "github" ? definition.fields : []);
  const lists = $derived(definition?.provider === "gitlab" ? definition.lists : []);
  const editField = $derived(fields.find(value => value.id === editFieldId));
  const groups = $derived(groupBoardItems(page?.items ?? [], fields.find(value => value.id === groupId)));
  const ownerAvailable = $derived(selection.owner.type !== "thread" || store.open?.machineId === selection.machineId && store.open.id === selection.owner.thread_id && !store.openReadOnly && !store.viewingSuperseded && !store.closing);
  const writable = $derived(ownerAvailable && scope.connected && !offline && result?.snapshot.freshness.state === "fresh" && definition?.can_update === true);
  const pendingOperationId = $derived(pending?.identity.operation_id);

  $effect(() => {
    const operationId = pendingOperationId;
    void store.servers[selection.machineId]?.info?.forge_approval_revision;
    if (selection.owner.type === "thread") void store.servers[selection.machineId]?.threads[selection.owner.thread_id]?.revision;
    void scope;
    if (operationId) untrack(() => { void checkOutcome(); });
  });
  $effect.pre(() => {
    const currentScope = scope;
    epoch++; reader.reset(selection);
    outcomeEpoch++; pendingApproval = null;
    choices = []; choicesNext = null; selected = ""; definition = null; result = null; edit = null; pending = null; error = ""; notice = ""; busy = true; reconciling = false; reconcileAgain = false;
    void reader.read("choices", { action: "discover", after: null }, offline).then(value => {
      if (!alive || scope !== currentScope || !value || value.snapshot.data.type !== "boards") return;
      choices = value.snapshot.data.value.items; choicesNext = value.snapshot.data.value.next ?? null;
      if (value.snapshot.data.value.truncated) notice = "More boards exist. Open upstream to find a board beyond this page limit.";
    }).catch(reason => { if (alive && scope === currentScope) error = reason instanceof Error ? reason.message : String(reason); }).finally(() => { if (alive && scope === currentScope) busy = false; });
    return () => { epoch++; reader.reset(null); };
  });
  async function moreBoards() {
    if (!choicesNext || busy) return;
    const currentScope = scope; busy = true;
    try {
      const value = await reader.read("choices", { action: "discover", after: choicesNext }, offline);
      if (!alive || scope !== currentScope || value?.snapshot.data.type !== "boards") return;
      choices = value.snapshot.data.value.items; choicesNext = value.snapshot.data.value.next ?? null;
    } catch (reason) { if (alive && scope === currentScope) error = reason instanceof Error ? reason.message : String(reason); }
    finally { if (alive && scope === currentScope) busy = false; }
  }
  async function chooseBoard() {
    const request = ++epoch; const currentScope = scope;
    reader.reset(selection); definition = null; result = null; edit = null; pending = null; error = ""; notice = ""; listId = ""; groupId = ""; reconciling = false; reconcileAgain = false;
    outcomeEpoch++; pendingApproval = null;
    if (!choice) { busy = false; return; }
    const board = choice.id; busy = true;
    try {
      const value = await reader.read("definition", { action: "definition", board }, offline);
      if (request !== epoch || scope !== currentScope || value?.snapshot.data.type !== "definition") return;
      definition = value.snapshot.data.value;
      listId = definition.provider === "gitlab" ? definition.lists[0]?.id ?? "" : "";
      await loadItems(null);
    } catch (reason) { if (request === epoch && scope === currentScope) error = reason instanceof Error ? reason.message : String(reason); }
    finally { if (request === epoch && scope === currentScope) busy = false; }
  }
  async function loadItems(after: string | null) {
    if (!choice || definition?.provider === "gitlab" && !listId) return;
    const request = epoch; const currentScope = scope; const board = choice.id;
    busy = true; result = null; edit = null; error = "";
    try {
      const value = await reader.read("items", { action: "items", board, list_id: definition?.provider === "gitlab" ? listId : null, after }, offline);
      if (request === epoch && scope === currentScope && value) result = value;
    } catch (reason) { if (request === epoch && scope === currentScope) error = reason instanceof Error ? reason.message : String(reason); }
    finally { if (request === epoch && scope === currentScope) busy = false; }
  }
  function chooseField(field: ForgeProjectField | undefined) {
    editText = edit?.fields.find(value => value.field_id === field?.id)?.value.value ?? ""; clear = false;
  }
  async function beginEdit(item: ForgeBoardItem, trigger: HTMLButtonElement) {
    const captured = scope, request = epoch;
    edit = item; editTrigger = trigger; editFieldId = fields[0]?.id ?? ""; chooseField(fields[0]); targetList = ""; error = "";
    await tick(); if (captured === scope && request === epoch && edit === item && ownerAvailable) fieldControl?.focus();
  }
  function cancelEdit() { edit = null; if (editTrigger?.isConnected) editTrigger.focus(); }
  async function propose() {
    if (!edit || !definition || !writable || busy) return;
    const currentScope = scope; const request = epoch; const item = edit; const owner = selection.owner; const context = result?.context;
    error = ""; notice = "";
    try {
      let mutation: ForgeBoardMutation;
      if (definition.provider === "github") {
        if (!editField) throw new Error("Select a project field.");
        const value = projectFieldValue(editField, editText, clear);
        const expected = item.fields.find(value => value.field_id === editField!.id)?.value ?? null;
        if (JSON.stringify(expected) === JSON.stringify(value)) throw new Error("Choose a different value.");
        mutation = { action: "project_field", project_id: definition.project_id, field: editField, expected, value };
      } else {
        const source = definition.lists.find(value => value.id === listId); const target = definition.lists.find(value => value.id === targetList);
        if (!source || !target || source.id === target.id) throw new Error("Select another list.");
        mutation = { action: "move", board_id: definition.board_id, source, target };
      }
      busy = true;
      const response = await clientCall(selection.machineId, {
        command: "forge.approvals",
        subject: owner.type === "thread" ? { kind: "thread", thread_id: owner.thread_id } : { kind: "repository_human", repository: owner.repository },
        request: { op: "prepare", proposal: { target: item.handle, payload: { kind: "board", mutation }, precondition: { kind: "updated_at", value: item.updated_at } } },
      });
      if (scope !== currentScope || request !== epoch) return;
      if (response.result.op !== "approval") throw new Error("The board operation was not prepared.");
      const operation = response.result.data.operation;
      if (!context || JSON.stringify(operation.identity.context) !== JSON.stringify(context) || issueHandleKey(operation.identity.target) !== issueHandleKey(item.handle) || operation.identity.target.web_url !== item.handle.web_url) throw new Error("The acting account changed. Refresh before editing.");
      if (response.result.data.approval.binding.operation_id !== operation.identity.operation_id) throw new Error("The approval belongs to another operation. Open approval history.");
      outcomeEpoch++; reconciling = false; reconcileAgain = false;
      pending = operation; pendingApproval = response.result.data.approval; notice = "Waiting for approval."; cancelEdit();
      onprepared?.(operation.identity.operation_id);
    } catch (reason) { if (scope === currentScope && request === epoch) error = reason instanceof Error ? reason.message : String(reason); }
    finally { if (scope === currentScope && request === epoch) busy = false; }
  }
  async function checkOutcome() {
    if (!pending || !pendingApproval || !scope.connected || offline) return;
    if (reconciling) { reconcileAgain = true; return; }
    const currentScope = scope, request = epoch, outcomeRequest = outcomeEpoch;
    const owner = selection.owner, identity = pending.identity, binding = pendingApproval.binding;
    const current = () => alive && scope === currentScope && request === epoch && outcomeRequest === outcomeEpoch
      && pending?.identity.operation_id === identity.operation_id && pendingApproval?.binding.digest === binding.digest;
    const subject = owner.type === "thread" ? { kind: "thread" as const, thread_id: owner.thread_id } : { kind: "repository_human" as const, repository: owner.repository };
    reconciling = true;
    try {
      const response = await clientCall(selection.machineId, { command: "forge.approvals", subject, request: { op: "read", operation_id: identity.operation_id } });
      if (!current()) return;
      if (response.result.op !== "approval") throw new Error("The approval outcome is unavailable. Open approval history.");
      const view = response.result.data;
      if (JSON.stringify(view.approval.binding) !== JSON.stringify(binding) || JSON.stringify(view.operation.identity) !== JSON.stringify(identity)) throw new Error("The approval identity changed. Open approval history.");
      let operation = view.operation;
      if (operation.state === "dispatched" || operation.state === "unknown") {
        const reconciled = await clientCall(selection.machineId, { command: "forge.approvals", subject, request: { op: "reconcile", operation_id: identity.operation_id } });
        if (!current()) return;
        if (reconciled.result.op !== "operation" || JSON.stringify(reconciled.result.data.identity) !== JSON.stringify(identity)) throw new Error("The operation identity changed. Open approval history.");
        operation = reconciled.result.data;
      }
      const changed = operation.state === "acknowledged" && !!operation.evidence;
      const wasChanged = pending?.state === "acknowledged" && !!pending.evidence;
      pending = operation; pendingApproval = view.approval;
      const approval = view.approval;
      notice = changed ? "Changed."
        : operation.state === "prepared" && approval.state === "denied" ? "Approval denied. Not sent."
        : operation.state === "prepared" && approval.state === "cancelled" ? "Approval cancelled. Not sent."
        : operation.state === "prepared" && approval.state === "revoked" ? "Approval revoked. Not sent."
        : operation.state === "prepared" && approval.binding.expires_ms <= Date.now() ? "Approval expired. Not sent."
        : operation.state === "prepared" && approval.state === "approved" ? "Approved. Waiting to send."
        : operation.state === "prepared" && approval.state === "pending" ? "Waiting for approval."
        : operation.state === "dispatched" ? "Sent, confirming."
        : operation.state === "failed" ? "Change failed."
        : operation.state === "conflict" ? "Not sent. Refresh the board and review the change."
        : "Outcome unknown. Nothing will be retried automatically.";
      if (changed && !wasChanged) await loadItems(null);
    } catch (reason) { if (current()) error = reason instanceof Error ? reason.message : String(reason); }
    finally {
      if (current()) {
        reconciling = false;
        if (reconcileAgain) { reconcileAgain = false; void checkOutcome(); }
      }
    }
  }
</script>

<section class="boards" aria-label="Boards" aria-busy={busy}>
  <div class="controls">
    <label>Board<select use:styledSelect bind:value={selected} onchange={() => void chooseBoard()} disabled={busy} aria-label="Board"><option value="">No board</option>{#each choices as board (JSON.stringify(board.id))}<option value={JSON.stringify(board.id)}>{board.name}</option>{/each}</select></label>
    {#if choicesNext}<button class="btn sm" disabled={busy} onclick={() => void moreBoards()}>More boards</button>{/if}
    {#if definition?.provider === "github"}<label>Group this page<select use:styledSelect bind:value={groupId}><option value="">None</option>{#each fields as field (field.id)}<option value={field.id}>{field.name}</option>{/each}</select></label>{/if}
    {#if definition?.provider === "gitlab" && lists.length}<label>List<select use:styledSelect bind:value={listId} onchange={() => void loadItems(null)} disabled={busy}>{#each lists as list (list.id)}<option value={list.id}>{list.name}</option>{/each}</select></label>{/if}
    {#if definition}<button class="btn sm" disabled={busy} onclick={() => void chooseBoard()}>Refresh board</button>{/if}
  </div>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if notice}<p class="notice" role="status">{notice}</p>{/if}
  {#if !selected && !busy && !error}<p class="notice">{choices.length ? "Choose a board, or use issue filters and grouping below." : "No boards are configured for this repository. Use issue filters and grouping below."}</p>{/if}
  {#if definition && !definition.can_update}<p class="notice">Read-only for this account.</p>{/if}
  {#if result}<p class="notice">{issueFetchLabel(result.snapshot)}</p>{/if}
  {#if definition?.provider === "gitlab" && !lists.length}<p class="notice">This board has no available lists for this account and tier.</p>{/if}
  {#if page && !page.items.length}<p class="notice">No items on this page match this repository and list.{page.next ? " More items are available on the next page." : ""}</p>{/if}
  {#each groups as group (group.key)}
    {#if group.label}<h3>{group.label}</h3>{/if}
    {#each group.items as item (issueHandleKey(item.handle))}
      <div class="item">
        <button class="issue" onclick={() => onissue(item.issue)}><span>#{issueNumber(item.issue)}</span>{item.title}</button>
        {#if writable && (fields.length || lists.length > 1)}<button class="btn sm" disabled={busy} onclick={event => void beginEdit(item, event.currentTarget)}>{definition?.provider === "github" ? "Edit field" : "Move"}</button>{/if}
        {#if definition?.provider === "github" && groupId}{@const field = fields.find(value => value.id === groupId)}{#if field}<span class="value">{fieldValueLabel(field, item.fields.find(value => value.field_id === field.id)?.value ?? null)}</span>{/if}{/if}
      </div>
      {#if edit && issueHandleKey(edit.handle) === issueHandleKey(item.handle)}
        <form class="editor" onsubmit={event => { event.preventDefault(); void propose(); }}>
          {#if definition?.provider === "github"}
            <label>Field<select use:styledSelect bind:this={fieldControl} bind:value={editFieldId} onchange={() => chooseField(editField)}>{#each fields as field (field.id)}<option value={field.id}>{field.name}</option>{/each}</select></label>
            {#if editField?.kind.type === "single_select" || editField?.kind.type === "iteration"}
              <label>Value<select use:styledSelect bind:value={editText} disabled={clear}><option value="" disabled>Select value</option>{#each editField.kind.type === "single_select" ? editField.kind.options : editField.kind.iterations as option (option.id)}<option value={option.id}>{option.name}</option>{/each}</select></label>
            {:else if editField}<label>Value<input class="input" type={editField.kind.type === "date" ? "date" : "text"} inputmode={editField.kind.type === "number" ? "decimal" : "text"} bind:value={editText} maxlength="1024" disabled={clear} /></label>{/if}
            <label><input type="checkbox" bind:checked={clear} />Clear field</label>
          {:else}<label>Move to<select use:styledSelect bind:this={fieldControl} bind:value={targetList}><option value="" disabled>Select list</option>{#each lists.filter(value => value.id !== listId) as list (list.id)}<option value={list.id}>{list.name}</option>{/each}</select></label>{/if}
          <button class="btn sm" type="submit" disabled={busy || !writable}>Request approval</button><button class="btn sm" type="button" onclick={cancelEdit}>Cancel</button>
        </form>
      {/if}
    {/each}
  {/each}
  {#if page}<nav class="paging" aria-label="Board pages"><button class="btn sm" disabled={busy} onclick={() => void loadItems(null)}>First page</button><button class="btn sm" disabled={!page.next || busy} onclick={() => void loadItems(page?.next ?? null)}>Next page</button></nav>{/if}
  {#if page?.truncated}<p class="notice">The page limit was reached. Open upstream for more items.</p>{/if}
</section>

<style>
  .boards { padding:12px 16px; border-bottom:1px solid var(--border); max-height:55vh; overflow:auto; min-height:0; flex-shrink:0; font-size:var(--fs-sm); }
  .controls,.editor { display:flex; align-items:center; flex-wrap:wrap; gap:8px; }
  label { display:flex; align-items:center; flex-wrap:wrap; gap:6px; color:var(--muted); }
  select,input { max-width:100%; } .controls select { max-width:260px; }
  .item { display:flex; align-items:center; gap:10px; border-bottom:1px solid var(--border); padding:8px 0; }
  .issue { display:flex; gap:8px; flex:1; min-width:0; border:0; background:transparent; color:var(--text); font:inherit; text-align:left; cursor:pointer; overflow-wrap:anywhere; }
  .issue span,.value { color:var(--muted); } .value { max-width:180px; overflow-wrap:anywhere; }
  .editor { padding:10px 0; } h3 { font-size:var(--fs-sm); font-weight:600; margin:14px 0 4px; overflow-wrap:anywhere; }
  .notice { color:var(--muted); margin:8px 0; } .error { color:var(--bad); overflow-wrap:anywhere; }
  .paging { display:flex; justify-content:space-between; margin-top:12px; }
  button:focus-visible,input:focus-visible,select:focus-visible { outline:2px solid var(--accent); outline-offset:2px; }
  @media(max-width:760px) { .boards { max-height:45vh; } .item { flex-wrap:wrap; } .controls label,.editor label { min-width:0; width:100%; } .controls select { flex:1; max-width:100%; } }
</style>
