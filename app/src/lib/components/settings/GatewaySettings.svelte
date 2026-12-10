<script lang="ts">
  import { styledSelect } from "$lib/styled-select";
  import { tick, untrack } from "svelte";
  import { UiError } from "$lib/api";
  import { gatewayFor } from "$lib/gateway.svelte";
  import { settingsScope as routingScope, type SettingsScope } from "$lib/settings-scope.svelte";
  import { store, THIS_DEVICE } from "$lib/store.svelte";
  import type { AccountView, ModelOption, ModelSource, ModelView, PolicyScope, PolicyView, ProviderKind, ScheduleMode } from "@melonsmasher/noli-contracts";
  import { compactNumber, resetsIn } from "@melonsmasher/noli-presentation/metrics";
  import { relativeTime } from "$lib/format";
  import { MODEL_SORTS, modelPreferences as prefs, type ModelSort } from "$lib/modelPreferences.svelte";
  import { MODEL_ROLES } from "$lib/model-roles";
  import { roving } from "$lib/roving";
  import { accountField, EFFORT_LABEL, EFFORT_LEVELS, familySelector, favoriteField, matchesScope, modelBlocked, modelField, scopeKey, ScopedRequests, sourceSelector, updateModelRule } from "../gateway/policy-form";
  import Icon from "../Icon.svelte";
  import ProviderMark, { accountPlanLabel } from "../gateway/ProviderMark.svelte";
  import { markFor } from "@melonsmasher/noli-presentation/brand";
  import AddAccountDialog from "../gateway/AddAccountDialog.svelte";
  import CreditBalances from "../gateway/CreditBalances.svelte";
  import QuotaWindows from "../gateway/QuotaWindows.svelte";
  import RateLimitStatus from "../gateway/RateLimitStatus.svelte";
  import { claudeSubscription, usageChecksOff, usageLimited } from "$lib/rate-limit";
  import ModelMetadata from "../gateway/ModelMetadata.svelte";
  import ModelDetails from "../gateway/ModelDetails.svelte";
  import AvailabilityDefaults from "../gateway/AvailabilityDefaults.svelte";
  import EffortAvailability from "../gateway/EffortAvailability.svelte";
  import ContextControls from "../gateway/ContextControls.svelte";
  import CheckNow from "../gateway/CheckNow.svelte";
  import UsageChecksOff from "../gateway/UsageChecksOff.svelte";
  import Prewalk from "../gateway/Prewalk.svelte";
  import ApprovalDefault from "../gateway/ApprovalDefault.svelte";
  import AutoModelSettings from "../gateway/AutoModelSettings.svelte";
  import RoleRouteEditor from "../gateway/RoleRouteEditor.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingsGroup from "./SettingsGroup.svelte";
  import SettingsRow from "./SettingsRow.svelte";
  import SettingsEmpty from "./SettingsEmpty.svelte";
  import SettingsLoading from "./SettingsLoading.svelte";
  import SettingsNotice from "./SettingsNotice.svelte";
  import StatusChip from "./StatusChip.svelte";

  import { openSetting, providerRulesRequest, type RouteRepair } from "$lib/settings-navigation.svelte";
  let { mode = "routing", providerScope = routingScope, repair = $bindable(null) }: { mode?: "routing" | "providers"; providerScope?: SettingsScope; repair?: RouteRepair | null } = $props();
  const scope = $derived(mode === "routing" ? routingScope : providerScope);
  let providerRulesTarget = $state("all");
  const fleetPolicy = $derived(mode === "routing" ? scope.fleet : providerRulesTarget === "all");
  const policyMachineId = $derived.by(() => {
    if (mode === "routing") return machineId;
    if (!fleetPolicy) return providerRulesTarget;
    return store.isConnected(THIS_DEVICE) ? THIS_DEVICE : store.machines.find(entry => entry.state.state === "connected")?.machine.id ?? THIS_DEVICE;
  });
  const policyConnected = $derived(store.isConnected(policyMachineId));
  const policyMachineLabel = $derived(store.machineLabel(policyMachineId));
  let providerPage = $state<"accounts" | "models">("accounts");
  let routingPage = $state<"roles" | "policy">("roles");
  let role = $state<string>("default");
  let roleFocus = $state<{ role: string; account: string } | null>(null);
  $effect(() => {
    if (!roleFocus || mode !== "routing" || !policy) return;
    const wanted = roleFocus;
    roleFocus = null;
    void tick().then(() => {
      if (mode !== "routing" || role !== wanted.role) return;
      const repairId = `${tabId}-route-repair-${wanted.account}`;
      focus(window.document.getElementById(repairId) ? repairId : `${tabId}-role-${wanted.role}`);
    });
  });
  let limit = $state(30);
  let expandedModel = $state<string | null>(null);
  export function showTarget(id: string) {
    if (id === "provider-models" || id === "device-picker") providerPage = "models";
    if (id === "models-accounts") providerPage = "accounts";
    if (id === "claude-usage-checks") {
      providerPage = "accounts";
      selectedProvider = "anthropic";
      if (providerRulesRequest.target) providerRulesTarget = providerRulesRequest.target;
      providerRulesRequest.target = null;
    }
    if (["models-routing", "effort-levels", "model-availability", "models-context", "prewalk", "auto-inference"].includes(id)) routingPage = "policy";
    if (id === "models-roles") { routingPage = "roles"; role = "default"; }
    if (id === "commit-messages") { routingPage = "roles"; role = "commit"; }
  }
  export function addAccount() { reconnectAccount = null; adding = true; }
  function openRuntime(machine: string, provider: string) {
    const prefix = `machine-${encodeURIComponent(machine)}`;
    openSetting("machines", store.isConnected(machine) ? `${prefix}-${provider === "claude" ? "claude_code" : "codex"}` : `${prefix}-reconnect`);
  }
  function focus(id: string) {
    void tick().then(() => {
      const element = window.document.getElementById(id);
      if (element && !element.hasAttribute("tabindex") && !element.matches("button,input,select,a[href]")) element.tabIndex = -1;
      element?.scrollIntoView({ block: "nearest" });
      element?.focus({ preventScroll: true });
    });
  }
  function openPolicy() {
    if (!routingScope.select(fleetPolicy ? "all" : policyMachineId)) return;
    repair = null;
    routingPage = "policy";
    store.settingsSection = "models";
    focus("models-routing");
  }
  function openRepair(account: AccountView) {
    const origin = machineId;
    if (!canReconnect(account) || !store.isConnected(origin)) return;
    const previousFilter = providerScope.target;
    if (!providerScope.select(origin)) return;
    repair = { target: routingScope.target, role, account: account.id, previousFilter };
    selectedProvider = account.provider;
    providerPage = "accounts";
    store.settingsSection = "provider_accounts";
    focus(`${tabId}-repair-${account.id}`);
  }
  export function returnToRoute() {
    if (!repair || !routingScope.select(repair.target)) return;
    const previous = repair;
    providerScope.select(previous.previousFilter);
    role = previous.role;
    routingPage = "roles";
    repair = null;
    store.settingsSection = "models";
    roleFocus = previous;
  }
  const MODES: { id: ScheduleMode; label: string; detail: string }[] = [
    { id: "expiring_soonest", label: "Expiring soonest", detail: "Use allowances that reset soonest to avoid wasting them." },
    { id: "balanced", label: "Balanced", detail: "Spread work across accounts so no allowance runs out first." },
    { id: "subscriptions_first", label: "Subscriptions first (same as Balanced)", detail: "Every mode now uses subscriptions before API keys, so this works like Balanced." },
    { id: "save_for_later", label: "Save for later", detail: "Pace plan usage until each allowance resets." },
    { id: "lowest_cost", label: "Lowest cost", detail: "Prefer the least expensive account for each request." },
    { id: "fastest", label: "Fastest", detail: "Prefer accounts with the shortest observed response time." },
    { id: "one_at_a_time", label: "One at a time", detail: "Use one account until its limit, then move to the next." },
    { id: "take_turns", label: "Take turns", detail: "Rotate available accounts for every request." },
    { id: "your_order", label: "Your order", detail: "Follow the account order below." },
  ];
  const SORT_LABEL: Record<ModelSort, string> = { custom: "Custom order", provider: "Provider", name: "Name", context: "Context size" };
  const machineId = $derived(scope.machineId);
  const connected = $derived(store.isConnected(machineId));
  const gateway = $derived(gatewayFor(policyMachineId));
  const observer = $derived(gatewayFor(machineId));
  const editScope = $derived<PolicyScope>(fleetPolicy ? { scope: "fleet" } : { scope: "this_machine" });
  const targetKey = $derived(scopeKey(policyMachineId, editScope));
  const profile = $derived(scope.settings?.omp?.default_profile ?? "default");
  let document = $state<PolicyView | null>(null);
  let documentKey = $state("");
  let catalog = $state<ModelView[]>([]);
  let catalogKey = $state("");
  const view = $derived(documentKey === targetKey ? document : null);
  const policy = $derived.by(() => {
    if (!view) return null;
    if (!Object.keys(pendingValues).length) return view.policy;
    // Pending form values overlay the acknowledged document, never its revision.
    const draft = structuredClone($state.snapshot(view.policy));
    for (const [field, value] of Object.entries(pendingValues)) {
      const parts = field.split("/").map(part => part.replaceAll("~1", "/").replaceAll("~0", "~"));
      // Fields originate from the typed settings forms and use policy JSON pointers.
      let node = draft as unknown as Record<string, unknown>;
      for (const part of parts.slice(0, -1)) {
        if (!Object.hasOwn(node, part)) Object.defineProperty(node, part, { value: {}, enumerable: true, writable: true, configurable: true });
        node = node[part] as Record<string, unknown>;
      }
      Object.defineProperty(node, parts.at(-1)!, { value: $state.snapshot(value), enumerable: true, writable: true, configurable: true });
    }
    return draft;
  });
  const models = $derived(catalogKey === targetKey ? catalog : []);
  const overridden = $derived(new Set(fleetPolicy ? [] : view?.overrides.map(item => item.field.replace(/^\//, "")) ?? []));
  const accounts = $derived([...(gateway.accounts ?? [])].sort((a, b) => policy?.schedule === "your_order" ? (policy.accounts[a.id]?.order ?? a.order) - (policy.accounts[b.id]?.order ?? b.order) : 0));
  const accountObservations = $derived.by(() => {
    const pool = new Map((observer.accounts ?? []).map(account => [account.id, { account, machine: machineId }]));
    if (mode !== "providers" || !scope.fleet) return pool;
    for (const machine of scope.connectedIds) {
      if (machine === machineId) continue;
      for (const account of gatewayFor(machine).accounts ?? []) {
        const previous = pool.get(account.id);
        if (!previous || previous.account.synced.kind === "from_machine" && account.synced.kind !== "from_machine") pool.set(account.id, { account, machine });
      }
    }
    return pool;
  });
  // Quota, credits and busy/cooldown updates render directly from the stream;
  // only account identity, availability or catalog changes reload settings.
  const accountSettingsKey = $derived(JSON.stringify(gateway.accounts?.map(account => ({
    id: account.id, provider: account.provider, label: account.label,
    enabled: account.enabled, models: account.models, synced: account.synced,
    status: ["needs_sign_in", "disabled", "problem"].includes(account.status.status) ? account.status.status : "ready",
  })) ?? null));
  const tabId = $props.id();
  let selectedProvider = $state<ProviderKind | null>(null);
  const ranks = $derived(new Map(accounts.map((account, index) => [account.id, index + 1])));
  const providerTabs = $derived.by(() => {
    const groups = new Map<ProviderKind, { provider: ProviderKind; label: string; ready: number; total: number }>();
    for (const { account } of accountObservations.values()) {
      let group = groups.get(account.provider);
      if (!group) groups.set(account.provider, group = { provider: account.provider, label: account.provider_label, ready: 0, total: 0 });
      group.total++;
      if (status(account).tone === "ok") group.ready++;
    }
    return [...groups.values()].sort((a, b) => a.label.localeCompare(b.label));
  });
  const repairable = $derived([...accountObservations.values()].filter(({ account }) => canReconnect(account) && account.status.status === "needs_sign_in"));
  const providerTab = $derived(providerTabs.find(tab => tab.provider === selectedProvider) ?? providerTabs[0] ?? null);
  const providerId = $derived(providerTab?.provider);
  const providerAccounts = $derived([...accountObservations.values()].map(({ account }) => account).filter(account => account.provider === providerTab?.provider));
  const providerAccountIds = $derived(new Set(providerAccounts.map(account => account.id)));
  function providerSources(model: ModelView): ModelSource[] { return model.sources.filter(source => providerAccountIds.has(source.account_id)); }
  const providerModels = $derived(models.filter(model => model.metadata?.visibility !== "shortcut" && providerSources(model).length > 0));
  const providerFamilies = $derived([...new Set(providerModels.flatMap(model => providerSources(model).map(source => source.provider)))]);
  let adding = $state(false);
  let reconnectAccount = $state<AccountView | null>(null);
  let reconnectMachine = $state("");
  function reconnect(account: AccountView) {
    reconnectAccount = account;
    reconnectMachine = accountObservations.get(account.id)?.machine ?? machineId;
    adding = true;
  }
  let unavailable = $state(false);
  let loading = $state(false);
  let accountSaving = $state(false);
  let pendingFields = $state<string[]>([]);
  let pendingValues = $state<Record<string, unknown>>({});
  let pendingSharing = $state<Record<string, boolean>>({});
  const saving = $derived(accountSaving || pendingFields.length > 0);
  let editQueue = Promise.resolve();
  function fieldDisabled(field: string): boolean {
    return accountSaving || (loading && !view) || !policyConnected || pendingFields.includes(field);
  }
  function accountRuleDisabled(account: AccountView, field: string) {
    return fieldDisabled(field) || !policy || (fleetPolicy ? account.synced.kind === "this_machine_only" : !accounts.some(candidate => candidate.id === account.id));
  }
  let error = $state("");
  let search = $state("");
  let filter = $state("all");
  let editingRole = $state<string | null>(null);
  let now = $state(Date.now());
  const requests = new ScopedRequests();
  let contextGeneration = 0;
  let contextKey = "";
  let contextOnline = false;
  // The read filter and policy target never select a device preference profile.
  const pickerProfile = $derived(mode === "providers" ? store.settings[THIS_DEVICE]?.omp?.default_profile ?? "default" : "default");
  const pickerReady = $derived(!!store.servers[THIS_DEVICE]?.settingsReady && store.machines.every(({ machine, state }) => state.state !== "connected" || store.servers[machine.id]?.infoReady));
  const pickerAliases = $derived.by(() => {
    const exact = new Map<string, string[]>();
    const qualified = new Map<string, string[]>();
    if (mode === "providers") for (const { machine } of store.machines) {
      for (const { id } of store.servers[machine.id]?.info?.model_catalogs[pickerProfile]?.models ?? []) {
        if (exact.has(id)) continue;
        exact.set(id, [id]);
        const separator = id.indexOf("/");
        if (separator === -1) continue;
        const selector = id.slice(separator + 1);
        const ids = qualified.get(selector);
        if (ids) ids.push(id);
        else qualified.set(selector, [id]);
      }
    }
    return { exact, qualified };
  });
  function deviceIds(model: string) { return pickerAliases.qualified.get(model) ?? pickerAliases.exact.get(model) ?? []; }
  const managementModels = $derived(new Map(models.map(model => {
    const option: ModelOption = { id: deviceIds(model.id)[0] ?? model.id, name: model.name, provider: model.provider_label, context_window: model.context || null, reasoning: model.reasoning_levels.length > 0, thinking_levels: model.reasoning_levels, context_pricing: model.context_pricing ?? null, metadata: model.metadata };
    return [option.id, { model, option }] as const;
  })));
  const pickerModels = $derived([...managementModels.values()].map(item => item.option));
  const sortedPicker = $derived(prefs.sorted(pickerProfile, pickerModels));
  const editablePicker = $derived(prefs.sorted(pickerProfile, pickerModels.filter(model => pickerAliases.exact.has(model.id)), "custom"));
  const displayed = $derived(sortedPicker.map(option => managementModels.get(option.id)!.model).filter(model => {
    if (!providerSources(model).length) return false;
    if (search.trim() && !`${model.name} ${model.id} ${model.provider_label}`.toLowerCase().includes(search.trim().toLowerCase())) return false;
    const availableHere = providerSources(model).some(source => source.available);
    if (filter === "enabled") return availableHere;
    if (filter === "disabled") return !availableHere;
    if (filter === "favorites") return policy?.favorite_models?.[model.id] ?? false;
    if (filter === "picker_hidden") {
      const ids = deviceIds(model.id);
      return pickerReady && ids.length > 0 && ids.every(id => prefs.isHidden(pickerProfile, id));
    }
    return true;
  }));

  $effect(() => {
    const current = providerTab?.provider ?? null;
    if (selectedProvider === current) return;
    const removed = selectedProvider != null && !providerTabs.some(tab => tab.provider === selectedProvider);
    const focus = removed && (window.document.activeElement === window.document.body || window.document.activeElement?.closest(".provider-panel, .provider-tabs") != null);
    selectedProvider = current;
    if (focus) void tick().then(() => {
      const tab = current ? window.document.getElementById(`${tabId}-tab-${current}`) : null;
      const target = tab?.getClientRects().length ? tab : window.document.getElementById(`${tabId}-choose-provider`) ?? window.document.getElementById("settings-add-account");
      target?.focus({ preventScroll: true });
    });
  });
  $effect(() => { providerId; targetKey; search = ""; filter = "all"; });
  $effect(() => { search; filter; providerId; targetKey; limit = 30; expandedModel = null; });
  $effect(() => () => { contextGeneration++; requests.begin(""); });
  const watchKey = $derived([...new Set([
    ...(mode === "providers" && scope.fleet ? scope.connectedIds : connected ? [machineId] : []),
    ...(policyConnected ? [policyMachineId] : []),
  ])].sort().join("\n"));
  const gatewayWatches = new Map<string, () => void>();
  $effect(() => () => { for (const stop of gatewayWatches.values()) stop(); gatewayWatches.clear(); });
  $effect(() => {
    const wanted = new Set(watchKey ? watchKey.split("\n") : []);
    for (const [id, stop] of gatewayWatches) if (!wanted.has(id)) { stop(); gatewayWatches.delete(id); }
    for (const id of wanted) if (!gatewayWatches.has(id)) gatewayWatches.set(id, untrack(() => gatewayFor(id).watch()));
  });
  $effect(() => {
    const key = targetKey, target = gateway, requested = editScope;
    const online = policyConnected;
    accountSettingsKey;
    gateway.policy?.revision;
    untrack(() => {
      // Reset and load together so a pending edit on another scope cannot suppress this load.
      if (key !== contextKey || online !== contextOnline) {
        contextKey = key; contextOnline = online; contextGeneration++; requests.begin("");
        documentKey = ""; catalogKey = ""; editingRole = null;
        error = ""; unavailable = false; loading = false; accountSaving = false;
        pendingFields = []; pendingValues = {}; pendingSharing = {}; editQueue = Promise.resolve();
      }
      if (!saving && online) void load(target, requested, key);
    });
  });
  $effect(() => {
    const visible = mode === "providers" && providerPage === "accounts" ? providerAccounts : mode === "routing" && routingPage === "policy" && policy?.schedule === "your_order" ? accounts : [];
    if (!visible.some(account => account.quota.length || account.credits?.length || account.rate_limit || account.status.status === "cooling_down" || account.status.status === "limit_reached" && account.status.resets_ms)) return;
    let timer: number | undefined;
    function update() {
      window.clearInterval(timer);
      if (window.document.hidden) return;
      now = Date.now();
      timer = window.setInterval(() => { now = Date.now(); }, 30_000);
    }
    update();
    window.document.addEventListener("visibilitychange", update);
    return () => { window.clearInterval(timer); window.document.removeEventListener("visibilitychange", update); };
  });

  async function load(target = gateway, requested = editScope, key = targetKey) {
    const context = contextGeneration;
    const pending = editQueue.then(async () => {
      if (key === targetKey && context === contextGeneration && policyConnected) await fetchSettings(target, requested, key);
    });
    editQueue = pending;
    await pending;
  }
  async function fetchSettings(target = gateway, requested = editScope, key = targetKey) {
    const generation = requests.begin(key);
    loading = true;
    try {
      const [next, list] = await Promise.all([target.call({ op: "policy.get", scope: requested }), target.call({ op: "catalog.list", scope: requested })]);
      if (key !== targetKey || !requests.accepts(key, generation)) return;
      if (!matchesScope(next.scope, requested)) throw new Error("The machine returned policy for a different scope.");
      document = next; documentKey = key; catalog = list; catalogKey = key; unavailable = false; error = "";
    } catch (failure) {
      if (key !== targetKey || !requests.accepts(key, generation)) return;
      unavailable = failure instanceof UiError && failure.code === "gateway.unavailable";
      error = unavailable ? "" : failure instanceof Error ? failure.message : String(failure);
    } finally { if (key === targetKey && requests.accepts(key, generation)) loading = false; }
  }
  async function edit(field: string, value: unknown, action: "set" | "inherit" | "default" = "set") {
    if (!view || fieldDisabled(field)) return;
    const target = gateway, requested = editScope, key = targetKey, context = contextGeneration;
    pendingFields = [...pendingFields, field];
    if (action === "set") pendingValues = { ...pendingValues, [field]: value };
    // Different fields remain interactive, but revisioned writes must run in order.
    const pending = editQueue.then(async () => {
      if (key !== targetKey || context !== contextGeneration || !policyConnected || !view) return;
      const expected = view.revision, generation = requests.begin(key);
      error = "";
      try {
        const next = await target.call({ op: "policy.set", expected, scope: requested, edit: action === "set" ? { action, field, value } : { action, field } });
        if (key !== targetKey || !requests.accepts(key, generation)) return;
        if (!matchesScope(next.scope, requested)) throw new Error("The machine returned policy for a different scope.");
        document = next; documentKey = key;
        const list = await target.call({ op: "catalog.list", scope: requested });
        if (key === targetKey && requests.accepts(key, generation)) { catalog = list; catalogKey = key; }
      } catch (failure) { if (key === targetKey && requests.accepts(key, generation)) error = failure instanceof Error ? failure.message : String(failure); }
    });
    editQueue = pending;
    try { await pending; }
    finally {
      if (key === targetKey && context === contextGeneration) {
        pendingFields = pendingFields.filter(item => item !== field);
        const { [field]: removed, ...remaining } = pendingValues;
        pendingValues = remaining;
      }
    }
  }
  async function savePlanCost(field: string, input: HTMLInputElement) {
    if (!input.reportValidity()) return;
    await edit(field, input.value.trim() === "" ? null : input.valueAsNumber);
  }
  async function setModel(selector: string, enabled: boolean) {
    if (policy) await edit(modelField(selector), updateModelRule(policy.models[selector], { hidden: !enabled }));
  }
  async function shareAccount(account: AccountView, sync: "fleet" | "this_machine") {
    const field = `sharing:${account.id}`;
    if (saving || account.synced.kind === "from_machine") return;
    const machine = accountObservations.get(account.id)?.machine ?? machineId;
    const target = gatewayFor(machine), key = targetKey, current = contextGeneration;
    if (!store.isConnected(machine)) return;
    pendingFields = [...pendingFields, field];
    if (sync === "fleet") {
      try {
        const grants = await target.call({ op: "fleet.grants" });
        if (key !== targetKey || current !== contextGeneration) return;
        const peers = grants.filter(grant => grant.domains.includes("gateway.secrets"));
        if (peers.some(grant => !grant.peer || !grant.machine_label.trim()) || new Set(peers.map(grant => grant.peer)).size !== peers.length) throw new Error("Incomplete recipient list");
        const recipients = peers.map(grant => `${grant.machine_label}${grant.online ? "" : " (when online)"}`);
        if (!window.confirm(`Share ${account.label} from ${store.machineLabel(machine)}?\n\n${recipients.length ? recipients.join("\n") : "No other machines are currently authorized."}`)) {
          pendingFields = pendingFields.filter(item => item !== field);
          return;
        }
      } catch (failure) {
        if (key === targetKey && current === contextGeneration) {
          error = `Could not verify credential recipients: ${failure instanceof Error ? failure.message : String(failure)}`;
          pendingFields = pendingFields.filter(item => item !== field);
        }
        return;
      }
    }
    pendingSharing = { ...pendingSharing, [account.id]: sync === "fleet" };
    const pending = editQueue.then(async () => {
      if (key !== targetKey || current !== contextGeneration || !store.isConnected(machine)) return;
      error = "";
      try {
        await target.call({ op: "accounts.update", account_id: account.id, label: null, order: null, weight: null, enabled: null, sync });
        if (key === targetKey && current === contextGeneration) await fetchSettings();
      } catch (failure) { if (key === targetKey && current === contextGeneration) error = failure instanceof Error ? failure.message : String(failure); }
    });
    editQueue = pending;
    try { await pending; }
    finally {
      if (key === targetKey && current === contextGeneration) {
        pendingFields = pendingFields.filter(item => item !== field);
        const { [account.id]: removed, ...remaining } = pendingSharing;
        pendingSharing = remaining;
      }
    }
  }
  async function removeAccount(account: AccountView, everywhere: boolean) {
    if (saving) return;
    const machine = accountObservations.get(account.id)?.machine ?? machineId;
    if (!store.isConnected(machine) || everywhere && account.synced.kind !== "everywhere") return;
    if (!window.confirm(`Remove ${account.label} ${everywhere ? "from all machines" : `from ${store.machineLabel(machine)}`}?`)) return;
    const target = gatewayFor(machine), key = targetKey, current = contextGeneration;
    accountSaving = true;
    try { await target.call({ op: "accounts.remove", account_id: account.id, everywhere }); if (key === targetKey && current === contextGeneration) await load(); }
    catch (failure) { if (key === targetKey && current === contextGeneration) error = failure instanceof Error ? failure.message : String(failure); }
    finally { if (key === targetKey && current === contextGeneration) accountSaving = false; }
  }
  async function moveAccount(index: number, delta: -1 | 1) {
    if (!view || saving) return;
    const key = targetKey, current = contextGeneration;
    const ranked = [...accounts];
    const to = index + delta;
    if (index < 0 || to < 0 || to >= ranked.length) return;
    [ranked[index], ranked[to]] = [ranked[to]!, ranked[index]!];
    // Field edits are revisioned: serialize them, never race multiple expected revisions.
    for (let order = 0; order < ranked.length; order++) {
      if ((policy?.accounts[ranked[order]!.id]?.order ?? ranked[order]!.order) === order) continue;
      await edit(accountField(ranked[order]!.id, "order"), order);
      if (error || key !== targetKey || current !== contextGeneration) break;
    }
  }
  async function resolve(conflict: PolicyView["conflicts"][number], option: PolicyView["conflicts"][number]["options"][number]) {
    if (saving) return;
    const target = gateway, key = targetKey, current = contextGeneration;
    accountSaving = true;
    try {
      await target.call({ op: "policy.resolve", field: conflict.field, choose: { author_machine: option.author_machine, sequence: option.sequence } });
      // Resolution returns the conflict scope; fetch the currently requested scope explicitly.
      if (key === targetKey && current === contextGeneration) await load();
    } catch (failure) { if (key === targetKey && current === contextGeneration) error = failure instanceof Error ? failure.message : String(failure); }
    finally { if (key === targetKey && current === contextGeneration) accountSaving = false; }
  }
  const retiredProviders = new Set<ProviderKind>(["cursor", "meta", "devin", "opencode_go"]);
  function retired(account: AccountView): boolean {
    return retiredProviders.has(account.provider)
      || account.kind === "subscription" && account.provider !== "anthropic" && account.provider !== "open_ai";
  }
  function canReconnect(account: AccountView) {
    return account.kind === "subscription" && !retired(account) && account.synced.kind !== "from_machine";
  }
  function status(account: AccountView): { text: string; tone: "ok" | "warn" | "bad" | "muted" } {
    if (retired(account)) return { text: "No longer supported", tone: "muted" };
    if (!account.enabled) return { text: "Disabled on reporting machine", tone: "muted" };
    const s = account.status;
    switch (s.status) {
      case "ready": return { text: "Ready", tone: "ok" };
      case "busy": return { text: "Busy", tone: "ok" };
      case "cooling_down": return { text: resetsIn(s.until_ms, now).replace("Resets", "Back"), tone: "warn" };
      case "limit_reached": return { text: s.resets_ms ? `Limit · ${resetsIn(s.resets_ms, now)}` : "Limit reached", tone: "warn" };
      case "needs_sign_in": return { text: "Sign in again", tone: "bad" };
      case "disabled": return { text: "Disabled on reporting machine", tone: "muted" };
      case "problem": return { text: s.message, tone: "bad" };
    }
  }
</script>

<div class="gateway">
  {#if !connected}
    <SettingsEmpty icon="cloud-off" title="Machine offline" description="Connect this machine to see live accounts and routes." />
    {#if !scope.fleet}<button class="btn ghost" type="button" onclick={() => openSetting("machines", `machine-${encodeURIComponent(machineId)}-reconnect`)}>Reconnect {scope.label}</button>{/if}
  {:else if unavailable && mode === "routing"}<SettingsEmpty icon="up" title="Update Noli on this machine to manage routes." />
  {:else}
    <p class="saving" role="status">{saving ? "Saving…" : ""}</p>
    {#if unavailable}<SettingsNotice tone="warn">Update Noli on {policyMachineLabel} to edit routing rules.</SettingsNotice>{/if}
    {#if error}<SettingsNotice tone="bad">{error} <button class="btn ghost sm" type="button" onclick={() => void load()}>Reload</button></SettingsNotice>{/if}
    {#if view?.conflicts.length}<SettingsSection id="models-conflicts" title="Needs a decision">{#each view.conflicts as conflict (conflict.field)}<SettingsRow title="Conflicting edits" description={conflict.field} labelled={false}>{#snippet control()}<div class="choices">{#each conflict.options as option}<button class="btn sm" type="button" disabled={saving} onclick={() => void resolve(conflict, option)}>{option.value_label} · {option.author_label}</button>{/each}</div>{/snippet}</SettingsRow>{/each}</SettingsSection>{/if}
    {#if fleetPolicy && view?.overrides.length}<SettingsNotice>Machine overrides: {[...new Set(view.overrides.map(item => item.machine_label))].join(", ")}. Select a machine to review or reset its exceptions.</SettingsNotice>{/if}
    {#if mode === "routing"}
    <div class="view-switch" role="group" aria-label="Model routing views">
      <button class="btn sm" aria-pressed={routingPage === "roles"} onclick={() => routingPage = "roles"}>Roles</button>
      <button class="btn sm" aria-pressed={routingPage === "policy"} onclick={() => routingPage = "policy"}>Routing policy</button>
    </div>
    {#if routingPage === "roles"}
      <SettingsSection id={role === "commit" ? "commit-messages" : "models-roles"} title="Effective route" description={`Availability observed on ${policyMachineLabel}.`} variant="plain">
        {#if policy}
          {@const definition = MODEL_ROLES.find(item => item.name === role) ?? MODEL_ROLES[0]}
          <div class="entity-browser">
            <label class="compact-entity">Model role <select id={`${tabId}-choose-role`} class="select" value={role} onchange={event => { role = event.currentTarget.value; editingRole = null; focus(`${tabId}-role-${role}`); }}>
              {#each MODEL_ROLES as item (item.name)}<option value={item.name}>{item.label}</option>{/each}
            </select></label>
            <nav aria-label="Model roles" class="entity-list">
              {#each MODEL_ROLES as item (item.name)}
                <button type="button" aria-pressed={role === item.name} onclick={() => { role = item.name; editingRole = null; }}>{item.label}</button>
              {/each}
            </nav>
            <button class="btn ghost sm compact-entity compact-back" type="button" onclick={() => focus(`${tabId}-choose-role`)}>Back to role picker</button>
            <RoleRouteEditor {definition} {policy} fleetPolicy={view!.fleet_policy} {models} {accounts} fleet={fleetPolicy} overridden={overridden.has(`roles/${definition.name}`)} disabled={fieldDisabled(`roles/${definition.name}`)} expanded={editingRole === definition.name} id={`${tabId}-role-${definition.name}`} repairId={account => `${tabId}-route-repair-${account.id}`} onrepair={openRepair} {canReconnect} ontoggle={() => editingRole = editingRole === definition.name ? null : definition.name} onsave={route => edit(`roles/${definition.name}`, route)} onreset={action => edit(`roles/${definition.name}`, null, action)} />
          </div>
        {:else if !error}<SettingsLoading label="Loading routes…" />{/if}
      </SettingsSection>
    {:else}
    <SettingsSection id="models-routing" title="Routing policy">
      {#snippet description()}{fleetPolicy ? "Fleet defaults; machine overrides stay in place." : `${scope.label} follows fleet defaults unless overridden.`}{/snippet}
      {#snippet headerAction()}<button class="btn ghost sm" type="button" disabled={loading || saving} onclick={() => void load()}><Icon name="refresh" size={13} />Refresh</button>{/snippet}
      {#if loading && !policy}<SettingsLoading label="Loading models and routing…" />{/if}
      {#if policy}
      <ApprovalDefault {machineId} {profile} fleet={scope.fleet} />
      <SettingsRow title="Default effort">{#snippet description()}Used for new threads. Auto lets the model choose; disabled or unsupported defaults fall back to Auto.{/snippet}{#snippet preference()}{#if !scope.fleet}<small>All machines: {EFFORT_LABEL[view?.fleet_policy.default_effort ?? "auto"]}</small>{/if}{#if overridden.has("default_effort")}<button class="reset" type="button" disabled={fieldDisabled("default_effort")} onclick={() => void edit("default_effort", null, "inherit")}>Use All machines</button>{/if}{/snippet}{#snippet control({ id })}<select {id} use:styledSelect class="select" aria-label="Default effort" value={policy.default_effort ?? "auto"} disabled={fieldDisabled("default_effort")} onchange={event => void edit("default_effort", event.currentTarget.value)}><option value="auto">Auto</option>{#each EFFORT_LEVELS as level}<option value={level}>{EFFORT_LABEL[level]}</option>{/each}</select>{/snippet}</SettingsRow>
      <SettingsRow title="Account selection">{#snippet description()}{MODES.find(mode => mode.id === policy.schedule)?.detail} Subscriptions are always used before API keys.{/snippet}{#snippet preference()}{#if !scope.fleet}<small>All machines: {MODES.find(mode => mode.id === view?.fleet_policy.schedule)?.label}</small>{/if}{#if overridden.has("schedule")}<button class="reset" type="button" disabled={fieldDisabled("schedule")} onclick={() => void edit("schedule", null, "inherit")}>Use All machines</button>{/if}{/snippet}{#snippet control({ id })}<select {id} use:styledSelect class="select" aria-label="Scheduling" value={policy.schedule} disabled={fieldDisabled("schedule")} onchange={event => void edit("schedule", event.currentTarget.value)}>{#each MODES.filter(mode => mode.id !== "subscriptions_first" || policy.schedule === "subscriptions_first") as mode}<option value={mode.id}>{mode.label}</option>{/each}</select>{/snippet}</SettingsRow>
      {#if policy.schedule === "your_order"}
        <ol class="account-order" aria-label="Account order">
          {#each accounts as account, index (account.id)}
            <li><ProviderMark provider={markFor({ kind: account.kind === "subscription" ? "product" : "vendor", provider: account.provider }) ?? account.provider} size={16} /><span><strong>{index + 1}. {account.label}</strong><small>{account.provider_label} · {status(account).text}</small></span>
              <button class="btn ghost sm" aria-label={`Use ${account.label} earlier`} disabled={saving || index === 0} onclick={() => void moveAccount(index, -1)}>Earlier</button>
              <button class="btn ghost sm" aria-label={`Use ${account.label} later`} disabled={saving || index === accounts.length - 1} onclick={() => void moveAccount(index, 1)}>Later</button>
            </li>
          {/each}
        </ol>
        <p class="note order-note">Order does not make an unavailable account eligible.</p>
      {/if}
      {#if policy.api_key_fallback !== undefined}
        <SettingsRow id="api-key-fallback" title="Fallback to API keys on subscription exhaustion">{#snippet description()}When every subscription account for a model is at its limit, cooling down or busy, use that model’s API keys. When off, the request reports the subscription limit instead. Models with only API keys are unaffected.{/snippet}{#snippet preference()}{#if !scope.fleet}<small>All machines: {view?.fleet_policy.api_key_fallback === false ? "Off" : "On"}</small>{/if}{#if overridden.has("api_key_fallback")}<button class="reset" type="button" disabled={fieldDisabled("api_key_fallback")} onclick={() => void edit("api_key_fallback", null, "inherit")}>Use All machines</button>{/if}{/snippet}{#snippet control({ id })}<input {id} type="checkbox" role="switch" aria-label="Fallback to API keys on subscription exhaustion" checked={policy.api_key_fallback} disabled={fieldDisabled("api_key_fallback")} onchange={event => void edit("api_key_fallback", event.currentTarget.checked)} />{/snippet}</SettingsRow>
      {/if}
      <SettingsRow title="Keep conversations together">{#snippet description()}Steadier replies and better prompt caching.{/snippet}{#snippet preference()}{#if !scope.fleet}<small>All machines: {view?.fleet_policy.keep_conversations_together ? "On" : "Off"}</small>{/if}{#if overridden.has("keep_conversations_together")}<button class="reset" type="button" disabled={fieldDisabled("keep_conversations_together")} onclick={() => void edit("keep_conversations_together", null, "inherit")}>Use All machines</button>{/if}{/snippet}{#snippet control({ id })}<input {id} type="checkbox" role="switch" aria-label="Keep conversations together" checked={policy.keep_conversations_together} disabled={fieldDisabled("keep_conversations_together")} onchange={event => void edit("keep_conversations_together", event.currentTarget.checked)} />{/snippet}</SettingsRow>
      {/if}
    </SettingsSection>
    {#if policy}
      <SettingsSection title="Fallback behavior">
        <SettingsRow title="When to try a fallback">{#snippet description()}Moves to the next model after all usable accounts are exhausted.{/snippet}{#snippet preference()}{#if !scope.fleet}<small>All machines: {Object.entries(view?.fleet_policy.switch_models_when ?? {}).filter(([, enabled]) => enabled).map(([key]) => key.replaceAll("_", " ")).join(", ") || "Never"}</small>{/if}{#if overridden.has("switch_models_when")}<button class="reset" type="button" disabled={fieldDisabled("switch_models_when")} onclick={() => void edit("switch_models_when", null, "inherit")}>Use All machines</button>{/if}{/snippet}{#snippet control()}<div class="trigger-options">{#each [["limit_reached", "Limit reached"], ["unavailable", "Unavailable"], ["overloaded", "Overloaded"]] as [key, label]}<label class="check"><input type="checkbox" role="switch" aria-label={`Try a fallback when ${label?.toLowerCase()}`} checked={policy.switch_models_when[key as keyof typeof policy.switch_models_when]} disabled={fieldDisabled("switch_models_when")} onchange={event => void edit("switch_models_when", { ...policy.switch_models_when, [key!]: event.currentTarget.checked })} />{label}</label>{/each}</div>{/snippet}</SettingsRow>
        <SettingsRow title="Return to primary">{#snippet description()}{!scope.fleet ? `All machines: ${view?.fleet_policy.switch_back === "when_available" ? "When available" : "Stay on fallback"}` : "After a fallback is used."}{/snippet}{#snippet preference()}{#if overridden.has("switch_back")}<button class="reset" type="button" disabled={fieldDisabled("switch_back")} onclick={() => void edit("switch_back", null, "inherit")}>Use All machines</button>{/if}{/snippet}{#snippet control({ id })}<select {id} use:styledSelect class="select" aria-label="Return to primary" value={policy.switch_back} disabled={fieldDisabled("switch_back")} onchange={event => void edit("switch_back", event.currentTarget.value)}><option value="when_available">When available</option><option value="never">Stay on fallback</option></select>{/snippet}</SettingsRow>
      </SettingsSection>
      <SettingsSection id="effort-levels" title="Effort levels" variant="plain"><EffortAvailability {policy} fleetPolicy={view!.fleet_policy} selector="*" label="All-model effort levels" description="Levels turned off here are off for every model." fleet={scope.fleet} {overridden} disabled={fieldDisabled(modelField("*"))} onsave={(field, rule) => edit(field, rule)} onreset={field => edit(field, null, "inherit")} /></SettingsSection>

      <AvailabilityDefaults {policy} fleetPolicy={view!.fleet_policy} {models} fleet={scope.fleet} {overridden} disabled={fieldDisabled} onsave={(field, rule) => edit(field, rule)} onreset={field => edit(field, null, "inherit")} />
      <ContextControls {policy} fleetPolicy={view!.fleet_policy} fleet={scope.fleet} {overridden} disabled={fieldDisabled} onsave={(field, enabled) => edit(field, enabled)} onreset={field => edit(field, null, "inherit")} />
      <Prewalk {policy} fleetPolicy={view!.fleet_policy} {models} roles={MODEL_ROLES} fleet={scope.fleet} machineLabel={scope.label} {overridden} disabled={fieldDisabled} onsave={(field, value) => edit(field, value)} onreset={field => edit(field, null, "inherit")} />
      <AutoModelSettings {policy} fleetPolicy={view!.fleet_policy} {machineId} machineLabel={scope.label} fleet={scope.fleet} {overridden} disabled={fieldDisabled("auto_model/enabled")} refreshKey={view!.revision} onsave={(field, value) => edit(field, value)} onreset={field => edit(field, null, "inherit")} onrole={next => {
        role = next;
        editingRole = next;
        routingPage = "roles";
        focus(`${tabId}-role-${next}`);
      }} />
    {/if}
    {/if}
    {:else}
    {#if repair}<SettingsNotice><button class="btn ghost sm" type="button" onclick={returnToRoute}>Back to {MODEL_ROLES.find(item => item.name === repair?.role)?.label ?? "selected"} route</button></SettingsNotice>{/if}
    {#if repairable.length === 1 && !repair}
      {@const { account } = repairable[0]!}
      <SettingsNotice tone="warn">{account.label} needs sign-in. <button class="btn ghost sm" type="button" onclick={() => { selectedProvider = account.provider; providerPage = "accounts"; reconnect(account); }}>Reconnect {account.label}</button></SettingsNotice>
    {:else if repairable.length > 1 && !repair}
      <SettingsNotice tone="warn">{repairable.length} accounts need sign-in: {repairable.map(({ account }) => account.label).join(", ")}.</SettingsNotice>
    {/if}
    <SettingsSection id="models-accounts" title="Provider directory" variant="plain">
      <div class="view-switch" role="group" aria-label="Provider views">
        <button class="btn sm" aria-pressed={providerPage === "accounts"} onclick={() => providerPage = "accounts"}>Accounts</button>
        <button class="btn sm" aria-pressed={providerPage === "models"} onclick={() => providerPage = "models"}>Models</button>
      </div>
      <label class="rules-scope">Routing rules apply to <select class="select" use:styledSelect bind:value={providerRulesTarget}>
        <option value="all">All machines (defaults)</option>
        {#each store.machines as entry (entry.machine.id)}<option value={entry.machine.id}>{entry.machine.label}{entry.state.state === "connected" ? "" : " (offline)"}</option>{/each}
      </select></label>
      {#if policyMachineId !== machineId}<small>Rules and catalog from {policyMachineLabel}; the account filter is unchanged.</small>{/if}
      {#if !policyConnected}<SettingsNotice>{policyMachineLabel} is offline. Connect it before editing its routing rules.</SettingsNotice>{/if}
    {#if observer.accounts === null && !accountObservations.size}<SettingsGroup><SettingsLoading label="Loading accounts…" /></SettingsGroup>
    {:else if !accountObservations.size}<SettingsGroup><SettingsEmpty icon="plus" title="No accounts reported" description="Sign in with Claude Code or Codex, or add a metered API key." /></SettingsGroup>
    {:else if providerTab}
      <div class="entity-browser">
      <label class="compact-entity">Provider family <select id={`${tabId}-choose-provider`} class="select" value={providerTab.provider} onchange={event => { selectedProvider = event.currentTarget.value as ProviderKind; focus(`${tabId}-panel-${selectedProvider}`); }}>
        {#each providerTabs as tab (tab.provider)}<option value={tab.provider}>{tab.label} ({tab.ready} ready of {tab.total})</option>{/each}
      </select></label>
      <div class="provider-tabs" role="tablist" aria-label="Account providers" aria-orientation="vertical" use:roving data-testid="provider-tabs">
        {#each providerTabs as tab (tab.provider)}
          <button class="provider-tab" type="button" role="tab" id={`${tabId}-tab-${tab.provider}`} aria-controls={`${tabId}-panel-${tab.provider}`} aria-selected={providerTab.provider === tab.provider} class:active={providerTab.provider === tab.provider} onclick={() => selectedProvider = tab.provider}>
            <ProviderMark provider={markFor({ kind: "vendor", provider: tab.provider }) ?? tab.provider} size={20} /><span><strong>{tab.label}</strong><small>{tab.ready} ready of {tab.total}</small></span>
          </button>
        {/each}
      </div>
      {#each providerTabs as tab (tab.provider)}
        <div class="provider-panel" role="tabpanel" id={`${tabId}-panel-${tab.provider}`} aria-labelledby={`${tabId}-tab-${tab.provider}`} hidden={providerTab.provider !== tab.provider} tabindex="0" data-testid="provider-panel" data-provider={tab.provider}>
        {#if providerTab.provider === tab.provider}
          <button class="btn ghost sm compact-entity compact-back" type="button" onclick={() => focus(`${tabId}-choose-provider`)}>Back to provider picker</button>
          {#if providerPage === "accounts"}
          {#if tab.provider === "anthropic" && policy}
          <SettingsSection title="Usage">
            <SettingsRow id="claude-usage-checks" title="Check Claude usage in the background">{#snippet description()}One machine reads each Claude subscription’s usage about once a minute and shares it with your authorized machines. When off, Claude accounts show no usage unless another machine still checks them.{/snippet}{#snippet preference()}{#if !fleetPolicy}<small>All machines: {view?.fleet_policy.background_usage_polling ? "On" : "Off"}</small>{/if}{#if overridden.has("background_usage_polling")}<button class="reset" type="button" disabled={fieldDisabled("background_usage_polling")} onclick={() => void edit("background_usage_polling", null, "inherit")}>Use fleet default</button>{/if}{/snippet}{#snippet control({ id })}<input {id} type="checkbox" role="switch" aria-label="Check Claude usage in the background" checked={policy.background_usage_polling} disabled={fieldDisabled("background_usage_polling")} onchange={event => void edit("background_usage_polling", event.currentTarget.checked)} />{/snippet}</SettingsRow>
          </SettingsSection>
          {/if}
          <SettingsSection title={`${tab.label} accounts`}>{#snippet headerAction()}<span class="count">{providerAccounts.length} account{providerAccounts.length === 1 ? "" : "s"}</span>{/snippet}
          {#each providerAccounts as account (account.id)}
      {@const state = status(account)}
      {@const enabled = policy?.accounts[account.id]?.enabled ?? account.enabled}
      {@const field = accountField(account.id, "enabled")}
      {@const observedOn = accountObservations.get(account.id)?.machine ?? machineId}
      {@const observedAt = Math.max(0, account.rate_limit?.observed_ms ?? 0, ...account.quota.map(window => window.observed_ms), ...(account.credits?.map(balance => balance.observed_ms) ?? []))}
      <div class="account" class:repair-target={repair?.account === account.id} data-testid="settings-account">
        <div class="account-head">
          <ProviderMark provider={markFor({ kind: account.kind === "subscription" ? "product" : "vendor", provider: account.provider }) ?? account.provider} label={account.provider_label} size={26} />
          <div class="who"><strong>{account.label}</strong><small><span data-testid="account-tier">{accountPlanLabel(account.plan, account.kind)}</span> · {account.synced.kind === "from_machine" ? `Shared from ${account.synced.name}` : account.synced.kind === "this_machine_only" ? "Not shared" : "Shared with authorized machines"}</small><small>Observed on {store.machineLabel?.(observedOn) ?? scope.label}</small></div>
          <StatusChip tone={state.tone} label={state.text} />
          {#if policy?.schedule === "your_order" && ranks.has(account.id)}<button class="rank" type="button" aria-label={`#${ranks.get(account.id)} overall, open account selection`} onclick={openPolicy}>#{ranks.get(account.id)} overall</button>{/if}
        </div>
        {#if retired(account)}<p class="note">This retired account is kept for reference. Subscription sign-in and reconnect are no longer available. Add a supported account to continue.</p>
        {:else}
        <div class="account-controls"><label class="check"><input type="checkbox" role="switch" aria-label={`Use account ${account.label}`} checked={enabled} disabled={accountRuleDisabled(account, field)} onchange={event => void edit(field, event.currentTarget.checked)} />{fleetPolicy ? "Allowed by fleet default" : `Allowed on ${policyMachineLabel}`}</label>
          {#if !fleetPolicy}<span class="inheritance">All machines: {view?.fleet_policy.accounts[account.id]?.enabled === false ? "Disabled" : "Enabled"}</span>{#if overridden.has(field)}<button class="reset" type="button" disabled={accountRuleDisabled(account, field)} onclick={() => void edit(field, null, "inherit")}>Use fleet default</button>{/if}{/if}
          {#if canReconnect(account)}
            <button id={`${tabId}-repair-${account.id}`} class="btn ghost sm" type="button" onclick={() => reconnect(account)}>Reconnect</button>
          {/if}
          <details class="account-more"><summary>Manage</summary><div class="account-options">
            {#if account.synced.kind === "from_machine"}<p>Shared from {account.synced.name}. Change credential sharing on that machine.</p>
            {:else}<button class="btn ghost sm" type="button" disabled={saving || !store.isConnected(observedOn)} onclick={() => void shareAccount(account, (pendingSharing[account.id] ?? account.synced.kind === "everywhere") ? "this_machine" : "fleet")}>{(pendingSharing[account.id] ?? account.synced.kind === "everywhere") ? "Stop sharing credentials" : "Share credentials…"}</button>{/if}
          </div></details>
        </div>
        {/if}
        {#if account.kind === "subscription"}
          {@const priceField = accountField(account.id, "monthly_plan_usd")}
          <div class="account-controls plan-cost" data-testid="monthly-plan-cost">
            <label>Monthly plan cost (USD)<input class="input" type="number" min="0" step="any" inputmode="decimal" aria-label={`Monthly plan cost (USD) for ${account.label}`} placeholder="Not set" value={policy?.accounts[account.id]?.monthly_plan_usd ?? ""} disabled={retired(account) || accountRuleDisabled(account, priceField)} onchange={event => void savePlanCost(priceField, event.currentTarget)} /></label>
            {#if !fleetPolicy}<span class="inheritance">All machines: {view?.fleet_policy.accounts[account.id]?.monthly_plan_usd == null ? "Not set" : `$${view.fleet_policy.accounts[account.id]!.monthly_plan_usd!.toLocaleString()} USD`}</span>{#if overridden.has(priceField) && !retired(account)}<button class="reset" type="button" disabled={accountRuleDisabled(account, priceField)} onclick={() => void edit(priceField, null, "inherit")}>Use fleet default</button>{/if}{/if}
          </div>
        {/if}
        {#if claudeSubscription(account.provider, account.kind)}
          {@const checksOff = usageChecksOff(account.provider, account.kind, account.quota, gatewayFor(observedOn).policy?.policy.background_usage_polling)}
          <div class="account-meters"><RateLimitStatus rateLimit={account.rate_limit} hasWindows={account.quota.length > 0} {now} /><QuotaWindows windows={account.quota} {now} empty={!account.rate_limit && !checksOff} />{#if checksOff}<UsageChecksOff machineId={observedOn} />{/if}</div>
          {#if usageLimited(account.rate_limit, now) || account.status.status === "limit_reached"}<CheckNow machineId={observedOn} accountId={account.id} label={account.label} />{/if}
        {:else if account.kind === "subscription" || account.quota.length || account.credits?.length}
          <div class="account-meters" class:has-both={account.quota.length > 0 && (account.credits?.length ?? 0) > 0}>
            {#if account.quota.length || !account.credits?.length}<QuotaWindows windows={account.quota} {now} />{/if}
            {#if account.credits?.length}<CreditBalances credits={account.credits} {now} />{/if}
          </div>
        {/if}
        {#if observedAt > 0}<p class="usage-observed">Usage observed {relativeTime(observedAt, now)}</p>{/if}
      </div>
          {/each}
          </SettingsSection>
          {:else if policy}
      <SettingsSection id="provider-models" title={`${tab.label} models`} description={`Catalog reported by ${policyMachineLabel}.`} variant="plain">{#snippet headerAction()}<span class="count">{providerModels.length} discovered</span>{/snippet}
      {#each providerFamilies as family (family)}
        <EffortAvailability {policy} fleetPolicy={view!.fleet_policy} selector={familySelector(family, "*")} label={`${tab.label} effort levels${providerFamilies.length > 1 ? ` · ${family}` : ""}`} description="Applies to this provider’s models. Levels disabled for all models remain unavailable here." fleet={fleetPolicy} {overridden} disabled={fieldDisabled(modelField(familySelector(family, "*")))} onsave={(field, rule) => edit(field, rule)} onreset={field => edit(field, null, "inherit")} />
      {/each}
      <div class="catalog-toolbar"><input class="input search" type="search" bind:value={search} aria-label={`Search ${tab.label} models`} placeholder="Search models…" /><select use:styledSelect class="select" bind:value={filter} aria-label={`${tab.label} model availability filter`}><option value="all">All discovered</option><option value="enabled">Enabled</option><option value="disabled">Disabled / unavailable</option><option value="favorites">Favorites</option><option value="picker_hidden">Hidden from device picker</option></select></div>
      <SettingsGroup>{#each displayed.slice(0, limit) as model (model.id)}
        {@const ids = deviceIds(model.id)}
        {@const favorite = policy.favorite_models?.[model.id] ?? false}
        {@const field = favoriteField(model.id)}
        {@const sources = providerSources(model)}
        {@const providerEnabled = sources.some(source => source.available)}
        {@const providerDisabled = !sources.some(source => source.enabled)}
        {@const providerStatus = providerEnabled ? "Ready" : providerDisabled ? "Disabled" : "Unavailable"}
        {@const providerReason = sources.find(source => source.enabled && source.unavailable_reason)?.unavailable_reason ?? providerStatus}
        <details class="model" data-testid="provider-model" data-model={model.id} open={expandedModel === model.id} ontoggle={event => {
          if (event.currentTarget.open) expandedModel = model.id;
          else if (expandedModel === model.id) expandedModel = null;
        }}>
          <summary>
            <span class="model-name"><strong>{model.name}</strong><small>{model.context ? `${compactNumber(model.context)} context` : "Context unknown"}{model.reasoning_levels.length ? " · Thinking" : ""}{model.modalities.includes("image") ? " · Images" : ""}</small></span>
            <small>{!pickerReady ? "Picker visibility not loaded" : !ids.length ? "Not in device picker" : ids.every(id => prefs.isHidden(pickerProfile, id)) ? "Hidden from picker" : "Shown in picker"}</small>
            <StatusChip tone={providerEnabled ? "ok" : providerDisabled ? "muted" : "warn"} label={providerStatus} detail={providerDisabled ? providerStatus : providerReason} />
            <button class="icon-btn favorite" class:active={favorite} type="button" aria-label={`Favorite ${model.name}`} aria-pressed={favorite} data-testid="model-favorite" data-tooltip={`${favorite ? "Remove favorite" : "Favorite"} · ${fleetPolicy ? "All machines" : scope.label}`} disabled={fieldDisabled(field)} onclick={event => { event.preventDefault(); event.stopPropagation(); void edit(field, !favorite); }}><Icon name={favorite ? "star-filled" : "star"} size={15} /></button>
          </summary>
          {#if expandedModel === model.id}
          <div class="model-body">
            <div class="model-favorite" data-testid="model-favorite-scope">
              <span>{fleetPolicy ? "Favorite on all machines" : "Favorite on this machine"}: {favorite ? "Favorite" : "Not favorite"}</span>
              {#if !fleetPolicy}<span class="inheritance">All machines: {view?.fleet_policy.favorite_models?.[model.id] ? "Favorite" : "Not favorite"}</span>{#if overridden.has(field)}<button class="reset" type="button" disabled={fieldDisabled(field)} onclick={() => void edit(field, null, "inherit")}>Use fleet default</button>{/if}{/if}
            </div>
            {#if model.status?.startsWith("Not available")}<p class="note" data-testid="model-unavailable-reason">{model.status}</p>{/if}
            <div class="metadata"><span class="mono">{model.id}</span><span>{model.modalities.length ? model.modalities.join(", ") : "Modalities unknown"}</span>{#if model.reasoning_levels.length}<span>Supported effort: {model.reasoning_levels.map(level => EFFORT_LABEL[level] ?? level).join(", ")}</span>{/if}{#if model.stale}<span>Discovery needs refresh</span>{/if}</div>
            <ModelDetails {model} {sources} />
            <ContextControls {policy} fleetPolicy={view!.fleet_policy} {model} fleet={fleetPolicy} {overridden} disabled={fieldDisabled} onsave={(field, enabled) => edit(field, enabled)} onreset={field => edit(field, null, "inherit")} />
            {#each [...new Set(sources.map(source => source.provider))] as family (family)}
              {@const selector = familySelector(family, model.id)}
              {@const familyField = modelField(selector)}
              <div class="source-family"><label class="check"><input type="checkbox" role="switch" checked={!policy.models[selector]?.hidden} disabled={fieldDisabled(familyField) || modelBlocked(policy, model.id)} aria-label={`Use ${model.id} from ${providerTab?.label}`} onchange={event => void setModel(selector, event.currentTarget.checked)} /><strong>Enable for {providerTab?.label}</strong></label>{#if !fleetPolicy}<span class="inheritance">All machines: {modelBlocked(view!.fleet_policy, model.id, family) ? "Disabled" : "Enabled"}</span>{#if overridden.has(familyField)}<button class="reset" type="button" disabled={fieldDisabled(familyField)} onclick={() => void edit(familyField, null, "inherit")}>Use fleet default</button>{/if}{/if}</div>
              {#if modelBlocked(policy, model.id)}<p class="note">Disabled by an all-model rule above.</p>{/if}
              <EffortAvailability {policy} fleetPolicy={view!.fleet_policy} {selector} label={`${model.name} effort levels`} description={`Supported levels for this model from ${tab.label}. All-model and provider restrictions apply first.`} supported={model.reasoning_levels} aliases={[model.id]} fleet={fleetPolicy} {overridden} disabled={fieldDisabled(familyField)} compact onsave={(field, rule) => edit(field, rule)} onreset={field => edit(field, null, "inherit")} />
              {#each sources.filter(source => source.provider === family) as source (source.account_id)}
                {@const sourceRule = sourceSelector(source.account_id, model.id)}
                {@const sourceField = modelField(sourceRule)}
                <div class="source"><label class="check"><input type="checkbox" role="switch" aria-label={`Use ${model.id} via ${source.label}`} checked={!policy.models[sourceRule]?.hidden} disabled={fieldDisabled(sourceField) || modelBlocked(policy, model.id, family)} onchange={event => void setModel(sourceRule, event.currentTarget.checked)} /><span>{source.label}<small>{source.available ? "Available" : !source.enabled ? "Disabled" : source.unavailable_reason ?? "Unavailable"}</small></span></label>{#if !fleetPolicy}<span class="inheritance">All machines: {modelBlocked(view!.fleet_policy, model.id, family, source.account_id) ? "Disabled" : "Enabled"}</span>{#if overridden.has(sourceField)}<button class="reset" type="button" disabled={fieldDisabled(sourceField)} onclick={() => void edit(sourceField, null, "inherit")}>Use fleet default</button>{/if}{/if}</div>
              {/each}
              <ModelMetadata rule={policy.models[selector]} disabled={fieldDisabled(familyField)} onsave={rule => edit(familyField, rule)} />
            {/each}
            <details class="picker">
              <summary>Device picker</summary>
              <p class="note">These preferences apply to the {pickerProfile} profile on this device. They do not change routing.</p>
              <div class="picker-controls">
                <label class="check"><input type="checkbox" role="switch" aria-label={`Show ${model.name} in the device picker`} checked={ids.length > 0 && !ids.every(id => prefs.isHidden(pickerProfile, id))} disabled={!pickerReady || !ids.length} onchange={event => prefs.setHidden(pickerProfile, ids, !event.currentTarget.checked)} />Show in this device’s picker</label>
              </div>
              {#if prefs.sort === "custom" && ids.length}<div class="order"><button class="btn ghost sm" type="button" disabled={!pickerReady || editablePicker[0]?.id === ids[0]} aria-label={`Move ${model.name} up in device picker`} onclick={() => prefs.move(pickerProfile, editablePicker, ids[0]!, -1)}>Move earlier</button><button class="btn ghost sm" type="button" disabled={!pickerReady || editablePicker.at(-1)?.id === ids[0]} aria-label={`Move ${model.name} down in device picker`} onclick={() => prefs.move(pickerProfile, editablePicker, ids[0]!, 1)}>Move later</button></div>{/if}
            </details>
          </div>
          {/if}
        </details>
      {:else}<SettingsEmpty icon="search" title={providerModels.length ? "No models match this view. Choose All discovered to manage disabled models." : `No models discovered for ${providerTab?.label ?? "this provider"} yet. Refresh after connecting an account.`} />{/each}</SettingsGroup>
      {#if displayed.length > limit}<button class="btn ghost sm" onclick={() => limit += 30}>Show more models ({displayed.length - limit} remaining)</button>{/if}
      </SettingsSection>
      <SettingsSection id="device-picker" title="Device picker order" description={`For the ${pickerProfile} profile on this device. Picker changes do not affect routing.`} device>
        <SettingsRow title="Sort models">{#snippet control({ id })}<select {id} use:styledSelect class="select" value={prefs.sort} onchange={event => prefs.setSort(event.currentTarget.value as ModelSort)}>{#each MODEL_SORTS as sort}<option value={sort}>{SORT_LABEL[sort]}</option>{/each}</select>{/snippet}</SettingsRow>
        <SettingsRow title="Custom order and hidden models" labelled={false}>{#snippet control()}<button class="btn ghost sm" type="button" disabled={!pickerReady} onclick={() => prefs.resetOrder(pickerProfile)}>Reset custom order</button><button class="btn ghost sm" type="button" disabled={!pickerReady} onclick={() => prefs.setHidden(pickerProfile, prefs.hidden[pickerProfile] ?? [], false)}>Show all in device picker</button>{/snippet}</SettingsRow>
      </SettingsSection>
          {/if}
        {/if}
        </div>
      {/each}
      </div>
    {/if}
    </SettingsSection>

    {#if providerPage === "accounts" && accountObservations.size}
      <SettingsSection id="models-danger" title="Danger">
        {#each accountObservations.values() as { account, machine } (account.id)}
          <SettingsRow title={`Remove ${account.label}`} description={`${account.provider_label} · observed on ${store.machineLabel(machine)}`} tone="danger" labelled={false}>
            {#snippet control()}
              <button class="btn danger sm" type="button" disabled={saving} onclick={() => void removeAccount(account, false)}>Remove on {store.machineLabel(machine)}</button>
              {#if account.synced.kind === "everywhere"}<button class="btn danger sm" type="button" disabled={saving} onclick={() => void removeAccount(account, true)}>Remove from all machines</button>{/if}
            {/snippet}
          </SettingsRow>
        {/each}
      </SettingsSection>
    {/if}
    {/if}
  {/if}
</div>
{#if adding}{#key reconnectAccount ? reconnectMachine : "add"}<AddAccountDialog machineId={reconnectAccount ? reconnectMachine : machineId} {reconnectAccount} chooseMachine={!reconnectAccount} onruntime={openRuntime} onclose={() => { adding = false; reconnectAccount = null; void load(); }} />{/key}{/if}

<style>
  .gateway { display: flex; flex-direction: column; gap: 32px; min-width: 0; font-size: var(--fs-sm); color: var(--text); }
  .count { color: var(--muted); font-size: var(--fs-xs); }
  .entity-browser { display: grid; grid-template-columns: minmax(148px, .29fr) minmax(0, 1fr); align-items: start; gap: 16px; }
  .view-switch { display: flex; flex-wrap: wrap; gap: 8px; padding: 0 16px; }
  .view-switch button[aria-pressed="true"] { color: var(--accent); border-color: var(--accent); }
  .entity-list, .provider-tabs { display: flex; flex-direction: column; gap: 2px; min-width: 0; max-width: 100%; padding: 0 0 8px; }
  .entity-list button, .provider-tab { display: flex; align-items: center; gap: 8px; min-height: 40px; padding: 8px 12px; border: 0; border-inline-start: 2px solid transparent; border-radius: var(--radius); background: transparent; color: var(--text-2); font-size: var(--fs-sm); text-align: start; }
  .provider-tab strong { font-weight: 500; }
  .entity-list button:hover, .provider-tab:hover { background: var(--panel-hover); }
  .entity-list button[aria-pressed="true"], .provider-tab.active { color: var(--text); border-inline-start-color: var(--accent); background: var(--panel); }
  .provider-panel { display: flex; flex-direction: column; gap: 16px; min-width: 0; } .provider-panel[hidden] { display: none; }
  .rules-scope { padding: 8px 16px; }
  .repair-target { outline: 1px solid var(--accent); outline-offset: -1px; }
  small { display: block; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .note { margin: 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }
  .reset { display: block; padding: 0; border: 0; background: none; color: var(--accent); font-size: var(--fs-xs); margin-top: 5px; text-align: left; }
  summary { cursor: pointer; font-size: var(--fs-sm); font-weight: 500; } summary > span:not(.model-name):not(:global(.status-chip)) { color: var(--muted); font-size: var(--fs-xs); font-weight: 400; }
  label:not(.check) { display: flex; flex-direction: column; gap: 6px; font-size: var(--fs-xs); color: var(--muted); }
  .select { min-height: 32px; height: 32px; font-size: var(--fs-sm); max-width: 100%; } .input { min-height: 32px; font-size: var(--fs-sm); }
  .trigger-options { display: flex; flex-direction: column; flex-shrink: 0; gap: 6px; } .check { display: flex; align-items: center; min-width: 0; min-height: 28px; gap: 8px; font-size: var(--fs-xs); line-height: 1.5; color: var(--text); overflow-wrap: anywhere; cursor: pointer; }
  .catalog-toolbar { display: flex; gap: 12px; } .search { flex: 1; min-width: 0; } .catalog-toolbar select, .catalog-toolbar :global(.styled-select-trigger) { width: auto; font-size: var(--fs-xs); }
  .model > summary { display: flex; align-items: center; gap: 14px; padding: 12px 16px; list-style: none; } .model > summary::-webkit-details-marker { display: none; } .model > summary:hover { background: var(--panel-hover); } .model[open] > summary { border-bottom: 1px solid var(--border); }
  .model-name { display: flex; flex-direction: column; gap: 4px; flex: 1; min-width: 0; } .model-name strong { font-size: var(--fs-md); font-weight: 500; overflow-wrap: anywhere; } .model-body { padding: 0 16px 14px; }
  .model > summary .favorite { width: 32px; height: 32px; flex-shrink: 0; } .model > summary .favorite.active { color: var(--accent); } .model > summary .favorite:disabled { opacity: .6; } .model > summary .favorite:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .model-favorite { display: flex; align-items: center; gap: 8px 12px; flex-wrap: wrap; padding: 12px 0; font-size: var(--fs-xs); color: var(--text); } .model-favorite > span:first-child { flex: 1; } .model-favorite .reset { margin: 0; }
  .metadata { display: flex; flex-wrap: wrap; gap: 8px 16px; font-size: var(--fs-xs); color: var(--muted); padding-bottom: 14px; overflow-wrap: anywhere; }
  .source-family, .source { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; padding: 9px 0; border-top: 1px solid var(--border); } .source-family .check, .source .check { flex: 1; } .source-family strong { font-weight: 500; } .source { padding-left: 20px; } .source .check span { display: flex; flex-direction: column; gap: 2px; } .source .reset, .source-family .reset { margin: 0; }
  .inheritance { font-size: var(--fs-xs); color: var(--muted); } .picker { margin-top: 14px; padding-top: 12px; border-top: 1px solid var(--border); } .picker-controls { display: flex; align-items: center; gap: 16px; flex-wrap: wrap; margin: 14px 0; } .order { display: flex; gap: 8px; margin-top: 10px; }
  .account { padding: 12px 16px; } .account-head { display: flex; align-items: center; gap: 12px; } .who { display: flex; flex-direction: column; gap: 3px; flex: 1; min-width: 0; } .who strong { font-size: var(--fs-md); font-weight: 500; overflow-wrap: anywhere; }
  .account-controls { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; margin: 12px 0 0 40px; } .account-controls > .reset { margin: 0; } .account-more { margin-left: auto; position: relative; } .account-more > summary { font-size: var(--fs-xs); color: var(--muted); } .account-options { padding: 14px 0 0; } .account-options p { font-size: var(--fs-xs); color: var(--muted); line-height: 1.5; }
  .plan-cost .input { width: 140px; }
  .account-meters { display: grid; grid-template-columns: minmax(0, 1fr); gap: 18px; margin: 16px 0 0 40px; padding-top: 14px; border-top: 1px solid var(--border); } .account-meters.has-both { grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); } .who small { overflow-wrap: anywhere; }
  .rank { padding: 4px 8px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel); color: var(--accent); font-size: var(--fs-xs); white-space: nowrap; }
  .icon-btn { display: grid; place-items: center; width: 24px; height: 24px; border: 0; border-radius: var(--radius); background: transparent; color: var(--muted); } .icon-btn:hover:not(:disabled) { background: var(--panel-hover); color: var(--text); } .icon-btn:disabled { opacity: .3; }
  .account-order { padding: 8px 16px; margin: 0; }
  .account-order li { display: grid; grid-template-columns: auto 1fr auto auto; gap: 8px; align-items: center; padding: 6px 0; border-bottom: 1px solid var(--border); }
  .account-order li span { min-width: 0; overflow-wrap: anywhere; }
  .order-note { padding-inline: 16px; }
  .choices { display: flex; flex-wrap: wrap; gap: 8px; }
  .saving { min-height: 1.5em; margin: -24px 0 0; padding: 0 16px; color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; }
  .saving:empty { display: none; }
  .gateway .compact-entity { display: none; }
  .rules-scope :global(.styled-select-trigger) { width: min(100%, 280px); }
  .usage-observed { margin: 8px 16px 0; color: var(--muted); font-size: var(--fs-xs); }
  @media (max-width: 640px) {
    .entity-browser { grid-template-columns: minmax(0, 1fr); gap: 8px; }
    .entity-list, .provider-tabs { display: none; }
    .gateway .compact-entity { display: flex; }
    .compact-entity .select, .rank, .gateway :global(button.btn) { min-height: 44px; }
    .compact-back { justify-self: start; align-self: start; }
    .catalog-toolbar, .model > summary, .account-head { flex-wrap: wrap; }
    .catalog-toolbar .search { flex-basis: 100%; }
    .account-controls, .account-meters { margin-left: 0; }
    .account-meters.has-both { grid-template-columns: minmax(0, 1fr); }
    .who { flex-basis: calc(100% - 40px); }
  }
</style>
