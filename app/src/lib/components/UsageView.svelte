<script lang="ts">
  import { untrack } from "svelte";
  import type { Dimension, RequestPage, UsageBucket, UsageMachines, UsageOverview, UsagePoint, UsageProject, UsageQuery, UsageRow } from "@melonsmasher/noli-contracts";
  import { UiError } from "$lib/api";
  import { store, THIS_DEVICE } from "$lib/store.svelte";
  import { gatewayFor } from "$lib/gateway.svelte";
  import { accountField } from "./gateway/policy-form";
  import { cachedUsage, fillUsage, fleetUsage, rememberUsage } from "$lib/usage-page";
  import { collapseProjectRows, UsageProjectReader } from "$lib/usage-projects";
  import { markFor, modelIdentity, type ProviderMarkName } from "@melonsmasher/noli-presentation/brand";
  import { money, partialCostNote, partialTokenNote, tokens, totalCost, totalTokens, usdOf } from "@melonsmasher/noli-presentation/metrics";
  import { relativeTime } from "$lib/format";
  import UsageChart from "./usage/UsageChart.svelte";
  import UsageProjectIcon from "./usage/UsageProjectIcon.svelte";
  import FleetRibbon, { type RibbonSegment } from "./usage/FleetRibbon.svelte";
  import TokenComposition from "./usage/TokenComposition.svelte";
  import ModelComparison from "./usage/ModelComparison.svelte";
  import CreditBalances from "./gateway/CreditBalances.svelte";
  import ProviderMark, { accountPlanLabel } from "./gateway/ProviderMark.svelte";
  import QuotaWindows from "./gateway/QuotaWindows.svelte";
  import RateLimitStatus from "./gateway/RateLimitStatus.svelte";
  import CheckNow from "./gateway/CheckNow.svelte";
  import UsageChecksOff from "./gateway/UsageChecksOff.svelte";
  import { claudeSubscription, usageChecksOff, usageLimited } from "$lib/rate-limit";
  import { roving } from "$lib/roving";
  import Skeleton from "./loading/Skeleton.svelte";
  import ProgressLine from "./loading/ProgressLine.svelte";
  import StateMessage from "./loading/StateMessage.svelte";

  const PERIODS = [
    { id: "day", label: "24 hours", ms: 86_400_000, bucket: "hour", bucketMs: 3_600_000 },
    { id: "week", label: "7 days", ms: 7 * 86_400_000, bucket: "day", bucketMs: 86_400_000 },
    { id: "month", label: "30 days", ms: 30 * 86_400_000, bucket: "day", bucketMs: 86_400_000 },
    { id: "quarter", label: "90 days", ms: 90 * 86_400_000, bucket: "week", bucketMs: 7 * 86_400_000 },
  ] as const satisfies readonly { id: string; label: string; ms: number; bucket: UsageBucket; bucketMs: number }[];
  // Machines are not a breakdown: the fleet ribbon above splits every page by machine.
  const DIMENSIONS: { id: Dimension; label: string }[] = [
    { id: "model", label: "Models" },
    { id: "project", label: "Projects" },
    { id: "account", label: "Accounts" },
  ];
  // Theme colours, so machine identity follows the user's light or dark theme.
  const MACHINE_COLORS = ["var(--accent)", "var(--info)", "var(--merged)", "var(--ok)", "var(--warn)", "var(--bad)"];
  const TABS = [{ id: "usage", label: "Usage" }, { id: "costs", label: "Costs" }, { id: "comparison", label: "Model comparison" }] as const;
  // The ledger ranks by requests and permits up to 10,000 groups. Fetch once so
  // cost sorting and zero-cost, high-volume usage do not compete for eight slots.
  const BREAKDOWN_LIMIT = 10_000;
  // Claude Code quick picks, as the native client lists them (`claude.mjs`).
  const CLAUDE_CODE_SHORTCUT = /^(?:default|fable|opus|sonnet|haiku|opusplan)(?:\[1m\])?$/;
  const viewId = $props.id();
  let activeTab = $state<(typeof TABS)[number]["id"]>("usage");
  let showAllRows = $state(false);
  let answeredQuery = $state<UsageQuery | null>(null);

  let period = $state<(typeof PERIODS)[number]>(PERIODS[1]);
  let dimension = $state<Dimension>("model");
  let focus = $state<{ key: string; label: string } | null>(null);
  let overview = $state<UsageOverview | null>(null);
  let series = $state<UsagePoint[]>([]);
  let rows = $state<UsageRow[]>([]);
  let projectMetadata = $state.raw<UsageProject[]>([]);
  let projectError = $state("");
  const projectReader = new UsageProjectReader();
  let metadataSelection = "";
  let fleetRows = $state<UsageRow[]>([]);
  let switching = $state(false);
  let comparisonPick = $state<string | null>(null);
  let recent = $state<RequestPage | null>(null);
  let recentError = $state("");
  let recentLoading = $state(false);
  let showRecent = $state(false);
  let loading = $state(true);
  // Parts still on their way after the overview arrived (progressive fill).
  let filling = $state({ series: false, rows: false, fleetRows: false });
  let unavailable = $state(false);
  // Per-section failures of the latest load; the other sections still render.
  let failed = $state<{ overview?: string; series?: string; rows?: string; fleetRows?: string }>({});
  let now = $state(Date.now());

  // Every machine's usage is replicated, so one connected machine answers for the whole fleet.
  const homeId = $derived(store.isConnected(THIS_DEVICE) ? THIS_DEVICE : store.machines.find(view => store.isConnected(view.machine.id))?.machine.id ?? THIS_DEVICE);
  // Usage keys are server IDs. A picked, connected machine answers for itself so its own plan limits show.
  const focusMachine = $derived(focus ? store.machines.find(view => store.servers[view.machine.id]?.info?.server_id === focus!.key && store.isConnected(view.machine.id))?.machine.id ?? null : null);
  const machineId = $derived(focusMachine ?? homeId);
  const connected = $derived(store.isConnected(machineId));
  const connectedMachines = $derived(store.machines.filter(view => store.isConnected(view.machine.id)));
  const comparisonMachine = $derived(comparisonPick && store.isConnected(comparisonPick) ? comparisonPick : homeId);
  const machines = $derived<UsageMachines>(focus ? { scope: "only", machines: [focus.key] } : { scope: "fleet" });
  const selection = $derived(`${machineId}\0${period.id}\0${focus?.key ?? ""}\0${dimension}`);
  const totals = $derived(overview?.totals ?? null);
  const planSavings = $derived(overview?.plan_savings ?? null);
  const hasConsumption = $derived(!!totals && (totals.requests > 0 || totals.attempts > 0));
  // Costs headline: API charges plus plan usage at API prices, never API charges alone (#317).
  const periodCost = $derived(totals ? totalCost(totals) : null);
  const periodCostNote = $derived(periodCost ? partialCostNote(periodCost) : null);
  const periodTokens = $derived(totals ? totalTokens(totals) : null);
  const periodTokenNote = $derived(periodTokens ? partialTokenNote(periodTokens) : null);
  const fleetOrder = $derived([...fleetRows].filter(row => row.totals.requests > 0 || row.totals.attempts > 0)
    .sort((a, b) => (totalTokens(b.totals).value ?? 0) - (totalTokens(a.totals).value ?? 0) || b.totals.requests - a.totals.requests || a.label.localeCompare(b.label)));
  const machineColor = $derived(new Map(fleetOrder.map((row, index) => [row.key, MACHINE_COLORS[index] ?? `color-mix(in srgb, ${MACHINE_COLORS[index % MACHINE_COLORS.length]} 55%, var(--text))`])));
  const fleetTotals = $derived(fleetUsage(fleetOrder));
  // Reuse the answering machine's account stream; never infer a provider from an email.
  const accountIndex = $derived(new Map(dimension === "account" ? gatewayFor(machineId).accounts?.map(account => [account.id, account] as const) : []));
  // Keep ledger keys and totals intact; only the presentation identity changes.
  const breakdownRows = $derived.by<(UsageRow & { icon?: string; mark?: ProviderMarkName | null; detail?: string; tooltip?: string; unresolved?: boolean })[]>(() => {
    if (dimension === "project") return collapseProjectRows(rows, store.projects.flatMap(checkout => {
      const serverId = store.servers[checkout.machineId]?.info?.server_id;
      return serverId ? [{ ...checkout, serverId, machineLabel: store.machineLabel(checkout.machineId) }] : [];
    }), projectMetadata);
    if (dimension !== "model") return rows.map(row => {
      const account = accountIndex.get(row.key);
      return { ...row, mark: account ? accountMark(account.provider, account.kind) : null, detail: row.key ? account?.provider_label || "Provider unavailable" : undefined };
    });
    const named = rows.map(modelRow);
    // Rows are never merged by name: rows that read alike show their ledger key.
    const seen = new Map<string, number>();
    for (const row of named) seen.set(row.label, (seen.get(row.label) ?? 0) + 1);
    return named.map(row => (seen.get(row.label) ?? 0) > 1 ? { ...row, detail: row.key } : row);
  });
  const usageRows = $derived([...breakdownRows].sort((a, b) => b.totals.requests - a.totals.requests || b.totals.attempts - a.totals.attempts || a.label.localeCompare(b.label)));
  // Combined totals are computed once per row rather than once per comparison.
  const costRows = $derived(breakdownRows.map(row => ({ row, cost: usdOf(totalCost(row.totals)) }))
    .sort((a, b) => b.cost - a.cost || b.row.totals.requests - a.row.totals.requests || a.row.label.localeCompare(b.row.label))
    .map(entry => entry.row));
  const visibleRows = $derived((activeTab === "usage" ? usageRows : costRows).slice(0, showAllRows ? breakdownRows.length : 8));
  const tokenMax = $derived(Math.max(1, ...breakdownRows.map(row => totalTokens(row.totals).value ?? 0)));
  const costMax = $derived(Math.max(0.0001, ...breakdownRows.flatMap(row => [usdOf(row.totals.api_charges_usd), usdOf(row.totals.subscription_value_usd)])));
  // Claude extra-usage amounts are never reported by its headers: no credit card.
  const creditAccounts = $derived(overview?.quota.filter(account => account.credits?.length && !claudeSubscription(account.provider, account.kind)) ?? []);
  const chartBucketMs = $derived(period.bucket === "hour" && totals?.interval?.resolution === "day" ? 86_400_000 : period.bucketMs);
  const chartFrom = $derived(totals?.interval?.start_ms ?? answeredQuery?.from_ms ?? 0);
  const chartTo = $derived(totals?.interval?.end_ms ?? answeredQuery?.to_ms ?? 0);
  const quiet = $derived(overview?.freshness.filter(machine => !machine.online) ?? []);
  const dateFormat = $derived(new Intl.DateTimeFormat(undefined, chartBucketMs < 86_400_000 ? { month: "short", day: "numeric", hour: "numeric" } : { month: "short", day: "numeric" }));
  const dateLabel = $derived((ms: number) => dateFormat.format(ms));
  const rangeFormat = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });
  const rangeLabel = $derived(totals?.interval ? `${rangeFormat.format(totals.interval.start_ms)} to ${rangeFormat.format(totals.interval.end_ms)}${totals.interval.resolution === "day" ? ", daily detail" : ""}` : "");
  const whereLabel = $derived(focus ? `on ${focus.label}` : fleetOrder.length > 1 ? `across ${fleetOrder.length} machines` : "");
  const dimensionLabel = $derived(DIMENSIONS.find(item => item.id === dimension)?.label ?? "Models");
  const multi = $derived(fleetOrder.length > 1);
  function latency(ms: number | null | undefined): string { return ms == null ? "—" : `${(ms / 1000).toFixed(1)}s`; }
  /** Subscriptions show their product (Claude, Codex); API keys and other accounts their vendor. */
  function accountMark(provider: string | null | undefined, kind: string | undefined): ProviderMarkName | null {
    return provider ? markFor({ kind: kind === "subscription" ? "product" : "vendor", provider }) : null;
  }
  /**
   * A model row's identity from the server's catalog name and serving providers,
   * the same on every machine. A Claude Code shortcut (`default`, `opus[1m]`)
   * recorded before the gateway resolved it names no model: its target changes
   * over time, so the row stays an honest alias row.
   */
  function modelRow(row: UsageRow): UsageRow & { mark: ProviderMarkName | null; tooltip: string; unresolved?: boolean } {
    if (!row.key) return { ...row, label: "Model not resolved", mark: null, tooltip: "Request failed before a model was chosen", unresolved: true };
    const providers = row.providers ?? [];
    if (CLAUDE_CODE_SHORTCUT.test(row.key) && (!providers.length || providers.includes("anthropic"))) {
      return { ...row, label: `Claude Code ${row.key} (alias)`, mark: markFor({ kind: "model", id: row.key, provider: "anthropic" }),
        tooltip: `Recorded under Claude Code's ${row.key} shortcut; the exact model was not recorded · ${row.key}` };
    }
    // Older servers send no name; their label is the key itself.
    const name = row.name ?? (row.label !== row.key ? row.label : undefined);
    const identity = providers.map(provider => modelIdentity({ id: row.key, name, provider })).find(candidate => candidate.mark)
      ?? modelIdentity({ id: row.key, name });
    // An unknown model keeps its ID and still shows who served it.
    const mark = identity.mark ?? providers.map(provider => markFor({ kind: "vendor", provider })).find(Boolean) ?? null;
    return { ...row, label: identity.full, mark, tooltip: identity.full === row.key ? row.key : `${identity.full} · ${row.key}` };
  }
  function segments(measure: "tokens" | "requests" | "api" | "plan"): RibbonSegment[] {
    return fleetOrder.map(row => {
      const token = totalTokens(row.totals), api = row.totals.api_charges_usd, plan = row.totals.subscription_value_usd;
      const known = (value: { quality: string; usd?: number | null }) => value.quality === "unknown" || value.usd == null ? null : value.usd;
      const [value, text, note] = measure === "tokens" ? [token.quality === "unknown" ? null : token.value ?? null, tokens(token), partialTokenNote(token) ?? partialTokenNote(fleetTotals.tokens)]
        : measure === "requests" ? [row.totals.requests, row.totals.requests.toLocaleString(), null]
        : measure === "api" ? [known(api), money(api), partialCostNote(api)] : [known(plan), money(plan), partialCostNote(plan)];
      return { key: row.key, label: row.label, value, text, note, color: machineColor.get(row.key)! };
    });
  }
  function pick(key: string | null) {
    const row = key ? fleetOrder.find(item => item.key === key) : null;
    focus = row && focus?.key !== row.key ? { key: row.key, label: row.label } : null;
  }

  let refreshSignal: { selection: string; live: number | undefined; availability: string } | undefined;
  let allowanceGeneration = 0;
  let latestQuota: UsageOverview["quota"] = [];
  let pendingQuery: UsageQuery | null = null;
  let latestPlanSavings: UsageOverview["plan_savings"] | null = null;
  // Prices for accounts no Settings page may list. Inputs take the saved
  // price as their default value, so a refreshed overview updates an untouched
  // field but never overwrites typing, including after a failed save.
  let savingPrices = $state<Record<string, true>>({});
  let priceErrors = $state<Record<string, string>>({});
  // Revisioned writes run in order, each with the newest revision known.
  let priceQueue: Promise<void> = Promise.resolve();
  const savedRevisions = new Map<string, number>();
  function savePlanCost(accountId: string, form: HTMLFormElement) {
    const input = form.elements.namedItem("price") as HTMLInputElement;
    if (savingPrices[accountId] || !input.reportValidity()) return;
    // An empty field clears the price.
    const value = input.value.trim() === "" ? null : input.valueAsNumber;
    const machine = machineId, gateway = gatewayFor(machine);
    const { [accountId]: _, ...errors } = priceErrors;
    priceErrors = errors;
    savingPrices = { ...savingPrices, [accountId]: true };
    priceQueue = priceQueue.then(async () => {
      try {
        const expected = Math.max(gateway.policy?.revision ?? -1, savedRevisions.get(machine) ?? -1);
        if (expected < 0) throw new Error("plan prices can't be saved right now");
        const view = await gateway.call({ op: "policy.set", expected, scope: { scope: "fleet" }, edit: { action: "set", field: accountField(accountId, "monthly_plan_usd"), value } });
        savedRevisions.set(machine, view.revision);
      } catch (failure) {
        priceErrors = { ...priceErrors, [accountId]: `Plan cost wasn't saved: ${failure instanceof Error ? failure.message : String(failure)}` };
      } finally {
        const { [accountId]: _, ...rest } = savingPrices;
        savingPrices = rest;
      }
    });
  }

  let shownBase = "";
  $effect(() => { const timer = window.setInterval(() => (now = Date.now()), 60_000); return () => window.clearInterval(timer); });
  $effect(() => {
    const key = selection;
    const base = `${homeId}\0${period.id}`;
    allowanceGeneration++; latestQuota = []; pendingQuery = null;
    recent = null; recentError = ""; recentLoading = false; showAllRows = false;
    if (!connected) {
      shownBase = ""; overview = null; series = []; rows = []; fleetRows = []; answeredQuery = null; switching = false;
      generation++; recentGeneration++; loading = false; unavailable = false; failed = {}; return;
    }
    // A reopened selection shows its last answer at once and refreshes it in
    // place; picking a machine or a breakdown keeps the page on screen too.
    const cached = cachedUsage(key);
    const soft = !!cached || (base === shownBase && untrack(() => overview) !== null);
    shownBase = base;
    if (cached) {
      overview = cached.overview; series = cached.series; rows = cached.rows; fleetRows = cached.fleetRows; answeredQuery = cached.query;
      loading = false; unavailable = false; failed = {};
    } else if (!soft) { overview = null; series = []; rows = []; fleetRows = []; answeredQuery = null; }
    switching = soft;
    const to = Date.now();
    const query: UsageQuery = { from_ms: to - period.ms, to_ms: to, machines };
    // RPC implementations may synchronously inspect stream state; only the
    // explicit selection inputs above should restart the historical query.
    untrack(() => { void load(machineId, query, period.bucket, dimension, key, soft); });
    return () => { generation++; recentGeneration++; };
  });
  // Availability and configured prices do not produce a usage tick. Track
  // stream inputs only, never load()'s output, to avoid refresh loops.
  $effect(() => {
    const key = selection;
    const gateway = connected ? gatewayFor(machineId) : null;
    const live = gateway?.live?.updated_ms;
    const availability = JSON.stringify([
      gateway?.accounts?.map(account => [account.id, account.enabled, account.status.status === "disabled"]),
      Object.entries(gateway?.policy?.policy.accounts ?? {}).map(([id, rule]) => [id, rule?.enabled, rule?.monthly_plan_usd]),
      gateway?.policy?.revision,
      Object.entries(gateway?.policy?.fleet_policy.accounts ?? {}).map(([id, rule]) => [id, rule?.monthly_plan_usd]),
    ]);
    untrack(() => {
      const previous = refreshSignal;
      refreshSignal = { selection: key, live, availability };
      if (!gateway || !previous || previous.selection !== key) return;
      if (previous.live === live && previous.availability === availability) return;
      // Quota cards have no account IDs. Drop the old projection immediately
      // rather than guessing by label; keep all historical consumption visible.
      if (previous.availability !== availability) {
        latestQuota = [];
        if (overview) overview = { ...overview, quota: [] };
      }
      if (previous.live !== live) {
        const to = Date.now();
        void load(machineId, { from_ms: to - period.ms, to_ms: to, machines }, period.bucket, dimension, key, true);
      } else {
        // Policy edits change current allowance, not the answered history range.
        const query = answeredQuery ?? pendingQuery;
        if (query) void loadQuota(machineId, query, key);
      }
    });
  });
  $effect(() => connected ? gatewayFor(machineId).watch() : undefined);

  const showProjectMetadata = $derived(connected && dimension === "project" && activeTab !== "comparison");
  const projectKeys = $derived(JSON.stringify(showProjectMetadata ? [...new Set(rows.map(row => row.key))].sort() : []));
  $effect(() => {
    const key = selection;
    const wanted: string[] = JSON.parse(projectKeys);
    const id = machineId;
    if (metadataSelection !== key || !showProjectMetadata) { projectMetadata = []; metadataSelection = key; }
    projectError = "";
    let live = true;
    if (showProjectMetadata) {
      // The wire shares one invalidation for totals and project metadata. Finish
      // the current pass before one coalesced refresh, including icon-only changes.
      let reading = false, dirty = false;
      async function refresh() {
        dirty = true;
        if (reading) return;
        reading = true;
        try {
          while (live && dirty) {
            dirty = false;
            try {
              const next = await projectReader.read(wanted, keys => gatewayFor(id).call({ op: "usage.projects", keys }), () => live);
              if (next !== null) { projectMetadata = next; projectError = ""; }
            } catch {
              if (live) { projectMetadata = []; projectError = "Project details unavailable. Usage totals are still shown."; }
            }
          }
        } finally { reading = false; }
      }
      $effect(() => { rows; untrack(() => { void refresh(); }); });
    }
    return () => { live = false; };
  });

  let generation = 0;
  let recentGeneration = 0;
  async function load(id: string, query: UsageQuery, bucket: UsageBucket, by: Dimension, key: string, quietly = false) {
    const current = ++generation;
    const allowance = ++allowanceGeneration;
    pendingQuery = query;
    recentGeneration++;
    recentLoading = false;
    if (!quietly) loading = true;
    switching = quietly;
    failed = {};
    const gateway = gatewayFor(id);
    const live = () => current === generation && key === selection && connected;
    // A cold page fills in as answers land; a refresh keeps the old parts until replaced.
    filling = { series: !quietly, rows: !quietly, fleetRows: !quietly };
    try {
      // Each section renders as its own answer lands; one failure leaves the others.
      const page = await fillUsage({
        overview: gateway.call({ op: "usage.overview", query }),
        series: gateway.call({ op: "usage.series", query, bucket }),
        rows: gateway.call({ op: "usage.breakdown", query, by, limit: BREAKDOWN_LIMIT }),
        fleetRows: gateway.call({ op: "usage.breakdown", query: { ...query, machines: { scope: "fleet" } }, by: "machine", limit: BREAKDOWN_LIMIT }),
      }, (part, outcome) => {
        if (!live()) return;
        if (part === "overview") loading = false; else if (part === "series") filling.series = false; else if (part === "rows") filling.rows = false; else filling.fleetRows = false;
        if (!outcome.ok) {
          const failure = outcome.error;
          if (failure instanceof UiError && failure.code === "gateway.unavailable") { unavailable = true; return; }
          // A failed section shows its error, never a stale answer for another query.
          if (part === "overview") overview = null; else if (part === "series") series = []; else if (part === "rows") rows = []; else fleetRows = [];
          failed = { ...failed, [part]: failure instanceof Error ? failure.message : String(failure) };
          return;
        }
        answeredQuery = query;
        if (part === "overview") {
          const next = outcome.value as UsageOverview;
          now = Date.now();
          if (allowance === allowanceGeneration) { latestQuota = next.quota; latestPlanSavings = next.plan_savings; }
          overview = { ...next, quota: latestQuota, plan_savings: latestPlanSavings ?? next.plan_savings }; unavailable = false;
        } else if (part === "series") series = outcome.value as UsagePoint[];
        else if (part === "rows") rows = outcome.value as UsageRow[];
        else fleetRows = outcome.value as UsageRow[];
      });
      if (!live()) return;
      if (page) rememberUsage(key, { ...page, query });
      if (showRecent) void loadRecent(id, query, key, current);
    } finally {
      if (current === generation && key === selection) { loading = false; switching = false; filling = { series: false, rows: false, fleetRows: false }; }
    }
  }

  async function loadQuota(id: string, query: UsageQuery, key: string) {
    const current = generation;
    const allowance = ++allowanceGeneration;
    try {
      const next = await gatewayFor(id).call({ op: "usage.overview", query });
      if (allowance !== allowanceGeneration || current !== generation || key !== selection || !connected) return;
      now = Date.now();
      latestQuota = next.quota;
      latestPlanSavings = next.plan_savings;
      if (overview) overview = { ...overview, quota: latestQuota, plan_savings: next.plan_savings };
    } catch {
      // Cleared cards remain unavailable; a later stream change retries them.
      // Historical usage is still valid and must not disappear with quota.
    }
  }

  // Raw request detail is kept for 90 days; older ranges show totals only.
  async function recentRequests(gateway: ReturnType<typeof gatewayFor>, query: UsageQuery): Promise<RequestPage> {
    try { return await gateway.call({ op: "usage.requests", query, before: null, limit: 30 }); }
    catch (failure) { if (failure instanceof UiError && failure.code === "gateway.usage_detail_expired") return { rows: [] }; throw failure; }
  }

  async function loadRecent(id: string, query: UsageQuery, key: string, current: number) {
    const request = ++recentGeneration;
    recentError = "";
    recentLoading = true;
    try {
      const next = await recentRequests(gatewayFor(id), query);
      if (request !== recentGeneration || current !== generation || key !== selection || !showRecent || !connected) return;
      recent = next;
    } catch (failure) {
      if (request !== recentGeneration || current !== generation || key !== selection || !showRecent || !connected) return;
      recentError = failure instanceof Error ? failure.message : String(failure);
    }
    finally { if (request === recentGeneration) recentLoading = false; }
  }

  function toggleRecent() {
    showRecent = !showRecent;
    recentGeneration++;
    recentError = "";
    recentLoading = false;
    if (showRecent && !recent && connected && !loading) {
      void loadRecent(machineId, answeredQuery ?? { from_ms: Date.now() - period.ms, to_ms: Date.now(), machines }, selection, generation);
    }
  }
</script>

{#snippet loadingRows(label: string)}
  <div class="loading-delay skeleton-rows" aria-busy="true">
    <span class="visually-hidden" role="status">{label}</span>
    {#each [0, 1, 2] as index (index)}
      <div class="skeleton-row"><Skeleton width={index % 2 ? "48%" : "64%"} height="18px" /><Skeleton width="20%" height="18px" /></div>
    {/each}
  </div>
{/snippet}

<div class="usage-view">
<main class="usage-scroll page-body" aria-label="Usage, costs and model comparison">
  <div class="usage-content">
    <header class="page-top">
      <div class="page-nav" role="tablist" aria-label="Metrics pages" use:roving data-testid="usage-main-tabs">
        {#each TABS as tab (tab.id)}
          <button type="button" role="tab" id={`${viewId}-tab-${tab.id}`} aria-controls={`${viewId}-panel-${tab.id}`} aria-selected={activeTab === tab.id} class:active={activeTab === tab.id} onclick={() => activeTab = tab.id}>{tab.label}</button>
        {/each}
      </div>
      {#if activeTab !== "comparison"}
        <div class="segmented periods" role="radiogroup" aria-label="Period" use:roving>
          {#each PERIODS as option (option.id)}
            <button type="button" role="radio" aria-checked={period.id === option.id} class:active={period.id === option.id} onclick={() => period = option}>{option.label}</button>
          {/each}
        </div>
      {/if}
      {#if activeTab !== "comparison" && overview && (switching || filling.series || filling.rows || filling.fleetRows)}<ProgressLine label={`Loading ${activeTab}…`} />{/if}
    </header>

    {#each TABS as tab (tab.id)}
    <div class="main-panel" role="tabpanel" id={`${viewId}-panel-${tab.id}`} aria-labelledby={`${viewId}-tab-${tab.id}`} hidden={activeTab !== tab.id} tabindex="0" data-testid={`${tab.id}-panel`}>
    {#if activeTab === tab.id}
      {#if activeTab === "comparison"}
        {#if connectedMachines.length > 1}
          <div class="machine-chips" role="radiogroup" aria-label="Machine to compare" use:roving>
            {#each connectedMachines as view (view.machine.id)}
              <button type="button" role="radio" class="chip" aria-checked={comparisonMachine === view.machine.id} onclick={() => comparisonPick = view.machine.id}>{view.machine.label}</button>
            {/each}
          </div>
        {/if}
        <ModelComparison machineId={comparisonMachine} />
      {:else if !connected}
        <StateMessage title={store.machines.length ? "Machines offline" : "No machines"} detail={store.machines.length ? "Usage and costs appear when a machine reconnects." : "Connect a machine in Settings to see usage and costs."} />
      {:else if unavailable}
        <StateMessage title="Usage isn't available yet" detail="Noli records usage once a model runs." />
      {:else}
        {@const costs = activeTab === "costs"}
        {@const accounts = costs ? creditAccounts : overview?.quota ?? []}
        {@const where = whereLabel ? ` ${whereLabel}` : ""}
        <section class="hero" aria-labelledby={`${viewId}-${tab.id}-hero`} aria-busy={switching || loading} data-testid="period-consumption">
          {#if totals}
            {@const headline = costs ? money(periodCost!) : !hasConsumption ? `No model usage${where}` : `${tokens(periodTokens!)} tokens${where}`}
            {@const headlineNote = costs ? periodCostNote : periodTokenNote}
            <h2 class="statement" id={`${viewId}-${tab.id}-hero`} data-testid={costs ? "cost-totals" : "usage-totals"} data-tooltip={headlineNote ?? undefined} aria-label={headlineNote ? `${headline}. ${headlineNote}` : undefined}>{headline}</h2>
            <p class="when">{`${costs ? "API charges plus plan usage at API prices in" : "In"} the last ${period.label}${rangeLabel ? `, ${rangeLabel}` : ""}`}</p>
          {:else if failed.overview}
            <h2 class="statement" id={`${viewId}-${tab.id}-hero`}>{costs ? "Costs" : "Usage"}</h2>
            <p class="error" role="alert" data-testid="overview-error">{failed.overview}</p>
          {:else}
            <h2 class="statement" id={`${viewId}-${tab.id}-hero`}>{costs ? "Costs" : "Usage"}</h2>
            <div class="loading-delay hero-skeleton" aria-busy="true"><span class="visually-hidden" role="status">Loading {tab.label.toLowerCase()}…</span><Skeleton width="68%" height="54px" /><Skeleton width="42%" height="14px" /></div>
          {/if}

          {#if !totals || hasConsumption}
            {#if failed.fleetRows}
              <p class="error" role="alert" data-testid="fleet-error">{failed.fleetRows}</p>
            {:else if multi}
              <div class="ribbons">
                {#if costs}
                  <FleetRibbon label={focus ? "Fleet API charges" : "API charges"} total={money(fleetTotals.api)} note={partialCostNote(fleetTotals.api)} segments={segments("api")} picked={focus?.key ?? null} onpick={segment => pick(segment.key)} />
                  <FleetRibbon label={focus ? "Fleet plan usage" : "Plan usage at API prices"} total={money(fleetTotals.plan)} note={partialCostNote(fleetTotals.plan)} segments={segments("plan")} picked={focus?.key ?? null} onpick={segment => pick(segment.key)} />
                {:else}
                  <FleetRibbon label={focus ? "Fleet tokens" : "Tokens"} total={tokens(fleetTotals.tokens)} note={partialTokenNote(fleetTotals.tokens)} segments={segments("tokens")} picked={focus?.key ?? null} onpick={segment => pick(segment.key)} />
                  <FleetRibbon label={focus ? "Fleet requests" : "Requests"} total={fleetTotals.requests.toLocaleString()} segments={segments("requests")} picked={focus?.key ?? null} onpick={segment => pick(segment.key)} />
                {/if}
              </div>
              <div class="machine-chips" role="radiogroup" aria-label="Show usage for" use:roving>
                <button type="button" role="radio" class="chip" aria-checked={!focus} onclick={() => pick(null)}>All machines</button>
                {#each fleetOrder as row (row.key)}
                  {@const chipCost = costs ? totalCost(row.totals) : null}
                  {@const chipTokens = chipCost ? null : totalTokens(row.totals)}
                  {@const chipNote = chipCost ? partialCostNote(chipCost) : partialTokenNote(chipTokens!)}
                  {@const chipText = chipCost ? money(chipCost) : tokens(chipTokens!)}
                  <button type="button" role="radio" class="chip" aria-checked={focus?.key === row.key} style:--machine={machineColor.get(row.key)} data-tooltip={chipNote ?? undefined} aria-label={chipNote ? `${row.label}, ${chipText}. ${chipNote}` : undefined} onclick={() => pick(row.key)}><i></i>{row.label}<span>{chipText}</span></button>
                {/each}
              </div>
            {/if}
          {/if}
          {#if totals && hasConsumption}
            {#if costs}
              {@const planEstimate = planSavings && planSavings.accounts > 0 ? planSavings.api_equivalent_usd : totals.subscription_value_usd}
              {@const planNote = partialCostNote(planEstimate)}
              <dl class="figures">
                <div class="plan"><dt>Plan API-equivalent estimate</dt><dd data-tooltip={planNote ?? undefined} aria-label={planNote ? `${money(planEstimate)}. ${planNote}` : undefined}>{money(planEstimate)}</dd></div>
                {#if planSavings && planSavings.accounts > 0}
                  <div><dt>Plan cost</dt><dd data-testid="plan-period-cost">{planSavings.configured_plan_cost_usd == null ? "—" : money({ usd: planSavings.configured_plan_cost_usd, quality: "reported", completeness: "complete" })}</dd></div>
                  <div class="plan"><dt>Plan value multiplier</dt><dd data-testid="plan-value-multiplier">{planSavings.value_ratio == null ? "—" : `${planSavings.value_ratio.toLocaleString(undefined, { minimumFractionDigits: 1, maximumFractionDigits: 1 })}×`}</dd></div>
                {/if}
              </dl>
              {#if planSavings?.missing_price_accounts.length}<p class="hint" data-testid="missing-plan-price">Set Monthly plan cost (USD) for {planSavings.missing_price_accounts.join(", ")} in Settings → Providers → Accounts. Choose {planSavings.uses_fleet_prices ? "All machines (defaults)" : focus?.label ?? "the machine"} under Routing rules apply to.</p>{/if}
              {#if planSavings?.unlisted_accounts?.length}
                <div class="hint unlisted" data-testid="unlisted-plan-price">
                  <p>These accounts aren't on this machine: their usage came from another machine's sign-in or one since removed, so Settings may not list them. Set their plan cost here for All machines. Enter 0 if the usage was billed under a plan that's already priced; clear it to unset.</p>
                  {#each planSavings.unlisted_accounts as account (account.account_id)}
                    <form onsubmit={event => { event.preventDefault(); savePlanCost(account.account_id, event.currentTarget); }}>
                      <label>{account.label} <small>{account.account_id}</small><input class="input" class:pending={savingPrices[account.account_id]} name="price" type="number" min="0" step="any" inputmode="decimal" placeholder="Not set" defaultValue={account.monthly_plan_usd ?? ""} aria-label={`Monthly plan cost (USD) for ${account.label} (${account.account_id})`} /></label>
                      <button class="btn sm" type="submit">Save</button>
                      {#if priceErrors[account.account_id]}<p class="error" role="alert">{priceErrors[account.account_id]}</p>{/if}
                    </form>
                  {/each}
                </div>
              {/if}
            {:else}
              <dl class="figures">
                <div><dt>Requests</dt><dd>{totals.requests.toLocaleString()}</dd></div>
                <div><dt data-tooltip="Includes retries">Attempts</dt><dd>{totals.attempts.toLocaleString()}</dd></div>
                <div><dt data-tooltip="Failed attempts include retries">Failed</dt><dd class:warn={totals.failures > 0}>{totals.failures.toLocaleString()}</dd></div>
                <div><dt data-tooltip="Median time to first token">First token</dt><dd>{latency(totals.ttft_p50_ms)}</dd></div>
                <div><dt data-tooltip="Median attempt latency">Latency</dt><dd>{latency(totals.latency_p50_ms)}</dd></div>
              </dl>
            {/if}
          {:else if totals}
            <p class="hint" data-testid="empty-consumption">{costs ? "Charges appear after a thread or background task calls a model." : "Tokens and requests appear after a thread or background task calls a model."}</p>
          {/if}
        </section>

        <div class="page-grid">
          {#if !totals || hasConsumption}
            <div class="detail">
              <section class="block" aria-busy={filling.series || switching} aria-labelledby={`${viewId}-${tab.id}-trend-title`} data-testid="usage-trend">
                <header class="block-head"><h2 id={`${viewId}-${tab.id}-trend-title`}>{costs ? "Spend over time" : "Usage over time"}</h2></header>
                {#if failed.series}<p class="error" role="alert">{failed.series}</p>
                {:else if filling.series && !series.length}<div class="loading-delay chart-skeleton" aria-busy="true"><span class="visually-hidden" role="status">Loading usage over time…</span><Skeleton height="110px" /></div>
                {:else}<UsageChart points={series} bucketMs={chartBucketMs} fromMs={chartFrom} toMs={chartTo} label={dateLabel} mode={costs ? "costs" : "usage"} />{/if}
              </section>
              {#if !costs && totals}<TokenComposition {totals} />{/if}

              <section class="block breakdown" aria-labelledby={`${viewId}-${tab.id}-breakdown-title`}>
                <header class="block-head split">
                  <div>
                    <h2 id={`${viewId}-${tab.id}-breakdown-title`}>By {dimensionLabel.toLowerCase()}</h2>
                    <p>{costs ? "Sorted by API charges plus plan usage at API prices." : "Sorted by requests. Bars show tokens."}</p>
                  </div>
                  <div class="segmented" role="tablist" aria-label="Break down by" use:roving>
                    {#each DIMENSIONS as item (item.id)}
                      <button type="button" role="tab" id={`${viewId}-${tab.id}-dimension-${item.id}`} aria-controls={`${viewId}-${tab.id}-breakdown-panel`} aria-selected={dimension === item.id} class:active={dimension === item.id} onclick={() => dimension = item.id}>{item.label}</button>
                    {/each}
                  </div>
                </header>
                <div class="breakdown-panel" role="tabpanel" id={`${viewId}-${tab.id}-breakdown-panel`} aria-labelledby={`${viewId}-${tab.id}-dimension-${dimension}`} tabindex="0">
                  <div class="row row-heading" aria-hidden="true"><span>{dimensionLabel}</span><span>{costs ? "Charges and plan value" : "Tokens"}</span><span>{costs ? "API charges" : "Tokens"}</span><span>{costs ? "At API prices" : "Requests"}</span></div>
                  {#if failed.rows}<p class="error" role="alert" data-testid="breakdown-error">{failed.rows}</p>{/if}
                  <ol class="rows" data-testid={`${tab.id}-breakdown`}>
                    {#each visibleRows as row (row.key)}
                      {@const token = totalTokens(row.totals)}
                      {@const api = row.totals.api_charges_usd}
                      {@const plan = row.totals.subscription_value_usd}
                      {@const rowNote = costs ? partialCostNote(api, plan) : partialTokenNote(token)}
                      {@const identityLabel = row.detail ? `${row.label}, ${row.detail}` : row.label}
                      <li>
                        <div class="row" role="group" aria-label={`${identityLabel}: ${costs ? `${money(api)} API charges, ${money(plan)} plan usage at API prices` : `${tokens(token)} tokens, ${row.totals.requests} requests, ${row.totals.attempts} attempts`}${rowNote ? `. ${rowNote}` : ""}`}>
                          <span class="row-identity" data-tooltip={row.tooltip ?? identityLabel}>
                            {#if dimension === "project"}
                              <UsageProjectIcon src={row.icon} label={row.label} identity={row.key} />
                            {:else if row.mark}
                              <!-- Model marks are decorative; the name and tooltip identify the row. -->
                              <ProviderMark provider={row.mark} label={dimension === "model" ? undefined : row.detail} size={22} />
                            {/if}
                            <span class="row-name"><span class="name" class:unresolved={row.unresolved}>{row.label}</span>{#if row.detail}<span class="row-provider">{row.detail}</span>{/if}</span>
                          </span>
                          {#if costs}
                            <span class="cost-bars" aria-hidden="true"><span class="bar" class:unknown={api.quality === "unknown" || api.usd == null || api.usd === 0 && api.completeness !== "complete"}><i class="api-bar" class:approximate={api.completeness !== "complete" || api.quality === "partial" || api.quality === "estimated"} style:width={`${usdOf(api) / costMax * 100}%`}></i></span><span class="bar" class:unknown={plan.quality === "unknown" || plan.usd == null || plan.usd === 0 && plan.completeness !== "complete"}><i class="plan-bar" class:approximate={plan.completeness !== "complete" || plan.quality === "partial" || plan.quality === "estimated"} style:width={`${usdOf(plan) / costMax * 100}%`}></i></span></span>
                            <span class="amount" data-tooltip={partialCostNote(api) ?? undefined}>{money(api)}</span><span class="amount plan-amount" data-tooltip={partialCostNote(plan) ?? undefined}>{money(plan)}</span>
                          {:else}
                            <span class="bar" class:unknown={token.quality === "unknown" || token.value == null} aria-hidden="true"><i class="api-bar" class:approximate={token.completeness !== "complete" || token.quality === "partial" || token.quality === "estimated"} style:width={`${token.quality === "unknown" ? 0 : (token.value ?? 0) / tokenMax * 100}%`}></i></span>
                            <span class="amount" data-tooltip={rowNote ?? undefined}>{tokens(token)}</span><span class="amount row-stat">{row.totals.requests.toLocaleString()}<small>{row.totals.attempts} attempts</small></span>
                          {/if}
                        </div>
                      </li>
                    {:else}{#if !failed.rows}<li class="muted none">{#if filling.rows}{@render loadingRows(`Loading ${dimensionLabel.toLowerCase()}…`)}{:else}Nothing recorded for this period.{/if}</li>{/if}{/each}
                  </ol>
                  {#if costs}<p class="legend"><span><i class="swatch api-bar"></i>API charges</span>{" "}<span><i class="swatch plan-bar"></i>Plan usage at API prices</span></p>{/if}
                  {#if breakdownRows.length > 8}<button class="disclosure show-rows" type="button" aria-expanded={showAllRows} onclick={() => showAllRows = !showAllRows}>{showAllRows ? "Show top 8" : `Show all ${breakdownRows.length.toLocaleString()} ${dimensionLabel.toLowerCase()}`}</button>{/if}
                  {#if rows.length >= BREAKDOWN_LIMIT}<p class="fresh">Top {BREAKDOWN_LIMIT.toLocaleString()} groups shown; totals include everything.</p>{/if}
                  {#if dimension === "project" && projectError}<p class="fresh" role="status">{projectError}</p>{/if}
                </div>
              </section>

              <section class="block recent">
                {#if showRecent && recent && recentLoading}<ProgressLine label="Loading requests…" />{/if}
                <button class="disclosure" type="button" aria-expanded={showRecent} aria-controls={`${viewId}-${tab.id}-recent`} onclick={toggleRecent} data-testid="recent-requests-toggle">{costs ? "Recent charges" : "Recent requests"}</button>
                <div id={`${viewId}-${tab.id}-recent`} hidden={!showRecent}>
                  {#if showRecent}
                    {#if recentError}<p class="error" role="alert">{recentError}</p>
                    {:else if !recent}{@render loadingRows("Loading requests…")}
                    {:else}
                      <p class="recent-note">Latest {recent.rows.length} requests. Details are kept for 90 days.</p>
                      <ol class="requests" class:cost-requests={costs} data-testid={`${tab.id}-recent-requests`}>
                        {#each recent.rows as request, index (index)}
                          <li>
                            <time datetime={new Date(request.at_ms).toISOString()}>{relativeTime(request.at_ms, now)}</time>
                            <span class="request-identity"><span class="what" data-tooltip={request.thread_label ?? request.component_label ?? "Request"}>{request.thread_label ?? request.component_label ?? "Request"}</span><span class="model">{request.model_label}</span><span class="via">{request.account_label}{multi && !focus ? `, ${request.machine_label}` : ""}</span></span>
                            {#if costs}
                              {@const apiNote = partialCostNote(request.totals.api_charges_usd)}
                              {@const planNote = partialCostNote(request.totals.subscription_value_usd)}
                              <span class="request-stat" data-tooltip={apiNote ?? undefined}>{money(request.totals.api_charges_usd)}<small>API charges</small>{#if apiNote}<span class="visually-hidden">. {apiNote}</span>{/if}</span>
                              <span class="request-stat plan-amount" data-tooltip={planNote ?? undefined}>{money(request.totals.subscription_value_usd)}<small>at API prices</small>{#if planNote}<span class="visually-hidden">. {planNote}</span>{/if}</span>
                            {:else}
                              {@const requestTokens = totalTokens(request.totals)}
                              {@const tokenNote = partialTokenNote(requestTokens)}
                              <span class="request-stat" data-tooltip={tokenNote ?? undefined}>{tokens(requestTokens)}<small>tokens</small>{#if tokenNote}<span class="visually-hidden">. {tokenNote}</span>{/if}</span>
                              <span class="request-stat">{request.totals.requests.toLocaleString()}<small>requests</small></span>
                              <span class="request-stat" data-tooltip={`Median first token: ${latency(request.totals.ttft_p50_ms)}`}>{latency(request.totals.latency_p50_ms)}<small>median latency</small></span>
                              <span class="request-status" class:warn={request.totals.failures > 0}>{request.status_label}{#if request.totals.failures > 0}<small>{request.totals.failures} failed attempts</small>{/if}</span>
                            {/if}
                            {#if request.attempts.length > 1}<span class="retry" data-tooltip={request.attempts.map(attempt => `${attempt.account_label}: ${attempt.status_label}`).join("\n")}>{request.attempts.length} tries</span>{/if}
                          </li>
                        {:else}<li class="muted">No request detail for this period.</li>{/each}
                      </ol>
                    {/if}
                  {/if}
                </div>
              </section>
            </div>
          {/if}

          <aside class="now" aria-labelledby={`${viewId}-${tab.id}-now-title`} data-testid={costs ? "current-provider-credits" : "current-provider-usage"}>
            <header class="block-head">
              <h2 id={`${viewId}-${tab.id}-now-title`}>{costs ? "Credits" : "Plan usage"}</h2>
              {#if multi && !(focus && !focusMachine)}<p>{store.machineLabel(machineId)}</p>{/if}
            </header>
            {#if focus && !focusMachine}
              <p class="provider-unknown">{focus.label} isn't connected, so its {costs ? "credits" : "plan limits"} can't be read right now.</p>
            {:else if !overview}
              {#if failed.overview}<p class="provider-unknown">{costs ? "Credits" : "Plan limits"} can't be read right now.</p>{:else}{@render loadingRows(`Loading ${costs ? "credits" : "plan limits"}…`)}{/if}
            {:else if accounts.length}
              <ul class="accounts">
                {#each accounts as account, index (index)}
                  <li>
                    <article class="plan" data-testid={costs ? undefined : "quota-account"} aria-label={`${account.provider_label}, ${account.account_label}`}>
                      <header class="plan-head">
                        <ProviderMark provider={accountMark(account.provider, account.kind) ?? undefined} label={account.provider_label} size={26} />
                        <div class="plan-identity"><strong>{account.account_label}</strong><span class="plan-tier" data-testid={costs ? undefined : "account-tier"} data-tooltip={costs ? undefined : account.plan ? `Tier: ${account.plan}` : "Tier not reported"}>{accountPlanLabel(account.plan, account.kind)}</span></div>
                      </header>
                      {#if costs}<CreditBalances credits={account.credits ?? []} {now} />
                      {:else if claudeSubscription(account.provider, account.kind)}{@const checksOff = usageChecksOff(account.provider, account.kind, account.windows, gatewayFor(machineId).policy?.policy.background_usage_polling)}<RateLimitStatus rateLimit={account.rate_limit} hasWindows={account.windows.length > 0} {now} /><QuotaWindows windows={account.windows} {now} empty={!account.rate_limit && !checksOff} />{#if checksOff}<UsageChecksOff {machineId} />{/if}{#if account.account_id && usageLimited(account.rate_limit, now)}<CheckNow {machineId} accountId={account.account_id} label={account.account_label} />{/if}
                      {:else}<QuotaWindows windows={account.windows} {now} />{/if}
                    </article>
                  </li>
                {/each}
              </ul>
            {:else}
              <p class="provider-unknown">{costs ? "No provider has reported a credit balance." : "No provider has reported plan limits."}</p>
            {/if}
          </aside>
        </div>
        {#if quiet.length}<p class="fresh quiet">Waiting for {quiet.map(machine => `${machine.machine_label}${machine.last_event_ms ? `, last seen ${relativeTime(machine.last_event_ms, now)} ago` : ""}`).join("; ")}. Their newest usage appears when they reconnect.</p>{/if}
      {/if}
    {/if}
    </div>
    {/each}
  </div>
</main>
</div>

<style>
  .usage-view { display: flex; flex: 1; min-width: 0; min-height: 0; overflow: hidden; background: var(--bg); }
  .usage-scroll { flex: 1; }
  .usage-content { container-type: inline-size; max-width: 1180px; margin: 0 auto; display: flex; flex-direction: column; gap: 28px; }

  /* The page names are the navigation: one large type line instead of a tab strip. */
  .page-top { position: relative; display: flex; align-items: center; justify-content: space-between; gap: 14px 24px; flex-wrap: wrap; padding-bottom: 4px; }
  .page-nav { display: flex; gap: 4px 30px; min-width: 0; max-width: 100%; overflow-x: auto; scrollbar-width: none; }
  .page-nav button { flex-shrink: 0; padding: 2px 0 8px; border: 0; background: transparent; color: var(--faint); font-size: 26px; font-weight: 600; letter-spacing: -0.02em; line-height: 1.15; white-space: nowrap; text-decoration: underline 3px transparent; text-underline-offset: 10px; transition: color 140ms ease; }
  .page-nav button:hover { color: var(--text-2); }
  .page-nav button.active { color: var(--text); text-decoration-color: var(--accent); }
  .page-nav button:focus-visible { outline-offset: 3px; border-radius: var(--radius-sm); }
  .segmented { display: inline-flex; flex-shrink: 0; padding: 2px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--panel); }
  .segmented button { border: 0; background: transparent; color: var(--muted); padding: 4px 11px; border-radius: var(--radius-sm); font-size: var(--fs-sm); white-space: nowrap; }
  .segmented button:hover { color: var(--text); }
  .segmented button.active { background: var(--panel-active); color: var(--text); }
  .main-panel:not([hidden]) { display: flex; flex-direction: column; gap: 36px; min-width: 0; }
  .main-panel:focus-visible, .breakdown-panel:focus-visible { outline: 1px solid var(--accent); outline-offset: 6px; border-radius: var(--radius-sm); }

  /* The fleet statement: one sentence, then each machine's share of it. */
  .hero { display: flex; flex-direction: column; min-width: 0; padding: 30px 0 26px; border-top: 1px solid var(--border); border-bottom: 1px solid var(--border); }
  .statement { margin: 0; max-width: 22ch; color: var(--text); font-size: clamp(34px, 5.4cqi, 58px); font-weight: 650; letter-spacing: -0.035em; line-height: 1.02; font-variant-numeric: tabular-nums; text-wrap: balance; }
  .when { margin: 12px 0 0; color: var(--muted); font-size: var(--fs-md); }
  .hint { margin: 16px 0 0; max-width: 60ch; color: var(--text-2); font-size: var(--fs-sm); line-height: 1.6; }
  .unlisted p { margin: 0; }
  .unlisted form { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 8px; margin-top: 8px; }
  .unlisted label { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 8px; color: var(--text); }
  .unlisted small { color: var(--muted); font-variant-numeric: tabular-nums; }
  .unlisted .input { width: 12ch; }
  .unlisted .input.pending { opacity: 0.6; }
  .unlisted .error { flex-basis: 100%; margin: 0; }
  .ribbons { display: flex; flex-direction: column; gap: 14px; margin-top: 30px; }
  .machine-chips { display: flex; flex-wrap: wrap; gap: 8px; }
  .hero .machine-chips { margin-top: 18px; padding-left: 170px; }
  .chip { display: inline-flex; align-items: center; gap: 8px; height: 30px; padding: 0 12px; border: 1px solid var(--border); border-radius: 999px; background: transparent; color: var(--text-2); font-size: var(--fs-sm); white-space: nowrap; }
  .chip:hover { border-color: var(--border-strong); color: var(--text); }
  .chip[aria-checked="true"] { border-color: var(--machine, var(--text)); background: color-mix(in srgb, var(--machine, var(--text)) 14%, transparent); color: var(--text); }
  .chip i { width: 9px; height: 9px; border-radius: 3px; background: var(--machine); }
  .chip span { color: var(--muted); font-variant-numeric: tabular-nums; }
  .figures { display: flex; flex-wrap: wrap; gap: 14px 0; margin: 26px 0 0; }
  .figures div { display: flex; flex-direction: column; gap: 4px; min-width: 96px; padding: 0 26px; border-left: 1px solid var(--border); }
  .figures div:first-child { padding-left: 0; border-left: 0; }
  .figures dt { color: var(--muted); font-size: var(--fs-xs); white-space: nowrap; }
  .figures dd { margin: 0; color: var(--text); font-size: 20px; font-weight: 600; letter-spacing: -0.01em; font-variant-numeric: tabular-nums; }
  .figures dd.warn { color: var(--warn); }
  .figures .plan dd { color: var(--info); }

  /* Period analysis on the left; current provider reports, which ignore the period, on the right. */
  .page-grid { display: grid; grid-template-columns: minmax(0, 1fr) minmax(250px, 300px); gap: 36px 48px; align-items: start; }
  .detail { display: flex; flex-direction: column; gap: 44px; min-width: 0; }
  .now { grid-column: 2; grid-row: 1; min-width: 0; padding-left: 24px; border-left: 1px solid var(--border); }
  .block { display: flex; flex-direction: column; gap: 14px; min-width: 0; }
  .block-head { display: flex; flex-direction: column; gap: 4px; }
  .block-head.split { flex-direction: row; align-items: flex-end; justify-content: space-between; flex-wrap: wrap; gap: 12px 20px; }
  .block-head.split > div:first-child { display: flex; flex-direction: column; gap: 4px; min-width: 0; }
  .block-head h2 { margin: 0; color: var(--text); font-size: var(--fs-lg); font-weight: 600; }
  .block-head p { margin: 0; max-width: 68ch; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }
  .accounts { list-style: none; margin: 18px 0 0; padding: 0; }
  .accounts li + li { margin-top: 20px; padding-top: 20px; border-top: 1px solid var(--border); }
  .plan { display: flex; flex-direction: column; gap: 12px; min-width: 0; }
  .plan-head { display: flex; align-items: center; gap: 10px; min-width: 0; }
  .plan-identity { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .plan-identity strong { font-size: var(--fs-sm); font-weight: 600; overflow-wrap: anywhere; }
  .plan-tier { color: var(--muted); font-size: var(--fs-xs); line-height: 1.5; overflow-wrap: anywhere; }
  .provider-unknown { margin: 14px 0 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }

  .rows, .requests { list-style: none; margin: 0; padding: 0; }
  .rows li + li { border-top: 1px solid var(--border); }
  .row { display: grid; grid-template-columns: minmax(0, 1.4fr) minmax(80px, 1.8fr) minmax(82px, .65fr) minmax(100px, .8fr); align-items: center; gap: 14px; width: 100%; padding: 10px 4px; color: var(--text); font-size: var(--fs-sm); line-height: 1.4; text-align: left; }
  .row-heading { padding-block: 0 8px; border-bottom: 1px solid var(--border-strong); color: var(--muted); font-size: var(--fs-xs); }
  .row-heading > :nth-last-child(-n+2) { text-align: right; }
  .row-stat small { display: block; color: var(--muted); font-size: var(--fs-xs); white-space: nowrap; }
  .row-identity { display: flex; align-items: center; gap: 8px; min-width: 0; }
  .row-name { display: flex; flex-direction: column; min-width: 0; }
  .row-provider { color: var(--text-2); font-size: var(--fs-xs); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .name.unresolved { color: var(--muted); }
  .bar { display: flex; height: 6px; border-radius: 3px; background: var(--panel-active); overflow: hidden; }
  .plan-bar { background: var(--info); }
  .api-bar { background: var(--accent); }
  .bar i { display: block; height: 100%; }
  .bar.unknown { background: repeating-linear-gradient(135deg, var(--panel-active) 0 3px, var(--border) 3px 5px); }
  .bar i.approximate { background-image: repeating-linear-gradient(135deg, transparent 0 3px, color-mix(in srgb, var(--bg) 40%, transparent) 3px 5px); }
  .cost-bars { display: flex; flex-direction: column; gap: 4px; }
  .plan-amount { color: var(--info); }
  .amount { text-align: right; font-variant-numeric: tabular-nums; }
  .none { padding: 12px 4px; font-size: var(--fs-sm); }
  .swatch { display: inline-block; flex-shrink: 0; width: 8px; height: 8px; border-radius: 2px; }
  .legend, .recent-note { margin: 12px 0 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }
  .legend span { display: inline-flex; align-items: center; gap: 6px; margin-right: 14px; color: var(--text-2); }
  .show-rows { margin-top: 12px; }
  .fresh { margin: 8px 0 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }
  .quiet { margin: 0; }
  .disclosure { align-self: flex-start; border: 0; background: transparent; color: var(--text-2); padding: 0; font-size: var(--fs-sm); font-weight: 500; }
  .disclosure::before { content: "›"; display: inline-block; width: 14px; transition: transform 150ms ease; }
  .disclosure[aria-expanded="true"]::before { transform: rotate(90deg); }
  .disclosure:hover { color: var(--text); }
  .recent { position: relative; gap: 0; padding-top: 16px; border-top: 1px solid var(--border); }
  .requests { margin-top: 10px; }
  .requests li { display: grid; grid-template-columns: 64px minmax(120px, 1.6fr) repeat(3, minmax(56px, .6fr)) minmax(70px, .8fr) auto; gap: 12px; align-items: baseline; padding: 12px 4px; border-top: 1px solid var(--border); font-size: var(--fs-sm); }
  .cost-requests li { grid-template-columns: 64px minmax(120px, 1.8fr) minmax(80px, .8fr) minmax(130px, 1fr) auto; }
  .requests time, .via, .model { color: var(--muted); font-size: var(--fs-xs); }
  .request-identity { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
  .what, .model, .via { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .request-stat { text-align: right; font-variant-numeric: tabular-nums; }
  .request-stat small, .request-status small { display: block; color: var(--muted); font-size: var(--fs-xs); line-height: 1.6; }
  .request-status { color: var(--muted); font-size: var(--fs-xs); }
  .request-status.warn, .retry { color: var(--warn); }
  .retry { font-size: var(--fs-xs); }
  .error { padding: 10px 12px; border-left: 2px solid var(--bad); background: var(--panel); color: var(--text-2); font-size: var(--fs-sm); }
  .skeleton-rows { display: grid; gap: 18px; padding-block: 16px; }
  .skeleton-row { display: flex; justify-content: space-between; align-items: center; gap: 20px; }
  .hero-skeleton { display: grid; gap: 16px; margin-top: 18px; }
  .chart-skeleton { padding-block: 10px; }

  @container (max-width: 820px) {
    .page-grid { grid-template-columns: minmax(0, 1fr); gap: 32px; }
    .now { grid-column: 1; grid-row: 1; padding: 0 0 24px; border-left: 0; border-bottom: 1px solid var(--border); }
    .accounts { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(100%, 250px), 1fr)); gap: 22px 32px; }
    .accounts li + li { margin: 0; padding: 0; border: 0; }
  }
  @container (max-width: 640px) {
    .page-nav { gap: 4px 20px; }
    .page-nav button { font-size: 19px; }
    .periods { display: flex; width: 100%; }
    .periods button { flex: 1; padding-inline: 6px; }
    .hero { padding-top: 22px; }
    .hero .machine-chips { padding-left: 0; }
    .figures { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); row-gap: 16px; }
    .figures div, .figures div:first-child { min-width: 0; padding: 0 0 0 12px; border-left: 1px solid var(--border); }
    .block-head.split .segmented { max-width: 100%; overflow-x: auto; }
    .row { grid-template-columns: minmax(0, 1fr) 82px 100px; gap: 10px; }
    .row > .bar, .cost-bars, .row-heading > :nth-child(2) { display: none; }
    .requests li, .cost-requests li { grid-template-columns: 56px minmax(0, 1fr) minmax(72px, auto); gap: 8px 12px; }
    .requests time { grid-column: 1; grid-row: 1; }
    .request-identity { grid-column: 2; grid-row: 1 / span 3; }
    .request-stat { grid-column: 3; }
    .request-status { grid-column: 2; }
    .retry { grid-column: 3; text-align: right; }
  }
  @media (prefers-reduced-motion: reduce) { .disclosure::before, .page-nav button { transition: none; } }
</style>
