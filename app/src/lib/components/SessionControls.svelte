<script lang="ts">
  import { tick } from "svelte";
  import { store } from "$lib/store.svelte";
  import { gatewayFor } from "$lib/gateway.svelte";
  import { APPROVAL_DESCRIPTION, APPROVAL_LABEL, APPROVAL_MODES } from "$lib/labels";
  import { NativeSettingsController } from "$lib/native-settings.svelte";
  import { nativeApprovalMode, resolveApprovalMode } from "$lib/native-settings";
  import type { ConcreteApprovalMode } from "$lib/native-settings";
  import { compactNumber } from "@melonsmasher/noli-presentation/metrics";
  import { MODEL_SORTS, modelPreferences as prefs, type ModelSort } from "$lib/modelPreferences.svelte";
  import { fuzzyFilter } from "@melonsmasher/noli-presentation/composer";
  import { AUTO_MODEL, AUTO_EFFORT as AUTO, allowedChatEffort, canonicalEffort, chatAutoModelAvailable, chatEfforts, chatModel } from "$lib/chat-defaults";
  import { MODEL_ROLES } from "$lib/model-roles";
  import { styledSelect } from "$lib/styled-select";
  import { markFor, modelIdentity, type IconName, type ModelIdentity, type ProviderMarkName } from "@melonsmasher/noli-presentation/brand";
  import Icon from "./Icon.svelte";
  import ThinkingEffort from "./ThinkingEffort.svelte";
  import ProviderMark from "./gateway/ProviderMark.svelte";
  import { pickerIds } from "./gateway/policy-form";

  type Picker = "model" | "effort" | "approval" | "context" | "prewalk";
  type Pane = "favorites" | "roles" | `provider:${string}`;
  type Option = { value: string; label: string; detail: string; provider?: string; marks?: ProviderMarkName[]; title?: string; destination?: Pane; disabled?: boolean };
  const SORT_LABEL: Record<ModelSort, string> = { custom: "Custom model order", provider: "Sort by provider", name: "Sort by name", context: "Sort by context size" };
  const SORT_ICON: Record<ModelSort, IconName> = { custom: "list", provider: "folder", name: "sort", context: "gauge" };

  const thread = $derived(store.openSummary);
  const settings = $derived(store.composerSettings);
  const live = $derived(store.live);
  const session = $derived(live?.session ?? null);
  let openPicker = $state<Picker | null>(null);
  let pane = $state<Pane>("roles");
  let controls = $state<HTMLDivElement>();
  let searchInput = $state<HTMLInputElement>();
  let contextSelect = $state<HTMLSelectElement>();
  let prewalkSelect = $state<HTMLSelectElement>();
  const contextId = $props.id();
  /** Model search; while set it spans every model and role, whatever the pane. */
  let query = $state("");
  const searching = $derived(query.trim() !== "");
  let activeTrigger: HTMLButtonElement | null = null;
  let approvalDialog = $state<HTMLDialogElement>();
  let cancelApprovalButton = $state<HTMLButtonElement>();
  let pendingApproval = $state<{ machineId: string; threadId: string; approval: ConcreteApprovalMode } | null>(null);
  const machineId = $derived(store.composerMachineId);
  const gateway = $derived(machineId ? gatewayFor(machineId) : null);
  $effect(() => gateway?.watch());
  const omp = $derived(machineId ? store.settings[machineId]?.omp : null);
  // Historical conversations retain their native environment for correct resume.
  const threadProfile = $derived(settings?.profile ?? omp?.default_profile ?? "default");
  const approvalController = new NativeSettingsController();
  const approvalSetting = $derived(approvalController.snapshot?.settings.find(setting => setting.key === "tools.approvalMode"));
  // Prefer a runtime-reported actual mode over profile or durable thread choices.
  // Certified OMP currently omits it; do not invent the effect of project overlays.
  const reportedApproval = $derived(live?.process === "live" ? (session as typeof session & { approvalMode?: unknown })?.approvalMode : undefined);
  const currentApproval = $derived(resolveApprovalMode(settings?.approval, approvalSetting, store.settingPending("approval") ? undefined : reportedApproval));
  $effect(() => {
    if (!machineId) return;
    approvalController.machineId = machineId;
    approvalController.profile = threadProfile;
    if (store.isConnected(machineId)) void approvalController.load(machineId, threadProfile);
  });
  const catalogs = $derived(machineId ? store.servers[machineId]?.info?.model_catalogs : null);
  const catalog = $derived(catalogs?.[threadProfile] ?? null);
  const models = $derived(catalog?.models ?? []);
  const favoriteIds = $derived(new Set(catalog?.favorites ?? []));
  const panes = $derived([
    { pane: "roles" as Pane, icon: "pi" as IconName, label: "Roles", provider: null },
    { pane: "favorites" as Pane, icon: "star" as IconName, label: "Favorites", provider: null },
    ...[...new Set(models.flatMap(model => model.provider.split(", ")))].sort((a, b) => a.localeCompare(b)).map(provider => ({ pane: `provider:${provider}` as Pane, icon: null, label: `${provider} models`, provider, mark: markFor({ kind: "vendor", provider }) })),
  ]);
  $effect(() => { if (!panes.some(item => item.pane === pane)) pane = "roles"; });
  $effect(() => {
    if (machineId) return store.watchSettings(machineId);
  });
  /** Auto is a first-turn policy; role and concrete model choices remain manual. */
  const savedModel = $derived(settings?.model ?? null);
  const savedRoleDefinition = $derived(MODEL_ROLES.find(role => `@${role.name}` === (savedModel ?? "@default")) ?? null);
  const savedRole = $derived(savedRoleDefinition ? catalog?.roles.find(role => role.name === savedRoleDefinition.name) ?? null : null);
  const selectingAutoModel = $derived(savedModel === AUTO_MODEL);
  const autoPrewalkDisabled = $derived(selectingAutoModel || thread?.presentation?.auto_model != null);
  const autoModelEnabled = $derived(catalog?.auto_model_enabled ?? true);
  const canAutoModel = $derived(autoModelEnabled && (store.pendingChat ? !store.pendingChat.threadId : chatAutoModelAvailable(thread)));
  const catalogReady = $derived(catalog?.fetched_ms != null);
  // Native fallback remains authoritative outside temporary Prewalk planning.
  // During planning the composer owns implementation selection and effort.
  const liveModel = $derived(live?.process === "live" ? session?.model ?? null : null);
  const prewalkImplementationId = $derived(live?.process === "live" ? live.statuses?.find(status => status.key === "noli.prewalk-implementation")?.text ?? null : null);
  const configuredModelId = $derived(selectingAutoModel ? thread?.presentation?.auto_model?.model ?? null : savedModel?.startsWith("@") ? (savedRole?.model ?? null) : (savedModel ?? prewalkImplementationId ?? chatModel(catalog, null)?.id ?? null));
  const currentModelId = $derived(store.settingPending("model") || prewalkImplementationId ? configuredModelId : liveModel?.id ?? configuredModelId);
  const showingSavedRole = $derived(!!savedModel?.startsWith("@") && !!savedRoleDefinition && (store.settingPending("model") || !!prewalkImplementationId || !liveModel || liveModel.id === configuredModelId));
  const currentModel = $derived(currentModelId ? chatModel(catalog, currentModelId) : null);
  // Auto resolves before the next catalog publication; retain its concrete model's identity then.
  const currentIdentity = $derived(selectingAutoModel && !thread?.presentation?.auto_model ? null
    : currentModel ? identity(currentModel)
    : currentModelId ? identity({ id: currentModelId, name: liveModel?.name }) : null);
  const contextModel = $derived((liveModel?.id ?? currentModelId) ? chatModel(catalog, liveModel?.id ?? currentModelId) : null);
  const contextPricing = $derived(contextModel?.context_pricing ?? null);
  const autoCompactionChoice = $derived(settings?.auto_compaction ?? null);
  const effectiveAutoCompaction = $derived(autoCompactionChoice ?? gateway?.policy?.policy.auto_compaction ?? true);
  const autoCompactionLabel = $derived(effectiveAutoCompaction ? "On" : "Off");
  const extendedContextChoice = $derived(settings?.extended_context ?? null);
  const effectiveExtendedContext = $derived(extendedContextChoice ?? gateway?.policy?.policy.extended_context ?? false);
  const extendedContextLabel = $derived(effectiveExtendedContext ? "On" : "Off");
  const contextModelLabel = $derived(contextModel?.name ?? liveModel?.name ?? currentModelId ?? "No model selected");
  const prewalkDefaults = $derived(catalog?.prewalk ?? { enabled: false, target: "@smol" });
  const savingPrewalk = $derived(store.settingPending("prewalk"));
  const prewalkChoice = $derived(settings?.prewalk ?? null);
  const prewalkEnabledChoice = $derived(prewalkChoice?.enabled ?? null);
  const prewalkTargetChoice = $derived(prewalkChoice?.target ?? null);
  const prewalkEnabled = $derived(!autoPrewalkDisabled && (prewalkEnabledChoice ?? prewalkDefaults.enabled));
  const prewalkTarget = $derived(prewalkTargetChoice ?? prewalkDefaults.target);
  const prewalkChoiceLabel = $derived(prewalkEnabled ? "On" : "Off");
  const prewalkRoleOptions = $derived(MODEL_ROLES.map(definition => {
    const role = catalog?.roles.find(role => role.name === definition.name);
    const model = models.find(model => model.id === role?.model);
    return {
      value: `@${definition.name}`,
      label: `${definition.label} · @${definition.name}${model ? ` · ${model.name}` : ""}`,
      available: catalogReady && !!model,
    };
  }));
  const prewalkModels = $derived(prefs.sorted(threadProfile, models));
  const prewalkTargetModel = $derived.by(() => {
    const ids = pickerIds(prewalkTarget, models);
    return models.find(model => ids.includes(model.id)) ?? null;
  });
  const prewalkDefaultTargetModel = $derived.by(() => {
    const ids = pickerIds(prewalkDefaults.target, models);
    return models.find(model => ids.includes(model.id)) ?? null;
  });
  const prewalkTargetAvailable = $derived(prewalkTarget.startsWith("@") ? prewalkRoleOptions.some(role => role.value === prewalkTarget && role.available) : prewalkTargetModel !== null);
  const prewalkDefaultTargetAvailable = $derived(prewalkDefaults.target.startsWith("@") ? prewalkRoleOptions.some(role => role.value === prewalkDefaults.target && role.available) : prewalkDefaultTargetModel !== null);
  const prewalkTargetListed = $derived(prewalkTargetChoice !== null && (prewalkTargetChoice.startsWith("@") ? prewalkRoleOptions.some(role => role.value === prewalkTargetChoice) : prewalkModels.some(model => model.id === prewalkTargetChoice)));
  const prewalkTargetLabel = $derived(prewalkTarget.startsWith("@") ? prewalkRoleOptions.find(role => role.value === prewalkTarget)?.label ?? prewalkTarget : prewalkTargetModel?.name ?? prewalkTarget);
  const prewalkDefaultTargetLabel = $derived(prewalkDefaults.target.startsWith("@") ? prewalkRoleOptions.find(role => role.value === prewalkDefaults.target)?.label ?? prewalkDefaults.target : prewalkDefaultTargetModel?.name ?? prewalkDefaults.target);
  const thinkingLevels = $derived(chatEfforts(selectingAutoModel ? null : currentModel));
  const resolvedThinking = $derived(live?.process === "live" ? session?.thinking ?? null : null);
  // Null legacy preferences use the global default, never legacy per-model effort.
  const configuredThinking = $derived(settings?.thinking ?? catalog?.default_effort ?? AUTO);
  const currentThinking = $derived(selectingAutoModel ? AUTO : catalog ? allowedChatEffort(currentModel, configuredThinking) : canonicalEffort(configuredThinking));
  // Keep Auto's live per-request indicator without offering it as a saved concrete level.
  const selectedThinkingIcon = $derived(selectingAutoModel ? AUTO : currentThinking === AUTO ? prewalkImplementationId ? AUTO : resolvedThinking ?? AUTO : currentThinking);
  // An offline machine accepts no settings change; its pickers show the last known values.
  const offline = $derived(!!machineId && !store.isConnected(machineId));
  const canManualModel = $derived(live?.process !== "live" || store.can("model_switch"));
  const canModel = $derived(
    !offline && (!!store.pendingChat || (!!store.open && !store.open.view && thread?.state !== "archived")) &&
    !store.pendingChat?.sending && !store.pendingChat?.switching && (canAutoModel || canManualModel),
  );
  const canThinking = $derived(
    !selectingAutoModel && !offline && (!!store.pendingChat || (!!store.open && !store.open.view && thread?.state !== "archived")) &&
    !store.pendingChat?.sending && !store.pendingChat?.switching && (live?.process !== "live" || store.can("thinking_levels")),
  );
  const canContext = $derived(
    !offline && !!settings && (!!store.pendingChat || (!!store.open && !store.open.view && thread?.state !== "archived")) &&
    !store.pendingChat?.sending && !store.pendingChat?.switching,
  );
  const workActive = $derived(
    live?.process === "live" && (
      thread?.activity === "starting" || thread?.activity === "running" || thread?.activity === "waiting" || thread?.activity === "settling" || thread?.activity === "needs_input" ||
      session?.activity === "starting" || session?.activity === "running" || session?.activity === "compacting" || session?.activity === "retrying" ||
      live.running_tools.length > 0 ||
      [...live.subagents, ...(live.agent_controls?.agents ?? [])].some((agent) => agent.streaming || agent.state === "running" || agent.status === "running" || agent.status === "pending")
    ),
  );


  $effect(() => {
    if (!pendingApproval) return;
    if (store.open?.machineId !== pendingApproval.machineId || store.open.id !== pendingApproval.threadId || store.openReadOnly || store.open.view) {
      dismissApproval(false);
    } else if (approvalDialog && !approvalDialog.open) {
      approvalDialog.showModal();
      cancelApprovalButton?.focus();
    }
  });

  /**
   * A model's mark and short label, with one mark per serving family when they differ.
   * The full name stays for tooltips, accessible labels and search.
   */
  function identity(model: { id: string; name?: string | null; provider?: string }): ModelIdentity & { marks: ProviderMarkName[] } {
    const identities = (model.provider ? model.provider.split(", ") : [""]).map(provider => modelIdentity({ id: model.id, name: model.name, provider }));
    const marks = [...new Set(identities.flatMap(entry => entry.mark ? [entry.mark] : []))];
    return { ...(identities.find(entry => entry.mark) ?? identities[0]!), marks };
  }

  /** Visible model rows in the chosen sort, with display name matched first. */
  const modelRows = $derived(prefs.visible(threadProfile, models).map((model): { option: Option; fields: string[] } => {
    const shown = identity(model);
    return {
      option: {
        value: model.id,
        label: shown.short,
        title: shown.full,
        detail: `${model.provider}${model.context_window ? ` · ${compactNumber(model.context_window)} context` : ""}${model.reasoning ? " · reasoning" : ""}`,
        provider: model.provider,
        marks: shown.marks,
        destination: favoriteIds.has(model.id) ? "favorites" : `provider:${model.provider.split(", ")[0]}`,
        disabled: !canManualModel,
      },
      fields: [model.name, model.id, model.provider],
    };
  }));
  const roleRows = $derived(MODEL_ROLES.map((definition): { option: Option; fields: string[] } => {
    const role = catalog?.roles.find(role => role.name === definition.name);
    const model = models.find(model => model.id === role?.model);
    const shown = model ? identity(model) : null;
    return {
      option: {
        value: `@${definition.name}`,
        label: definition.label,
        title: shown ? `${definition.label} · ${shown.full}` : undefined,
        detail: `@${definition.name} · ${catalogReady && shown ? `${shown.short}${role?.thinking ? ` · ${humanize(canonicalEffort(role.thinking))}` : ""}` : catalogReady ? "Unavailable on this machine" : "Waiting for effective catalog"}`,
        provider: model?.provider,
        marks: shown?.marks,
        destination: "roles",
        disabled: !canManualModel || !catalogReady || !model,
      },
      fields: [definition.label, `@${definition.name}`, definition.description, role?.model ?? "", model?.name ?? ""],
    };
  }));
  const autoModelRows = $derived(canAutoModel ? [{
    option: {
      value: AUTO_MODEL,
      label: "Auto Inference",
      detail: "One-time model + effort choice · this machine’s frontier",
    } satisfies Option,
    fields: ["Auto Inference", "Judge", "cost", "intelligence"],
  }] : []);

  const modelOptions = $derived.by((): Option[] => {
    if (selectingAutoModel) return autoModelRows.map(row => row.option);
    // Each model has one search instance: Favorites wins over provider panes.
    if (searching) return fuzzyFilter([...modelRows, ...roleRows], query, (row) => row.fields).map((row) => row.option);
    if (pane === "roles") return roleRows.map((row) => row.option);
    const rows = pane === "favorites" ? modelRows.filter((row) => favoriteIds.has(row.option.value)) : modelRows.filter(row => row.option.provider?.split(", ").includes(pane.slice("provider:".length)));
    return rows.map(row => row.option);
  });

  /** The model trigger: the short label beside the mark, the full name in its tooltip and accessible label. */
  const modelTrigger = $derived.by(() => {
    const full = currentIdentity?.full;
    const named = selectingAutoModel ? autoModelEnabled ? "Auto Inference" : "Auto Inference · disabled" : showingSavedRole ? savedRoleDefinition!.label : null;
    if (named) return { display: named, full: full ? `${named} · ${full}` : named };
    return currentIdentity ? { display: currentIdentity.short, full: currentIdentity.full } : { display: "Select model", full: "Select model" };
  });

  const pickers = $derived([
    {
      kind: "model" as const,
      label: "Model",
      // Keep the implementation role selected during temporary planning.
      value: selectingAutoModel ? AUTO_MODEL : showingSavedRole && (pane === "roles" || searching) ? savedModel : currentModelId ?? "",
      display: modelTrigger.display,
      tooltip: modelTrigger.full,
      accessibleLabel: `Model: ${modelTrigger.full}`,
      disabled: !canModel,
      options: modelOptions,
    },
    {
      kind: "effort" as const,
      label: "Effort level",
      value: currentThinking,
      display: selectingAutoModel ? "With model" : humanize(currentThinking),
      tooltip: "Effort",
      disabled: !canThinking,
      options: thinkingLevels.map((level): Option => ({ value: level, label: humanize(level), detail: level === AUTO ? selectingAutoModel ? "Chosen with the model once on first send" : "OMP picks per request" : "" })),
    },
    {
      kind: "approval" as const,
      label: "Approval mode",
      value: currentApproval,
      display: currentApproval ? APPROVAL_LABEL[currentApproval] : approvalController.loading ? "Loading approval…" : "Approval unavailable",
      tooltip: "Approval mode",
      disabled: offline || !!store.pendingChat?.sending || !!store.pendingChat?.switching,
      options: APPROVAL_MODES.map((mode): Option => ({ value: mode, label: APPROVAL_LABEL[mode], detail: APPROVAL_DESCRIPTION[mode] })),
    },
  ]);

  function humanize(value: string) {
    const label = value.replace(/[_-]/g, " ");
    return label.charAt(0).toUpperCase() + label.slice(1);
  }

  function withinControls(target: Node): boolean {
    if (controls?.contains(target)) return true;
    // Every styledSelect in the popover mounts its listbox in the top layer.
    return Array.from(controls?.querySelectorAll<HTMLSelectElement>("select") ?? []).some(select => {
      const menuId = select.nextElementSibling?.getAttribute("aria-controls");
      return !!menuId && !!document.getElementById(menuId)?.contains(target);
    });
  }

  function closePicker(restoreFocus = true) {
    openPicker = null;
    query = "";
    if (restoreFocus) activeTrigger?.focus();
  }

  async function focusOption(edge?: "first" | "last") {
    await tick();
    if (openPicker === "context") { contextSelect?.focus(); return; }
    if (openPicker === "prewalk") { prewalkSelect?.focus(); return; }
    const menu = controls?.querySelector<HTMLElement>("[role=listbox]");
    if (!menu) return;
    const options = Array.from(menu.querySelectorAll<HTMLButtonElement>("[role=option]:not(:disabled)"));
    const option = edge === "last" ? options.at(-1) : edge === "first" ? options[0] : options.find((item) => item.getAttribute("aria-selected") === "true") ?? options[0];
    (option ?? menu).focus();
  }

  function openMenu(kind: Picker, trigger: HTMLButtonElement, edge?: "first" | "last") {
    activeTrigger = trigger;
    query = "";
    if (kind === "model") pane = "roles";
    openPicker = kind;
    // Opening by click lands in the model search, ready to type; arrow keys land on the list.
    if (kind === "model" && !edge && !selectingAutoModel) void tick().then(() => searchInput?.focus());
    else void focusOption(edge);
  }

  function selectPane(next: Pane) {
    pane = next;
    query = "";
    void focusOption("first");
  }

  function searchKeydown(event: KeyboardEvent) {
    const options = controls?.querySelectorAll<HTMLButtonElement>("[role=option]:not(:disabled)") ?? [];
    if (event.key === "Enter") {
      event.preventDefault();
      const first = modelOptions.find(option => !option.disabled)?.value;
      if (first !== undefined) choose("model", first);
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      event.stopPropagation();
      (event.key === "ArrowDown" ? options[0] : options[options.length - 1])?.focus();
    } else if (event.key !== "Escape") {
      // Text editing keys (←/→, Home/End, F) belong to the field, not the list.
      event.stopPropagation();
    }
  }

  function triggerKeydown(event: KeyboardEvent, kind: Picker) {
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    openMenu(kind, event.currentTarget as HTMLButtonElement, event.key === "ArrowUp" || event.key === "End" ? "last" : "first");
  }

  function menuKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      // First Escape clears a model search (from the field or the results); the next closes.
      if (openPicker === "model" && query) {
        query = "";
        searchInput?.focus();
      } else {
        closePicker();
      }
      return;
    }
    if (event.target instanceof HTMLSelectElement) return;
    const plain = !event.metaKey && !event.ctrlKey && !event.altKey;
    // Typing anywhere in the model list continues the search.
    if (openPicker === "model" && searchInput && plain && (event.key === "Backspace" || (event.key.length === 1 && event.key !== " "))) {
      event.preventDefault();
      query = event.key === "Backspace" ? query.slice(0, -1) : query + event.key;
      searchInput.focus();
      return;
    }
    // Left/Right switch model panes.
    if (openPicker === "model" && !selectingAutoModel && (event.key === "ArrowLeft" || event.key === "ArrowRight")) {
      event.preventDefault();
      const i = panes.findIndex((p) => p.pane === pane);
      const next = panes[(i + (event.key === "ArrowRight" ? 1 : panes.length - 1)) % panes.length];
      if (next) selectPane(next.pane);
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const menu = event.currentTarget as HTMLElement;
    const options = Array.from(menu.querySelectorAll<HTMLButtonElement>("[role=option]:not(:disabled)"));
    if (!options.length) return;
    const current = options.indexOf(document.activeElement as HTMLButtonElement);
    // Up from the first model returns to the search field.
    if (openPicker === "model" && event.key === "ArrowUp" && current === 0 && searchInput) {
      searchInput.focus();
      return;
    }
    const next = event.key === "Home" ? 0 : event.key === "End" ? options.length - 1 : event.key === "ArrowDown" ? (current + 1) % options.length : (current < 0 ? options.length - 1 : (current - 1 + options.length) % options.length);
    options[next]?.focus();
  }

  async function toggleAutoModel(enabled: boolean) {
    if (!canModel || (enabled ? !canAutoModel : !canManualModel)) return;
    query = "";
    pane = "roles";
    await store.setModel(enabled ? AUTO_MODEL : "@default");
  }

  function choose(kind: Picker, value: string) {
    if (kind === "model" && (!canModel || (value === AUTO_MODEL ? !canAutoModel : !canManualModel) || modelOptions.find(option => option.value === value)?.disabled)) return;
    if (kind === "approval" && !APPROVAL_MODES.includes(value as ConcreteApprovalMode)) return;
    const destination = kind === "model" && searching ? modelOptions.find(option => option.value === value)?.destination : null;
    if (destination) selectPane(destination);
    else closePicker();
    if (kind === "model") {
      if (value !== savedModel) void store.setModel(value);
    } else if (kind === "effort") {
      void store.setThinking(value);
    } else if (kind === "approval" && settings && value !== settings.approval) {
      if (workActive && store.open) {
        pendingApproval = { machineId: store.open.machineId, threadId: store.open.id, approval: value as ConcreteApprovalMode };
      } else {
        void store.setApproval(value as ConcreteApprovalMode);
      }
    }
  }

  function dismissApproval(restoreFocus = true) {
    approvalDialog?.close();
    pendingApproval = null;
    if (restoreFocus) activeTrigger?.focus();
  }

  function confirmApproval() {
    const pending = pendingApproval;
    dismissApproval();
    if (pending && store.open?.machineId === pending.machineId && store.open.id === pending.threadId && !store.openReadOnly && !store.open.view && thread?.settings.approval !== pending.approval) {
      void store.setApproval(pending.approval);
    }
  }

  async function changePrewalk(field: "enabled" | "target", value: boolean | string | null) {
    if (!canContext) return;
    const next = {
      enabled: field === "enabled" ? value as boolean | null : prewalkEnabledChoice,
      target: field === "target" ? value as string | null : prewalkTargetChoice,
    };
    const selected = next.enabled === null && next.target === null ? null : next;
    await store.setPrewalk(selected);
  }
</script>

<svelte:window
  onkeydown={(event) => {
    if (event.key === "Escape" && openPicker && !event.defaultPrevented) {
      event.preventDefault();
      closePicker();
    }
  }}
  onpointerdown={(event) => {
    if (openPicker && event.target instanceof Node && !withinControls(event.target)) closePicker(false);
  }}
/>

{#if store.pendingChat || (thread && live && !store.openReadOnly)}
  <div
    class="session-controls"
    bind:this={controls}
    role="group"
    aria-label="Session settings"
    onfocusout={(event) => {
      if (openPicker && event.relatedTarget instanceof Node && !withinControls(event.relatedTarget)) closePicker(false);
    }}
  >
    {#if !store.openReadOnly}
    {#each pickers as picker (picker.kind)}
      <div class="control" class:model={picker.kind === "model"}>
        <button
          class="control-trigger"
          type="button"
          disabled={picker.disabled}
          aria-label={picker.accessibleLabel ?? `${picker.label}: ${picker.display}`}
          aria-haspopup="listbox"
          aria-expanded={openPicker === picker.kind}
          aria-busy={store.settingPending(picker.kind === "effort" ? "thinking" : picker.kind)}
          data-tooltip={openPicker === picker.kind ? undefined : picker.tooltip}
          onclick={(event) => {
            if (openPicker === picker.kind) closePicker();
            else openMenu(picker.kind, event.currentTarget);
          }}
          onkeydown={(event) => triggerKeydown(event, picker.kind)}
        >
          {#if picker.kind === "model"}
            {#if selectingAutoModel && !currentIdentity?.marks.length}<Icon name="brain" size={16} />{:else}{#each currentIdentity?.marks ?? [] as mark (mark)}<ProviderMark provider={mark} size={18} />{/each}{/if}
          {:else if picker.kind === "effort"}
            <ThinkingEffort level={selectedThinkingIcon} compact />
          {/if}
          {#if picker.kind === "approval"}
            <svg class="control-icon" viewBox="0 0 16 16" aria-hidden="true"><path d="M8 1.5 13 3.5v4c0 3-2.4 5.2-5 7-2.6-1.8-5-4-5-7v-4z" /><path d="m5.5 8 1.7 1.7 3.3-3.4" /></svg>
          {/if}
          <span class="trigger-text">{picker.display}</span>
          <svg class="chevron" viewBox="0 0 16 16" aria-hidden="true"><path d="m4.5 6 3.5 3.5L11.5 6" /></svg>
        </button>
        {#if openPicker === picker.kind}
          <div class="popover control-menu menu-surface" class:model-menu={picker.kind === "model"} role="listbox" aria-label={picker.label} aria-describedby={picker.kind === "model" && canAutoModel ? `${contextId}-auto-model-note` : undefined} tabindex="-1" onkeydown={menuKeydown}>
            {#if picker.kind === "model" && (canAutoModel || selectingAutoModel)}
              <label class="auto-model-toggle"><span>Auto Inference</span><input type="checkbox" role="switch" aria-label="Auto Inference for this thread" checked={selectingAutoModel} disabled={!canModel || (selectingAutoModel ? !canManualModel : !canAutoModel)} onchange={event => void toggleAutoModel(event.currentTarget.checked)} /></label>
            {/if}
            {#if picker.kind === "model" && !selectingAutoModel}
              <div class="menu-head">
                <label class="search">
                  <Icon name="search" size={13} />
                  <input
                    bind:this={searchInput}
                    bind:value={query}
                    type="text"
                    placeholder="Search models"
                    aria-label="Search models"
                    spellcheck="false"
                    autocomplete="off"
                    onkeydown={searchKeydown}
                  />
                  {#if query}
                    <button type="button" class="icon-btn clear" aria-label="Clear search" data-tooltip="Clear search" onclick={() => { query = ""; searchInput?.focus(); }}>
                      <Icon name="x" size={12} />
                    </button>
                  {/if}
                </label>
                <div class="menu-tools" role="toolbar" aria-label="Model list">
                  <div class="head-group">
                    {#each panes as p (p.pane)}
                      <button type="button" class="icon-btn" class:active={!searching && pane === p.pane} aria-pressed={!searching && pane === p.pane} aria-label={p.label} data-tooltip={p.label} onclick={() => selectPane(p.pane)}>
                        {#if p.provider}<ProviderMark provider={p.mark ?? undefined} size={18} />{:else if p.icon}<Icon name={p.icon} size={14} />{/if}
                      </button>
                    {/each}
                  </div>
                  <div class="head-group">
                    {#if catalog?.refreshing}<span class="spinner sm" role="status" aria-label="Refreshing models"></span>{/if}
                    {#if pane !== "roles" && !searching}
                      {#each MODEL_SORTS as sort (sort)}
                        <button type="button" class="icon-btn" class:active={prefs.sort === sort} aria-pressed={prefs.sort === sort} aria-label={SORT_LABEL[sort]} data-tooltip={SORT_LABEL[sort]} onclick={() => prefs.setSort(sort)}>
                          <Icon name={SORT_ICON[sort]} size={14} />
                        </button>
                      {/each}
                    {/if}
                  </div>
                </div>
              </div>
            {/if}
            {#if picker.kind === "model" && canAutoModel}
              <p id={`${contextId}-auto-model-note`} class="auto-model-note">{selectingAutoModel ? "Model and effort are selected on first send." : "Use the default role or choose a model for this thread."}</p>
            {/if}
            {#if picker.options.length > 0}
              {#each picker.options as option, i (option.value)}
                <div class="menu-row">
                  <button type="button" role="option" class="menu-item menu-option" class:top-hit={searching && picker.kind === "model" && i === 0} tabindex="-1" data-value={option.value} aria-selected={option.value === picker.value} disabled={option.disabled} onclick={() => choose(picker.kind, option.value)}>
                    {#if picker.kind === "effort"}<ThinkingEffort level={option.value === AUTO && currentThinking === AUTO ? selectedThinkingIcon : option.value} compact />{/if}
                    {#if picker.kind === "model"}<span class="model-providers">{#if option.value === AUTO_MODEL}<Icon name="brain" size={18} />{:else}{#each option.marks ?? [] as mark (mark)}<ProviderMark provider={mark} size={22} />{/each}{/if}</span>{/if}
                    <!-- Short labels sit beside their mark; the full name is the tooltip and what assistive tech reads. -->
                    <span class="option-text" data-tooltip={option.title}><span class="mi-name">{#if option.title && option.title !== option.label}<span aria-hidden="true">{option.label}</span><span class="visually-hidden">{option.title}</span>{:else}{option.label}{/if}</span>{#if option.detail}<span class="mi-sub">{option.detail}</span>{/if}</span>
                    <span class="selected-mark" aria-hidden="true">{option.value === picker.value ? "✓" : ""}</span>
                  </button>
                </div>
              {/each}
            {/if}
            {#if picker.kind === "approval" && currentApproval === null}
              <div class="menu-note muted" role="status">{approvalController.loading ? "Loading the configured approval default…" : approvalController.error ? `Could not read the configured default: ${approvalController.error}` : "Configured approval default unavailable."} Your native approval policy is unchanged until you choose a mode.</div>
            {/if}
            {#if picker.kind === "model"}
              {#if catalog?.error}
                <div class="menu-note muted" role="status">{catalog.error}</div>
              {:else if !catalog?.fetched_ms}
                <div class="menu-note" role="status"><span class="spinner sm"></span> Listing models…</div>
              {/if}
              {#if searching && picker.options.length === 0}
                <div class="menu-note muted" role="status"><Icon name="search" size={13} /> No models match “{query.trim()}”.</div>
              {:else if !searching && (pane === "favorites" ? modelRows.filter(row => favoriteIds.has(row.option.value)).length === 0 : pane !== "roles" && !modelRows.some(row => row.option.provider?.split(", ").includes(pane.slice("provider:".length)))) && catalog?.fetched_ms}
                <div class="menu-note muted">{pane === "favorites" ? "Choose favorites in Settings → Providers → Models." : "No visible models from this provider."}</div>
              {/if}
            {:else if picker.options.length === 0}
              <div class="menu-note muted">No effort levels reported.</div>
            {/if}
          </div>
        {/if}
      </div>
    {/each}
    <div class="control context-control">
      <button class="control-trigger" type="button" disabled={!canContext} aria-label={`Context: auto-compaction ${autoCompactionLabel}, extended context ${extendedContextLabel}`} aria-haspopup="dialog" aria-expanded={openPicker === "context"} aria-controls={`${contextId}-menu`} data-tooltip="Context" onclick={event => {
        if (openPicker === "context") closePicker();
        else openMenu("context", event.currentTarget);
      }} onkeydown={event => triggerKeydown(event, "context")}>
        <Icon name="wand" size={14} /><span class="trigger-text">{autoCompactionLabel}</span>
        {#if effectiveExtendedContext}<Icon name="expand" size={14} />{/if}
        <svg class="chevron" viewBox="0 0 16 16" aria-hidden="true"><path d="m4.5 6 3.5 3.5L11.5 6" /></svg>
      </button>
      {#if openPicker === "context"}
        <div id={`${contextId}-menu`} class="popover context-menu menu-surface" role="dialog" aria-label="Context" tabindex="-1">
          <div class="context-model"><strong>{contextModelLabel}</strong><small>{liveModel ? "Live model" : "Selected model"}</small></div>
          <label class="context-setting">Auto-compaction
            <select bind:this={contextSelect} use:styledSelect class="select" aria-label="Thread auto-compaction" aria-busy={store.settingPending("auto_compaction")} value={effectiveAutoCompaction ? "on" : "off"} disabled={!canContext} onchange={event => {
              void store.setAutoCompaction(event.currentTarget.value === "on");
            }}>
              <option value="on">On</option><option value="off">Off</option>
            </select>
          </label>
          <label class="context-setting">Extended context
            <select use:styledSelect class="select" aria-label="Thread extended context" aria-busy={store.settingPending("extended_context")} value={effectiveExtendedContext ? "on" : "off"} disabled={!canContext} onchange={event => {
              void store.setExtendedContext(event.currentTarget.value === "on");
            }}>
              <option value="on">On</option><option value="off">Off</option>
            </select>
          </label>
          {#if contextPricing?.above_tokens != null}<p class="context-note">Standard pricing up to {compactNumber(contextPricing.above_tokens).toUpperCase()} tokens</p>{/if}
        </div>
      {/if}
    </div>
    <div class="control prewalk-control">
      <button class="control-trigger" type="button" disabled={!canContext || autoPrewalkDisabled} aria-label={`Prewalk settings: ${prewalkChoiceLabel}`} aria-haspopup="dialog" aria-expanded={openPicker === "prewalk"} aria-controls={`${contextId}-prewalk-menu`} data-tooltip="Prewalk" onclick={event => {
        if (openPicker === "prewalk") closePicker();
        else openMenu("prewalk", event.currentTarget);
      }} onkeydown={event => triggerKeydown(event, "prewalk")}>
        <Icon name="walk" size={14} /><span class="trigger-text">{prewalkChoiceLabel}</span>
        <svg class="chevron" viewBox="0 0 16 16" aria-hidden="true"><path d="m4.5 6 3.5 3.5L11.5 6" /></svg>
      </button>
      {#if openPicker === "prewalk" && !autoPrewalkDisabled}
        <div id={`${contextId}-prewalk-menu`} class="popover context-menu menu-surface" role="dialog" aria-label="Prewalk settings" tabindex="-1">
          <section class="context-prewalk" aria-label="Thread Prewalk" data-testid="thread-prewalk">
            <div class="context-model"><strong>Prewalk</strong></div>
            <label class="context-setting">Prewalk
              <select bind:this={prewalkSelect} use:styledSelect class="select" aria-label="Thread Prewalk" aria-busy={savingPrewalk} value={prewalkEnabled ? "on" : "off"} disabled={!canContext} onchange={event => void changePrewalk("enabled", event.currentTarget.value === "on")}>
                <option value="on">On</option><option value="off">Off</option>
              </select>
            </label>
            <label class="context-setting prewalk-target">Planning model
              <select use:styledSelect class="select" aria-label="Thread Prewalk Planning model" aria-busy={savingPrewalk} value={prewalkTargetChoice ?? "inherit"} disabled={!canContext} onchange={event => void changePrewalk("target", event.currentTarget.value === "inherit" ? null : event.currentTarget.value)}>
                <option value="inherit">Inherit · {prewalkDefaultTargetLabel}{prewalkDefaultTargetAvailable ? "" : " · unavailable"}</option>
                {#if prewalkTargetChoice !== null && !prewalkTargetListed}<option value={prewalkTargetChoice} disabled>{prewalkTargetLabel}{prewalkTargetAvailable ? " · saved selection" : " · unavailable"}</option>{/if}
                <optgroup label="Roles">{#each prewalkRoleOptions as role (role.value)}<option value={role.value} disabled={!role.available}>{role.label}{role.available ? "" : " · unavailable"}</option>{/each}</optgroup>
                <optgroup label="Models">{#each prewalkModels as model (model.id)}<option value={model.id}>{model.name} · {model.id}</option>{/each}</optgroup>
              </select>
            </label>
          </section>
        </div>
      {/if}
    </div>
    {/if}
  </div>
{/if}

{#if pendingApproval}
  <dialog bind:this={approvalDialog} class="approval-confirmation" role="alertdialog" aria-labelledby="approval-confirmation-heading" aria-describedby="approval-confirmation-description"
    onkeydown={(event) => {
      if (event.key !== "Tab") return;
      const buttons = approvalDialog?.querySelectorAll<HTMLButtonElement>("button");
      const first = buttons?.[0];
      const last = buttons?.[buttons.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last?.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first?.focus();
      }
    }}
    oncancel={(event) => { event.preventDefault(); dismissApproval(); }}>
    <h2 id="approval-confirmation-heading">Change approval mode?</h2>
    <p id="approval-confirmation-description">Switching to {APPROVAL_LABEL[pendingApproval.approval]} restarts the session and interrupts current work. The agent then continues automatically.</p>
    <div class="confirmation-actions">
      <button bind:this={cancelApprovalButton} class="btn ghost" type="button" onclick={() => dismissApproval()}>Cancel</button>
      <button class="btn primary" type="button" onclick={confirmApproval}>Change approval mode</button>
    </div>
  </dialog>
{/if}

<style>
  .approval-confirmation {
    width: min(440px, calc(100vw - 32px));
    padding: 20px;
    border: 1px solid var(--border-strong);
    border-radius: 14px;
    background: var(--panel);
    color: var(--text);
    box-shadow: var(--shadow);
  }
  .approval-confirmation::backdrop { background: rgb(0 0 0 / 58%); backdrop-filter: blur(3px); }
  .approval-confirmation h2 { margin: 0 0 12px; font-size: var(--fs-md); }
  .approval-confirmation p { margin: 0 0 20px; color: var(--text-2); line-height: 1.5; }
  .confirmation-actions { display: flex; justify-content: flex-end; gap: 8px; }
  .session-controls {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px;
    min-width: 0;
    position: relative;
  }
  .control {
    position: relative;
    min-width: 0;
    max-width: 100%;
  }
  .model {
    position: static;
  }
  .control-trigger {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    max-width: 100%;
    padding: 0 9px;
    border: 1px solid transparent;
    border-radius: 999px;
    background: transparent;
    color: var(--text-2);
    font-family: var(--font);
    font-size: var(--fs-sm);
    white-space: nowrap;
    transition: background 120ms ease, border-color 120ms ease;
  }
  .model .control-trigger {
    max-width: 240px;
  }
  .control-trigger:hover:not(:disabled),
  .control-trigger[aria-expanded="true"] {
    background: var(--panel-hover);
    border-color: var(--border);
    color: var(--text);
  }
  .control-trigger:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .trigger-text {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .control-icon,
  .chevron {
    width: 14px;
    height: 14px;
    flex-shrink: 0;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.4;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .chevron {
    color: var(--muted);
    width: 12px;
    height: 12px;
  }
  .control-menu {
    bottom: calc(100% + 8px);
    left: 0;
    padding: 5px;
    min-width: min(180px, calc(100vw - 48px));
    width: max-content;
    max-width: calc(100vw - 48px);
    max-height: min(360px, 50vh);
    overflow-y: auto;
  }
  .model-menu {
    width: min(360px, calc(100vw - 48px));
    padding-top: 0;
  }
  .context-control { position: static; }
  .context-menu { bottom: calc(100% + 8px); right: 0; width: min(300px, calc(100vw - 48px)); max-height: min(400px, 60vh); padding: 14px; overflow-y: auto; }
  .context-model { display: flex; flex-direction: column; gap: 3px; min-width: 0; margin-bottom: 12px; }
  .context-model strong { color: var(--text); font-size: var(--fs-sm); font-weight: 500; overflow-wrap: anywhere; }
  .context-model small { display: block; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .context-setting { display: flex; flex-direction: column; gap: 7px; color: var(--text-2); font-size: var(--fs-xs); }
  .context-setting .select { width: 100%; min-width: 0; height: 32px; font-size: var(--fs-sm); }
  .context-note { margin: 10px 0 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .context-prewalk { margin: 0; }
  .prewalk-target { margin-top: 12px; }
  .menu-head {
    position: sticky;
    top: 0;
    z-index: 1;
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin: 0 -5px 4px;
    padding: 6px 8px 5px;
    border-bottom: 1px solid var(--border);
    background: var(--menu-bg);
  }
  .search {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 4px 0 8px;
    border: 1px solid var(--border);
    border-radius: 8px;
    color: var(--muted);
  }
  .search:focus-within {
    border-color: var(--border-strong);
    color: var(--text-2);
  }
  .search input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: none;
    background: transparent;
    color: var(--text);
    font-family: var(--font);
    font-size: var(--fs-sm);
  }
  .search input::placeholder {
    color: var(--muted);
  }
  .search .clear {
    width: 22px;
    height: 22px;
  }
  .menu-tools {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .head-group {
    display: flex;
    align-items: center;
    gap: 2px;
    flex-wrap: wrap;
  }
  .icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    padding: 0;
    border: 1px solid transparent;
    border-radius: 7px;
    background: transparent;
    color: var(--muted);
  }
  .icon-btn:hover {
    color: var(--text);
    background: var(--panel-hover);
  }
  .icon-btn.active {
    color: var(--text);
    background: var(--panel-hover);
    border-color: var(--border);
  }
  .head-group + .head-group .icon-btn {
    width: 24px;
    height: 24px;
  }
  .menu-row {
    display: flex;
    align-items: center;
    gap: 2px;
  }
  .menu-row .menu-item {
    flex: 1;
    min-width: 0;
  }
  .menu-item {
    display: flex;
    align-items: center;
    justify-content: flex-start;
    gap: 12px;
    width: 100%;
    padding: 9px 10px;
    border: 0;
    background: transparent;
    color: var(--text);
    text-align: left;
    font-family: var(--font);
    font-size: var(--fs-sm);
    overflow-wrap: anywhere;
  }
  .model-menu .menu-item {
    display: grid;
    grid-template-columns: 22px minmax(0, 1fr) 14px;
  }
  .model-providers {
    display: flex;
    flex-direction: column;
    gap: 3px;
    align-items: center;
  }
  .menu-item[aria-selected="true"] .mi-name {
    font-weight: 600;
  }
  .menu-item[aria-selected="true"] .mi-sub {
    color: var(--text-2);
  }
  .option-text {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
    flex: 1;
  }
  .mi-sub {
    font-size: var(--fs-xs);
    color: var(--muted);
  }
  .selected-mark {
    width: 14px;
    flex-shrink: 0;
    color: var(--accent);
    font-weight: 700;
  }
  .auto-model-note { margin: 6px 5px; padding: 10px 5px; border-top: 1px solid var(--border); color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; overflow-wrap: anywhere; }
  .auto-model-toggle { display: flex; align-items: center; justify-content: space-between; gap: 20px; padding: 10px; font-size: var(--fs-sm); color: var(--text); border-bottom: 1px solid var(--border); }
  .menu-item:disabled { opacity: .5; cursor: not-allowed; }
  .menu-note {
    display: flex;
    gap: 6px;
    align-items: center;
    padding: 10px;
    font-size: var(--fs-sm);
  }
</style>
