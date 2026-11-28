<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { clientCall } from "$lib/api";
  import { store } from "$lib/store.svelte";
  import { settingsScope as scope } from "$lib/settings-scope.svelte";
  import { pollWhileVisible } from "$lib/surface";
  import { failureMessage, finishedOperations, installedSkill, reconcileIntents, settleIntents, skillGroups, skillInventory, skillOperations, skillSourceLabel, uploadSkill, type Skill, type SkillAction, type SkillGroup, type SkillInstall, type SkillIntent, type SkillOperation, type SkillSource, type SkillWorkflow } from "$lib/skills";
  import Icon from "../Icon.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsGroup from "./SettingsGroup.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  import SettingsEmpty from "./SettingsEmpty.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import StatusChip from "./StatusChip.svelte";
  import InstallDialog from "./skills/InstallDialog.svelte";
  import SkillDetails from "./skills/SkillDetails.svelte";

  const machineId = $derived(scope.machineId);
  const profile = $derived(scope.settings?.omp?.default_profile ?? "default");
  const online = $derived(store.isConnected(machineId));
  /** `null` until the selected machine's inventory first arrives. */
  let items = $state.raw<Skill[] | null>(null);
  let conflicts = $state.raw<string[]>([]);
  let loadError = $state("");
  let refreshError = $state("");
  let intents = $state.raw<SkillIntent[]>([]);
  let operations = $state.raw<SkillOperation[]>([]);
  let install = $state<SkillInstall | null>(null);
  let installOpen = $state(false);
  let viewing = $state<Skill | null>(null);
  let confirming = $state<{ skill: Skill; action: "enable" | "remove"; returnFocus: HTMLElement | null } | null>(null);
  let menu = $state<{ skill: Skill; trigger: HTMLButtonElement; x: number; y: number } | null>(null);
  let menuPanel = $state<HTMLDivElement | null>(null);
  let confirmDialog = $state<HTMLDialogElement | null>(null);
  let confirmCancel = $state<HTMLButtonElement | null>(null);
  let documentVisible = $state(true);
  let needsInventory = $state(false);
  let listing = $state(false);
  let generation = 0;
  /** Counts inventory requests; an applied intent ends only with an inventory requested after it applied. */
  let listGeneration = 0;
  let viewReturnFocus: HTMLElement | null = null;

  const groups = $derived.by<SkillGroup[]>(() => {
    const grouped = skillGroups(items ?? [], intents);
    // An install in flight (or failed) shows where its skill will land.
    if (install && install.state !== "applied" && !grouped.some(group => group.source === "custom")) {
      const bundled = grouped.findIndex(group => group.source === "bundled") + 1;
      grouped.splice(bundled, 0, { source: "custom", label: "Custom", description: "Installed on this machine.", rows: [] });
    }
    return grouped;
  });
  const active = $derived(intents.some(intent => intent.state === "accepted") || install?.state === "accepted" || operations.some(operation => operation.state === "pending" || operation.state === "running"));
  const installing = $derived(install?.state === "uploading" || install?.state === "accepted");
  const unsupported = $derived(/Unknown native workflow|invalid skill (inventory|entry)/i.test(loadError));

  onMount(() => {
    const changed = () => { documentVisible = document.visibilityState !== "hidden"; };
    changed();
    document.addEventListener("visibilitychange", changed);
    return () => { document.removeEventListener("visibilitychange", changed); generation++; };
  });

  function target() {
    const machine = machineId, targetProfile = profile, token = generation;
    const current = () => token === generation && machine === machineId && targetProfile === profile;
    const workflow: SkillWorkflow = async (name, parameters = {}, confirmed = false) => {
      if (!current()) throw new Error("The selected machine changed. Choose the skill again on the new machine.");
      const response = await clientCall(machine, { command: "omp.control", profile: targetProfile, request: { action: "workflow", workflow: name, parameters, confirmed } });
      if (response.result.kind !== "workflow") throw new Error("The machine returned an unexpected skill response.");
      return response.result.data;
    };
    return { current, workflow };
  }
  /** Records an operation the machine accepted, so polling can follow it to its outcome. */
  function accepted(value: unknown): SkillOperation {
    const [operation] = skillOperations({ operations: [value] });
    if (!operation) throw new Error("The machine did not acknowledge this skill operation.");
    operations = [...operations.filter(item => item.operation_id !== operation.operation_id), operation].slice(-128);
    return operation;
  }
  /** Moves intents and the install along with the operations last read from the machine. */
  function settle() {
    const next = settleIntents(intents, operations, listGeneration);
    // A finished change needs an inventory requested after it to show (or revert to) the machine's state.
    if (next !== intents) { intents = next; needsInventory = true; }
    const current = install;
    if (current?.state !== "accepted") return;
    const operation = operations.find(item => item.operation_id === current.operationId);
    if (operation?.state === "applied") { current.state = "applied"; needsInventory = true; }
    else if (operation?.state === "failed") install = { ...current, state: "failed", error: operation.error || "The machine could not install this skill." };
  }
  function setIntent(intent: SkillIntent) {
    intents = [...intents.filter(item => item.id !== intent.id), intent];
  }

  async function refresh() {
    if (!online) return;
    // One inventory read in flight per machine; a request meanwhile reads again once it lands.
    if (listing) { needsInventory = true; return; }
    const owner = target(), token = ++listGeneration;
    listing = true; refreshError = "";
    try {
      const result = await owner.workflow("skills.list");
      const next = skillInventory(result);
      if (!owner.current() || token !== listGeneration) return;
      items = next; loadError = "";
      conflicts = result && typeof result === "object" && "conflicts" in result && Array.isArray(result.conflicts) ? result.conflicts.filter(name => typeof name === "string").slice(0, 9) : [];
      operations = skillOperations(result);
      settle();
      intents = reconcileIntents(intents, next, token);
      if (install?.state === "applied" && !install.installed) install.installed = installedSkill(install.before, next);
    } catch (cause) {
      if (!owner.current() || token !== listGeneration) return;
      if (items === null) loadError = failureMessage(cause); else refreshError = failureMessage(cause);
    } finally {
      if (owner.current() && token === listGeneration) listing = false;
    }
  }
  $effect(() => {
    machineId; profile; online;
    untrack(() => {
      generation++;
      items = null; conflicts = []; loadError = ""; refreshError = ""; intents = []; operations = []; needsInventory = false; listing = false;
      install = null; installOpen = false; viewing = null; confirming = null; menu = null;
      void refresh();
    });
  });
  $effect(() => {
    if (!needsInventory || listing || !online) return;
    untrack(() => { needsInventory = false; void refresh(); });
  });
  // Follows accepted operations while the page is visible; idle otherwise.
  $effect(() => {
    machineId; profile;
    if (!online || !documentVisible || !active) return;
    return untrack(() => {
      const owner = target();
      return pollWhileVisible(() => owner.current() && documentVisible, async current => {
        try {
          const next = skillOperations(await owner.workflow("skills.operations"));
          if (!current()) return false;
          const changed = JSON.stringify(next) !== JSON.stringify(operations);
          const finished = finishedOperations(operations, next);
          operations = next;
          settle();
          if (finished.length) needsInventory = true;
          return changed;
        } catch { return false; }
      }, 750, 5000);
    });
  });

  async function change(skill: Skill, action: SkillAction) {
    if (!online) return;
    const owner = target();
    setIntent({ id: skill.id, action, state: "sending" });
    try {
      const result = await owner.workflow(`skills.${action}`, { id: skill.id, ...(action === "enable" ? { trust: true } : {}) }, true);
      if (!owner.current()) return;
      const operation = accepted(result);
      if (intents.find(intent => intent.id === skill.id)?.action !== action) return;
      setIntent({ id: skill.id, action, state: "accepted", operationId: operation.operation_id });
      settle();
    } catch (cause) {
      if (!owner.current() || intents.find(intent => intent.id === skill.id)?.action !== action) return;
      setIntent({ id: skill.id, action, state: "failed", error: failureMessage(cause) });
      // A refusal can mean this list is stale (another client changed the skill): read it again.
      needsInventory = true;
    }
  }
  function toggle(skill: Skill, enabled: boolean, control: HTMLElement) {
    if (!skill.toggleable) return;
    // Bundled skills ship with Noli; anything else asks for trust before it can run again.
    if (enabled && skill.source !== "bundled") confirming = { skill, action: "enable", returnFocus: control };
    else void change(skill, enabled ? "enable" : "disable");
  }
  function dismiss(skill: Skill) {
    intents = intents.filter(intent => intent.id !== skill.id);
  }

  async function startInstall(source: SkillSource) {
    if (!online || installing) return;
    const owner = target();
    install = { source, state: "uploading", progress: 0, before: items ?? [] };
    try {
      const result = source.kind === "file"
        ? await uploadSkill(source.file, owner.workflow, (sent, total) => { if (owner.current() && install?.state === "uploading") install.progress = sent / total; })
        : await owner.workflow("skills.install", { ...(source.kind === "url" ? { url: source.url } : { spec: source.spec }), trust: true }, true);
      if (!owner.current() || !install) return;
      const operation = accepted(result);
      install = { ...install, state: "accepted", progress: 1, operationId: operation.operation_id };
      settle();
    } catch (cause) {
      if (owner.current() && install) install = { ...install, state: "failed", error: failureMessage(cause) };
    }
  }

  function openMenu(skill: Skill, trigger: HTMLButtonElement) {
    if (menu?.skill.id === skill.id) { menu = null; return; }
    const bounds = trigger.getBoundingClientRect();
    menu = { skill, trigger, x: bounds.right, y: bounds.bottom + 4 };
  }
  function closeMenu(focus = true) {
    const trigger = menu?.trigger;
    menu = null;
    if (focus) trigger?.focus();
  }
  $effect(() => {
    const panel = menuPanel;
    if (!panel || !menu) return;
    panel.showPopover();
    const place = () => {
      if (!menu) return;
      const bounds = panel.getBoundingClientRect();
      panel.style.left = `${Math.max(8, Math.min(menu.x - bounds.width, window.innerWidth - bounds.width - 8))}px`;
      panel.style.top = `${Math.max(8, menu.y + bounds.height > window.innerHeight - 8 ? menu.y - bounds.height - 34 : menu.y)}px`;
    };
    void tick().then(() => { place(); panel.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus(); });
    const close = () => closeMenu(false);
    window.addEventListener("resize", close);
    return () => window.removeEventListener("resize", close);
  });
  function menuKeydown(event: KeyboardEvent) {
    if (event.key === "Escape" || event.key === "Tab") { if (event.key === "Escape") event.preventDefault(); closeMenu(event.key === "Escape"); return; }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    const buttons = [...(menuPanel?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? [])];
    if (!buttons.length) return;
    event.preventDefault();
    const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : (index + (event.key === "ArrowUp" ? -1 : 1) + buttons.length) % buttons.length;
    buttons[next]?.focus();
  }
  function view(skill: Skill, returnFocus: HTMLElement | null) {
    viewReturnFocus = returnFocus;
    menu = null;
    viewing = skill;
  }
  function closeView() {
    viewing = null;
    viewReturnFocus?.focus();
    viewReturnFocus = null;
  }

  $effect(() => {
    const dialog = confirmDialog;
    if (!dialog || !confirming) return;
    untrack(() => { dialog.showModal(); confirmCancel?.focus(); });
  });
  function answer(confirmed: boolean) {
    const pending = confirming;
    if (!pending) return;
    confirmDialog?.close();
    confirming = null;
    pending.returnFocus?.focus();
    if (confirmed) void change(pending.skill, pending.action);
  }

  const pendingLabel: Record<SkillAction, string> = { enable: "Enabling", disable: "Disabling", remove: "Deleting" };
  const failedLabel: Record<SkillAction, string> = { enable: "Couldn’t enable", disable: "Couldn’t disable", remove: "Couldn’t delete" };
</script>

<svelte:window onpointerdown={event => { if (menu && event.target instanceof Node && !menuPanel?.contains(event.target) && !menu.trigger.contains(event.target)) closeMenu(false); }} />

<SettingsSection id="skills" title="Skills" variant="plain">
  {#snippet description()}Instructions agents load when a task calls for them. Changes apply to new sessions.{/snippet}
  {#snippet headerAction()}
    {#if online && items !== null}<button id="skills-install" class="btn primary sm" type="button" onclick={() => installOpen = true}><Icon name="plus" size={13} />Install skill</button>{/if}
  {/snippet}
  {#if !online}
    <SettingsGroup>
      <SettingsEmpty icon="cloud-off" title={`${scope.label} is offline`} description="Reconnect it to see and manage its skills.">
        {#snippet action()}<button class="btn sm" type="button" onclick={() => store.reconnectMachine(machineId)}>Reconnect</button>{/snippet}
      </SettingsEmpty>
    </SettingsGroup>
  {:else if items === null && loadError}
    <SettingsGroup>
      <div id="skills-unsupported">
        <SettingsEmpty icon="warn" title={unsupported ? `Update Noli on ${scope.label}` : "Couldn’t load skills"} description={unsupported ? "This machine’s Noli can’t manage skills yet. Update it in Machines, then try again." : loadError}>
          {#snippet action()}<button class="btn sm" type="button" onclick={refresh}>Try again</button>{/snippet}
        </SettingsEmpty>
      </div>
    </SettingsGroup>
  {:else if items === null}
    <SettingsGroup><SettingsLoading label="Loading skills…" /></SettingsGroup>
  {:else if !groups.length}
    <SettingsGroup>
      <SettingsEmpty icon="book-open" title="No skills yet" description="Install a SKILL.md, a skill folder or an archive to teach agents a new workflow.">
        {#snippet action()}<button class="btn primary sm" type="button" onclick={() => installOpen = true}>Install skill</button>{/snippet}
      </SettingsEmpty>
    </SettingsGroup>
  {:else if refreshError}
    <SettingsNotice tone="bad">Couldn’t refresh skills: {refreshError} <button class="btn ghost sm" type="button" onclick={refresh}>Try again</button></SettingsNotice>
  {/if}
</SettingsSection>

{#if online && items !== null && groups.length}
      {#each groups as group (group.source)}
        {@const count = group.rows.length + (group.source === "custom" && install && install.state !== "applied" ? 1 : 0)}
        <SettingsSection id={`skills-${group.source}`} title={group.label} description={group.description}>
          {#snippet headerAction()}<span class="count">{count} {count === 1 ? "skill" : "skills"}</span>{/snippet}
          {#snippet footer()}
            {#if group.source === "bundled" && conflicts.length}<SettingsNotice>Your custom {conflicts.join(", ")} {conflicts.length === 1 ? "replaces the bundled skill" : "replace the bundled skills"} with the same name.</SettingsNotice>{/if}
          {/snippet}
          {#if group.source === "custom" && install && install.state !== "applied"}
            <div class="skill" data-skill-row="(install)" aria-busy={installing}>
              <div class="skill-main">
                <div class="who">
                  <div class="title-line"><span class="name">{install.source.label}</span></div>
                  <p class="description">{install.state === "failed" ? "Not installed" : install.state === "uploading" ? `Uploading · ${Math.round(install.progress * 100)}%` : `Installing on ${scope.label}`}</p>
                </div>
                <div class="controls">{#if installing}<StatusChip tone="muted" busy label="Installing" />{/if}</div>
              </div>
              {#if install.state === "failed"}
                <SettingsNotice tone="bad">Couldn’t install: {install.error} <button class="btn ghost sm" type="button" onclick={() => installOpen = true}>Try again</button><button class="btn ghost sm" type="button" onclick={() => install = null}>Dismiss</button></SettingsNotice>
              {/if}
            </div>
          {/if}
          {#each group.rows as row (row.skill.id)}
            {@const skill = row.skill}
            {@const switchId = `skill-switch-${skill.id}`}
            <div class="skill" class:off={!row.enabled} class:removing={row.pending === "remove"} data-skill-row={skill.name} aria-busy={!!row.pending}>
              <div class="skill-main">
                <div class="who">
                  <div class="title-line">
                    {#if skill.toggleable}<label class="name" for={switchId}>{skill.name}</label>{:else}<span class="name">{skill.name}</span>{/if}
                    <span class="chip">{skillSourceLabel(skill.source)}{#if skill.version}<span class="version">{skill.version}</span>{/if}</span>
                  </div>
                  {#if skill.description}<p class="description" data-tooltip={skill.description}>{skill.description}</p>{/if}
                </div>
                <div class="controls">
                  {#if row.pending}<StatusChip tone="muted" busy label={pendingLabel[row.pending]} />{/if}
                  {#if skill.toggleable}
                    <!-- The switch shows the row's state: it moves now unless the change needs a trust confirmation first. -->
                    <span class="switch"><input id={switchId} type="checkbox" role="switch" checked={row.enabled} disabled={row.pending === "remove"} onchange={event => { const control = event.currentTarget, next = control.checked; control.checked = row.enabled; toggle(skill, next, control); }} /></span>
                  {:else}
                    <span class="switch" data-tooltip="Set by this machine’s skill settings"><input type="checkbox" role="switch" aria-label={`${skill.name} enabled`} checked={row.enabled} disabled /></span>
                  {/if}
                  <button class="btn ghost icon sm more" type="button" aria-label={`Actions for ${skill.name}`} aria-haspopup="menu" aria-expanded={menu?.skill.id === skill.id} onclick={event => openMenu(skill, event.currentTarget)}>
                    <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><circle cx="3.5" cy="8" r="1.3" /><circle cx="8" cy="8" r="1.3" /><circle cx="12.5" cy="8" r="1.3" /></svg>
                  </button>
                </div>
              </div>
              {#if row.error}
                {@const action = row.error.action}
                <SettingsNotice tone="bad">{failedLabel[action]}: {row.error.message} {#if action === "remove" ? skill.removable : skill.toggleable}<button class="btn ghost sm" type="button" onclick={() => change(skill, action)}>Retry</button>{/if}<button class="btn ghost sm" type="button" onclick={() => dismiss(skill)}>Dismiss</button></SettingsNotice>
              {/if}
            </div>
          {/each}
        </SettingsSection>
      {/each}
{/if}

{#if menu}
  {@const skill = menu.skill}
  {@const trigger = menu.trigger}
  <div bind:this={menuPanel} class="skill-menu menu-surface" popover="manual" role="menu" tabindex="-1" aria-label={`Actions for ${skill.name}`} onkeydown={menuKeydown}>
    <button class="menu-item menu-option" type="button" role="menuitem" onclick={() => view(skill, trigger)}><Icon name="book-open" size={14} />View</button>
    {#if skill.removable}
      <button class="menu-item menu-option danger" type="button" role="menuitem" onclick={() => { const pending = { skill, action: "remove" as const, returnFocus: trigger }; menu = null; confirming = pending; }}><Icon name="trash" size={14} />Delete…</button>
    {/if}
  </div>
{/if}

{#if confirming}
  {@const pending = confirming}
  <dialog bind:this={confirmDialog} class="skill-confirm" role="alertdialog" aria-labelledby="skill-confirm-heading" aria-describedby="skill-confirm-description" oncancel={event => { event.preventDefault(); answer(false); }}>
    <h2 id="skill-confirm-heading">{pending.action === "remove" ? `Delete ${pending.skill.name}?` : `Enable ${pending.skill.name}?`}</h2>
    <p id="skill-confirm-description">{pending.action === "remove" ? `Its folder and files are removed from ${scope.label}. This can’t be undone.` : `Its instructions and scripts run with your account’s permissions on ${scope.label}.`}</p>
    <div class="confirmation-actions">
      <button bind:this={confirmCancel} class="btn ghost" type="button" onclick={() => answer(false)}>Cancel</button>
      <button class="btn" class:danger={pending.action === "remove"} class:primary={pending.action === "enable"} type="button" onclick={() => answer(true)}>{pending.action === "remove" ? "Delete skill" : "Enable"}</button>
    </div>
  </dialog>
{/if}

{#if installOpen}
  <InstallDialog machineLabel={scope.label} {install} onsubmit={startInstall} onreset={() => install = null} onview={skill => { installOpen = false; install = null; view(skill, document.getElementById("skills-install")); }} onclose={() => { installOpen = false; if (install?.state === "applied") install = null; document.getElementById("skills-install")?.focus(); }} />
{/if}

{#if viewing}
  {#key `${machineId}/${profile}/${viewing.id}`}<SkillDetails skill={viewing} machineLabel={scope.label} workflow={target().workflow} onclose={closeView} />{/key}
{/if}

<style>
  /* The page header section has no body once the lists below it show. */
  :global(#skills > .settings-group:empty) { display: none; }
  .count { color: var(--muted); font-size: var(--fs-xs); font-variant-numeric: tabular-nums; }
  .skill { min-width: 0; transition: opacity 120ms ease; }
  .skill.removing { opacity: .55; }
  .skill-main { display: flex; align-items: center; gap: 16px; min-width: 0; padding: 12px 16px; }
  .skill:has(> :global(.settings-notice)) .skill-main { padding-bottom: 4px; }
  .who { display: flex; flex: 1; flex-direction: column; gap: 3px; min-width: 0; }
  .title-line { display: flex; align-items: center; gap: 8px; min-width: 0; min-height: 20px; }
  .name { min-width: 0; overflow: hidden; color: var(--text); font-size: var(--fs-md); font-weight: 500; text-overflow: ellipsis; white-space: nowrap; }
  label.name { cursor: default; }
  .off .name { color: var(--text-2); }
  .chip { flex-shrink: 0; color: var(--muted); }
  .version { margin-left: 4px; font-family: var(--mono); }
  .description { margin: 0; overflow: hidden; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; text-overflow: ellipsis; white-space: nowrap; }
  .controls { display: flex; flex-shrink: 0; align-items: center; gap: 10px; }
  .controls .switch input { cursor: pointer; }
  .controls .switch input:disabled { cursor: default; }
  .more { color: var(--muted); }
  .more svg { fill: currentColor; }
  .more[aria-expanded="true"] { background: var(--panel-hover); color: var(--text); }
  .skill-menu { position: fixed; inset: auto; margin: 0; min-width: 160px; max-width: calc(100vw - 16px); padding: 4px; }
  .menu-item { display: flex; align-items: center; gap: 8px; width: 100%; padding: 6px 8px; border: 0; background: transparent; font-size: var(--fs-sm); text-align: left; }
  .menu-item.danger { color: var(--bad); }
  .skill-confirm { width: min(440px, calc(100vw - 32px)); padding: 20px; border: 1px solid var(--border-strong); border-radius: var(--radius-lg); background: var(--panel); color: var(--text); }
  .skill-confirm::backdrop { background: rgb(0 0 0 / 58%); backdrop-filter: blur(3px); }
  .skill-confirm h2 { margin: 0 0 12px; font-size: var(--fs-md); overflow-wrap: anywhere; }
  .skill-confirm p { margin: 0 0 20px; color: var(--text-2); line-height: 1.5; overflow-wrap: anywhere; }
  .confirmation-actions { display: flex; justify-content: flex-end; gap: 8px; }
  @media (max-width: 480px) {
    .skill-main { gap: 10px; padding: 12px 12px 12px 14px; }
    .controls { gap: 6px; }
    .controls :global(.status-chip .label) { display: none; }
    /* The group heading already names the source; the name gets the room. */
    .title-line .chip { display: none; }
  }
</style>
