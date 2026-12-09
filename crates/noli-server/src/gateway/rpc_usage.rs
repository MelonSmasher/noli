//! Human-facing projections of the shared local/fleet aggregate path.
use super::GatewayService;
use crate::runtime::{Failure, Result};
use noli_gateway::{
    accounts::{AccountState, AccountStore},
    ledger::aggregate as core,
    provider::Channel,
    quota::{ObservedCredit, ObservedWindow, QuotaReader},
    store::StoreError,
};
use noli_ui_api::gateway::*;

pub(super) struct Labels {
    machines: std::collections::BTreeMap<String, String>,
    online: std::collections::BTreeSet<String>,
    local: String,
    runtime: Option<std::sync::Arc<crate::runtime::Runtime>>,
}
impl Labels {
    pub(super) async fn load(service: &GatewayService) -> Result<Self> {
        Self::gather(service, true).await
    }
    /// Names only: skips the mesh status probe that only freshness needs.
    pub(super) async fn names(service: &GatewayService) -> Result<Self> {
        Self::gather(service, false).await
    }
    async fn gather(service: &GatewayService, probe_online: bool) -> Result<Self> {
        let local = service.machine()?.to_string();
        let runtime = service.runtime.get().and_then(std::sync::Weak::upgrade);
        let mut machines = if let Some(replica) = service.replica.get() {
            replica.usage_machine_names().await
        } else if let Some(runtime) = &runtime {
            runtime.native_settings.gateway_machine_names().await
        } else {
            std::collections::BTreeMap::new()
        };
        let mut online = std::collections::BTreeSet::from([local.clone()]);
        if let Some(runtime) = &runtime {
            if let Some(info) = runtime
                .server_info
                .borrow()
                .as_ref()
                .filter(|info| !info.hostname.trim().is_empty())
            {
                machines.insert(local.clone(), info.hostname.clone());
            }
            let mesh = if probe_online { runtime.native_mesh.lock().clone() } else { None };
            if let Some(mesh) = mesh
                && let Ok(status) = mesh.status().await
            {
                for peer in status.peers.into_iter().filter(|peer| peer.online) {
                    if let Some((author, revoked)) = runtime.native_settings.gateway_peer_identity(&peer.instance_id).await
                        && !revoked
                    {
                        online.insert(author);
                    }
                }
            }
        }
        let store = service.store().map_err(failure)?.clone();
        machines = tokio::task::spawn_blocking(move || retain_machine_names(&store, machines))
            .await.map_err(|_| Failure::unavailable("gateway.usage_unavailable"))?
            .map_err(failure)?;
        machines.entry(local.clone()).or_insert_with(|| "This machine".into());
        Ok(Self {
            machines,
            online,
            local,
            runtime,
        })
    }
    pub(super) fn machine(&self, id: &str) -> String {
        self.machines
            .get(id)
            .cloned()
            .unwrap_or_else(|| "Unknown machine".into())
    }
    fn thread(&self, machine: &str, id: &str) -> String {
        if machine == self.local {
            if let Some(title) = self
                .runtime
                .as_ref()
                .and_then(|r| r.core().thread(&noli_core::ThreadId::new(id)).ok())
                .map(|t| t.title)
                .filter(|s| !s.trim().is_empty())
            {
                return title;
            }
            "Removed thread".into()
        } else {
            format!("Remote thread · {}", self.machine(machine))
        }
    }
    fn dimension(&self, by: core::Dimension, key: &str, label: String) -> String {
        match by {
            core::Dimension::Machine => self.machine(key),
            core::Dimension::Thread => serde_json::from_str::<(String, String)>(key)
                .map(|(machine, id)| self.thread(&machine, &id))
                .unwrap_or_else(|_| "Background work".into()),
            core::Dimension::Task => serde_json::from_str::<(String, String)>(key)
                .map(|(machine, _)| format!("Background task · {}", self.machine(&machine)))
                .unwrap_or_else(|_| "Background task".into()),
            core::Dimension::Project => {
                if let Ok((machine, id)) = serde_json::from_str::<(String, String)>(key)
                    && machine == self.local
                    && let Some(name) = self
                        .runtime
                        .as_ref()
                        .and_then(|r| r.core().project(&noli_core::ProjectId::new(id)).ok())
                        .map(|p| p.name)
                {
                    return name;
                }
                serde_json::from_str::<(String, String)>(key)
                    .map(|(machine, _)| format!("Project · {}", self.machine(&machine)))
                    .unwrap_or_else(|_| "Project".into())
            }
            _ => label,
        }
    }
}

/// Persists current machine names, so usage keeps labels for machines that
/// later leave, and returns every retained name. Reads run on the reader pool;
/// the writer is used only when a name is new or changed (#286), never to
/// read on each Metrics RPC.
fn retain_machine_names(
    store: &noli_gateway::ledger::store::GatewayStore,
    names: std::collections::BTreeMap<String, String>,
) -> std::result::Result<std::collections::BTreeMap<String, String>, StoreError> {
    fn database(error: rusqlite::Error) -> StoreError {
        StoreError::Database(error.to_string())
    }
    fn read(db: &rusqlite::Connection) -> std::result::Result<std::collections::BTreeMap<String, String>, StoreError> {
        let mut statement = db.prepare_cached("SELECT machine_id,name FROM usage_machine_names").map_err(database)?;
        statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(database)?
            .collect::<rusqlite::Result<std::collections::BTreeMap<String, String>>>()
            .map_err(database)
    }
    let retained = store.read_blocking(read)?;
    if names.iter().all(|(id, name)| retained.get(id) == Some(name)) {
        return Ok(retained);
    }
    store.write_blocking(move |db| {
        let transaction = db.transaction().map_err(database)?;
        for (id, name) in names {
            transaction.execute(
                "INSERT INTO usage_machine_names(machine_id,name) VALUES (?1,?2) ON CONFLICT(machine_id) DO UPDATE SET name=excluded.name WHERE usage_machine_names.name<>excluded.name",
                rusqlite::params![id, name],
            ).map_err(database)?;
        }
        let names = read(&transaction)?;
        transaction.commit().map_err(database)?;
        Ok(names)
    })
}
fn failure(error: StoreError) -> Failure {
    if error == StoreError::UsageDetailExpired {
        return Failure::input(
            "gateway.usage_detail_expired",
            "Detailed usage has expired. Choose a machine, account, provider or model breakdown.",
        );
    }
    Failure::unavailable("gateway.usage_unavailable")
}
fn query(q: UsageQuery) -> Result<core::Query> {
    if q.from_ms > q.to_ms {
        return Err(Failure::input(
            "gateway.usage_range",
            "Choose a start before the end.",
        ));
    }
    Ok(core::Query {
        from_ms: q.from_ms,
        to_ms: q.to_ms,
        machines: match q.machines {
            UsageMachines::Fleet => core::Machines::Fleet,
            UsageMachines::ThisMachine => core::Machines::ThisMachine,
            UsageMachines::Only(ids) => core::Machines::Only(ids),
        },
        accounts: q.accounts,
        models: q.models,
        thread_id: q.thread_id,
        component: q.component,
    })
}
async fn run<T: Send + 'static>(
    service: &GatewayService,
    op: impl FnOnce(core::UsageReader) -> std::result::Result<T, StoreError> + Send + 'static,
) -> Result<T> {
    let reader = service.usage()?;
    tokio::task::spawn_blocking(move || op(reader))
        .await
        .map_err(|_| Failure::unavailable("gateway.usage_unavailable"))?
        .map_err(failure)
}
pub(super) async fn handle_overview(
    service: &GatewayService,
    q: UsageQuery,
) -> Result<UsageOverview> {
    let q = query(q)?;
    let store = service.store().map_err(failure)?.clone();
    let local = service.machine()?.clone();
    let machines = q.machines.clone();
    let aggregate = run(service, move |reader| {
        let (usage, accounts, freshness) = reader.overview_with_accounts(q.clone())?;
        let totals = totals(usage);
        let plan_savings = plan_savings(accounts, &store, &local, &q, totals.interval.as_ref())?;
        let quotas = QuotaReader::new(store.clone());
        let mut quota = vec![];
        let include_local = match &q.machines {
            core::Machines::Fleet | core::Machines::ThisMachine => true,
            core::Machines::Only(ids) => ids.iter().any(|id| id == local.as_str()),
        };
        if include_local {
            let now = crate::reactor::now_ms();
            let policy = store.policy()?.policy;
            for account in store.list() {
                // Availability applies only to current observations. The ledger
                // above retains consumption and costs from disabled accounts.
                if account.state == AccountState::Disabled
                    || policy.accounts.get(&account.id).is_some_and(|rule| !rule.enabled)
                {
                    continue;
                }
                if q.accounts
                    .as_ref()
                    .is_some_and(|ids| !ids.iter().any(|id| id == account.id.as_str()))
                {
                    continue;
                }
                let windows = quotas
                    .display_windows(&account.id, now)?
                    .into_iter()
                    .map(quota_view)
                    .collect::<Vec<_>>();
                let credits = quotas
                    .credits(&account.id, now)?
                    .into_iter()
                    .map(credit_view)
                    .collect::<Vec<_>>();
                let rate_limit = quotas.unified(&account.id, now)?.map(rate_limit_view);
                // Current limits are account observations, independent of the
                // requested consumption interval. An enabled, unobserved
                // subscription still needs an honest unavailable card.
                if !windows.is_empty()
                    || !credits.is_empty()
                    || rate_limit.is_some()
                    || matches!(
                        account.channel,
                        Channel::Subscription | Channel::GeminiCli | Channel::Antigravity
                    )
                {
                    quota.push(AccountQuotaView {
                        account_id: Some(account.id.to_string()),
                        account_label: account.label,
                        provider_label: super::auth::label(account.family).into(),
                        provider: super::auth::kind(account.family),
                        plan: account.plan,
                        kind: match account.channel {
                            Channel::ApiKey { .. } => noli_ui_api::gateway::AccountKind::ApiKey,
                            Channel::Vertex { .. } => {
                                noli_ui_api::gateway::AccountKind::ServiceAccount
                            }
                            Channel::Custom { .. } => noli_ui_api::gateway::AccountKind::Custom,
                            _ => noli_ui_api::gateway::AccountKind::Subscription,
                        },
                        windows,
                        credits,
                        rate_limit,
                    });
                }
            }
        }
        Ok((freshness, UsageOverview {
            totals,
            plan_savings,
            quota,
            freshness: Vec::new(),
        }))
    });
    // Machine names and mesh presence load while the ledger is read.
    let (labels, aggregate) = tokio::join!(Labels::load(service), aggregate);
    let (labels, (freshness, mut overview)) = (labels?, aggregate?);
    let mut frontier = freshness
        .into_iter()
        .map(|(machine, at, local)| (machine, (at, local)))
        .collect::<std::collections::BTreeMap<_, _>>();
    for machine in labels.machines.keys() {
        let included = match &machines {
            core::Machines::Fleet => true,
            core::Machines::ThisMachine => machine == &labels.local,
            core::Machines::Only(ids) => ids.contains(machine),
        };
        if included {
            frontier
                .entry(machine.clone())
                .or_insert((None, machine == &labels.local));
        }
    }
    let now = crate::reactor::now_ms();
    overview.freshness = frontier
        .into_iter()
        .map(|(machine, (last_event_ms, local))| UsageFreshness {
            machine_label: labels.machine(&machine),
            last_event_ms,
            online: labels.online.contains(&machine),
            status_label: freshness_label(last_event_ms, local, now),
        })
        .collect();
    Ok(overview)
}

fn plan_savings(
    rows: Vec<core::BreakdownRow>,
    store: &noli_gateway::ledger::store::GatewayStore,
    local: &noli_gateway::ids::MachineId,
    query: &core::Query,
    interval: Option<&UsageInterval>,
) -> std::result::Result<PlanSavings, StoreError> {
    // Account breakdown keys are stable credential identities across machines.
    // Shared accounts therefore contribute one bill, even with fleet usage.
    let machine = match &query.machines {
        core::Machines::ThisMachine => Some(local.to_string()),
        core::Machines::Only(ids) => ids.first()
            .filter(|first| ids.iter().all(|id| id == *first)).cloned(),
        _ => None,
    };
    let uses_fleet_prices = machine.is_none();
    let policy = store.read_blocking(move |db| {
        noli_gateway::policy::settings::snapshot(db, machine.as_deref().unwrap_or(""))
            .map(|snapshot| snapshot.policy)
    })?;
    let mut view = PlanSavings {
        uses_fleet_prices,
        // The core breakdown limit is capped. Never claim complete billing if
        // the result could have omitted another used plan.
        account_selection_complete: rows.len() < 10_000,
        ..Default::default()
    };
    let mut equivalent = core::Totals::default();
    let mut monthly = 0.0;
    let mut unpriced_unlisted = false;
    for core::BreakdownRow { key: id, label, totals: usage, .. } in rows {
        let account_id = noli_gateway::ids::AccountId::new(&id);
        let account = store.get(&account_id);
        let subscription = account.as_ref().map(|account| {
            matches!(
                account.channel,
                Channel::Subscription | Channel::GeminiCli | Channel::Antigravity
            )
        });
        // Unknown cost-kind rows have unknown subscription counters too. Keep
        // them when metadata is missing, rather than inflate a known ratio.
        if subscription == Some(false)
            || usage.subscription.known + usage.subscription.unknown <= usage.subscription.not_applicable
        {
            continue;
        }
        view.accounts += 1;
        equivalent.merge(&usage);
        // An explicit $0 is a configured bill: a free plan, or usage billed
        // under another priced plan. A zero total still yields no ratio.
        let price = policy.accounts.get(&account_id)
            .and_then(|rule| rule.monthly_plan_usd)
            .filter(|price| price.is_finite() && *price >= 0.0);
        monthly += price.unwrap_or(0.0);
        if account.is_none() {
            unpriced_unlisted |= price.is_none();
            view.unlisted_accounts.push(UnlistedPlanAccount { account_id: id, label, monthly_plan_usd: price });
        } else if price.is_none() {
            view.missing_price_accounts.push(label);
        }
    }
    view.api_equivalent_usd = money(equivalent.subscription);
    let period_ms = interval.map(|interval| {
        (i128::from(interval.end_ms) - i128::from(interval.start_ms))
            .clamp(0, u64::MAX as i128) as u64
    }).unwrap_or(0);
    if view.accounts > 0 && view.account_selection_complete
        && view.missing_price_accounts.is_empty() && !unpriced_unlisted
        && monthly.is_finite() && period_ms > 0
    {
        // Use the pricing convention itself, so denominator and ratio cannot
        // diverge if the average-month convention changes.
        view.configured_plan_cost_usd =
            noli_gateway::pricing::compute::plan_value_ratio(1.0, Some(monthly), period_ms)
                .and_then(|inverse| {
                    let cost = inverse.recip();
                    (cost.is_finite() && cost > 0.0).then_some(cost)
                });
        // Compare the observed amount just like consumption totals. Finality
        // does not erase known value; unknown accounts still retain their bill.
        if view.api_equivalent_usd.quality != UsageQuality::Unknown
            && view.configured_plan_cost_usd.is_some()
            && let Some(value) = view.api_equivalent_usd.usd
        {
            view.value_ratio =
                noli_gateway::pricing::compute::plan_value_ratio(value, Some(monthly), period_ms)
                    .filter(|ratio| ratio.is_finite());
        }
    }
    Ok(view)
}

fn freshness_label(updated: Option<i64>, local: bool, now: i64) -> String {
    if local {
        return "Up to date on this machine".into();
    }
    let Some(updated) = updated else {
        return "Not yet received".into();
    };
    let minutes = now.saturating_sub(updated).max(0) / 60_000;
    match minutes {
        0 => "Updated just now".into(),
        1..60 => format!("Updated {minutes} min ago"),
        60..1440 => format!("Updated {} hours ago", minutes / 60),
        _ => format!("Updated {} days ago", minutes / 1440),
    }
}
/// Claude Code quick picks (`default`, `opus`, `sonnet[1m]`, …). Their target
/// changes over time, so a row recorded under one names no concrete model.
fn claude_code_shortcut(id: &str) -> bool {
    matches!(
        id.strip_suffix("[1m]").unwrap_or(id),
        "default" | "fable" | "opus" | "sonnet" | "haiku" | "opusplan"
    )
}
/// Display names for model rows: the built-in Claude catalog first (it keeps
/// retired models, so history is named the same on every machine), then this
/// machine's published catalog by selector or upstream id. Shortcut entries
/// are skipped: their names describe today's target, not the recorded row.
fn model_names(
    rows: &[core::BreakdownRow],
    catalog: Option<&noli_gateway::catalog::Catalog>,
) -> Vec<Option<String>> {
    let claude = noli_gateway::provider::anthropic::models::current();
    let mut live: Option<std::collections::BTreeMap<String, String>> = None;
    rows.iter()
        .map(|row| {
            if row.key.is_empty() || claude_code_shortcut(&row.key) {
                return None;
            }
            if let Some(model) = claude.model(&row.key) {
                return Some(model.display_name.clone());
            }
            let live = live.get_or_insert_with(|| {
                let mut names = std::collections::BTreeMap::new();
                for model in catalog.map(|catalog| catalog.models()).unwrap_or_default() {
                    let shortcut = model.capabilities.metadata.as_ref()
                        .and_then(|metadata| metadata.visibility.as_deref()) == Some("shortcut");
                    if shortcut {
                        continue;
                    }
                    for source in &model.sources {
                        names.entry(source.upstream_model.clone()).or_insert_with(|| model.name.clone());
                    }
                    names.entry(model.id).or_insert(model.name);
                }
                names
            });
            live.get(&row.key).cloned()
        })
        .collect()
}
fn provider_kinds(providers: std::collections::BTreeSet<String>) -> Vec<ProviderKind> {
    providers
        .into_iter()
        .filter_map(|provider| {
            serde_json::from_value(serde_json::Value::String(provider)).ok().map(super::auth::kind)
        })
        .collect()
}
pub(super) async fn handle_breakdown(
    service: &GatewayService,
    q: UsageQuery,
    by: Dimension,
    limit: u32,
) -> Result<Vec<UsageRow>> {
    let q = query(q)?;
    let by = match by {
        Dimension::Machine => core::Dimension::Machine,
        Dimension::Project => core::Dimension::Project,
        Dimension::Thread => core::Dimension::Thread,
        Dimension::Task => core::Dimension::Task,
        Dimension::Account => core::Dimension::Account,
        Dimension::Model => core::Dimension::Model,
        Dimension::Provider => core::Dimension::Provider,
        Dimension::Component => core::Dimension::Component,
    };
    if by == core::Dimension::Model {
        // The published catalog, read without compiling a new generation.
        let catalog = service.router.as_ref().map(|router| router.config().catalog.clone());
        return run(service, move |reader| {
            let rows = reader.breakdown(q, by, limit)?;
            let names = model_names(&rows, catalog.as_deref());
            Ok(rows
                .into_iter()
                .zip(names)
                .map(|(row, name)| UsageRow {
                    key: row.key,
                    label: row.label,
                    totals: totals(row.totals),
                    providers: provider_kinds(row.providers),
                    name,
                })
                .collect())
        })
        .await;
    }
    let aggregate = run(service, move |reader| reader.breakdown(q, by, limit));
    // Account, provider and component keys carry their own labels; only
    // machine, thread, task and project keys are renamed.
    if !matches!(by, core::Dimension::Machine | core::Dimension::Project | core::Dimension::Thread | core::Dimension::Task) {
        return Ok(aggregate
            .await?
            .into_iter()
            .map(|row| UsageRow { key: row.key, label: row.label, totals: totals(row.totals), providers: Vec::new(), name: None })
            .collect());
    }
    let (labels, rows) = tokio::join!(Labels::names(service), aggregate);
    let (labels, rows) = (labels?, rows?);
    // Thread and project labels read Core, which never runs on async workers.
    tokio::task::spawn_blocking(move || {
        rows.into_iter()
            .map(|row| UsageRow {
                label: labels.dimension(by, &row.key, row.label),
                key: row.key,
                totals: totals(row.totals),
                providers: Vec::new(),
                name: None,
            })
            .collect()
    })
    .await
    .map_err(|_| Failure::unavailable("gateway.usage_unavailable"))
}
pub(super) async fn handle_series(
    service: &GatewayService,
    q: UsageQuery,
    bucket: UsageBucket,
) -> Result<Vec<UsagePoint>> {
    let q = query(q)?;
    let bucket = match bucket {
        UsageBucket::Hour => core::Bucket::Hour,
        UsageBucket::Day => core::Bucket::Day,
        UsageBucket::Week => core::Bucket::Week,
    };
    run(service, move |reader| {
        Ok(reader
            .series(q, bucket)?
            .into_iter()
            .map(|(start_ms, t)| UsagePoint {
                start_ms,
                totals: totals(t),
            })
            .collect())
    })
    .await
}
pub(super) async fn handle_requests(
    service: &GatewayService,
    q: UsageQuery,
    before: Option<RequestCursor>,
    limit: u32,
) -> Result<RequestPage> {
    if limit > 200 {
        return Err(Failure::input(
            "gateway.usage_limit",
            "Request pages cannot exceed 200 rows.",
        ));
    }
    let q = query(q)?;
    let before = before.map(|c| core::Cursor {
        at_ms: c.at_ms,
        machine_id: c.machine_id,
        request_id: c.request_id,
    });
    let labels = Labels::names(service).await?;
    run(service, move |reader| {
        let (rows, next) = reader.requests(q, before, limit)?;
        Ok(RequestPage {
            rows: rows
                .into_iter()
                .map(|r| RequestView {
                    at_ms: r.cursor.at_ms,
                    machine_label: labels.machine(&r.cursor.machine_id),
                    thread_label: r.bundle.dimensions.thread.as_ref().map(|id| {
                        labels.thread(
                            r.bundle
                                .dimensions
                                .caller_machine
                                .as_deref()
                                .unwrap_or(&r.cursor.machine_id),
                            id,
                        )
                    }),
                    component_label: r.bundle.dimensions.component.clone(),
                    model_label: r.model,
                    account_label: r
                        .attempts
                        .last()
                        .map_or_else(|| "Not dispatched".into(), |a| a.account_label.clone()),
                    status_label: status(&r.status),
                    totals: totals(core::bundle_totals(&r.bundle)),
                    attempts: r
                        .attempts
                        .into_iter()
                        .map(|a| AttemptView {
                            status_label: attempt_status(&a),
                            account_label: a.account_label,
                            upstream_http_status: a.http_status,
                            ttft_ms: a.ttft_ms,
                            latency_ms: a.latency_ms,
                        })
                        .collect(),
                })
                .collect(),
            next: next.map(|c| RequestCursor {
                at_ms: c.at_ms,
                machine_id: c.machine_id,
                request_id: c.request_id,
            }),
        })
    })
    .await
}
pub(super) async fn handle_messages(
    service: &GatewayService,
    thread_id: String,
    response_ids: Vec<String>,
) -> Result<Vec<MessageUsage>> {
    run(service, move |reader| {
        Ok(reader
            .messages(thread_id, response_ids)?
            .into_iter()
            .map(|(response_id, model_label, t)| MessageUsage {
                response_id,
                model_label,
                included: t.attempts > 0 && t.api.not_applicable == t.attempts,
                totals: totals(t),
            })
            .collect())
    })
    .await
}
/// Display metadata for usage project rows, by row key (`[machine, project]`).
/// This machine's current projects answer from the publisher's memory; every
/// other key is one pooled indexed read of the signed catalog, which answers
/// only this machine and origins currently sharing usage with it. Never a
/// peer call. Keys that are not project pairs ("unassigned", fleet keys) and
/// unknown projects have no result.
pub(super) async fn handle_projects(service: &GatewayService, keys: Vec<String>) -> Result<Vec<UsageProject>> {
    use noli_gateway::replica::projects;
    if keys.len() > USAGE_PROJECT_KEYS {
        return Err(Failure::input("gateway.usage_projects_limit", "Ask for at most 64 projects at a time."));
    }
    let local = service.machine()?.to_string();
    let mut wanted: Vec<(String, (String, String))> = Vec::with_capacity(keys.len());
    for key in keys {
        let Ok(pair) = serde_json::from_str::<(String, String)>(&key) else { continue; };
        if pair.0.trim().is_empty() || !projects::validate_project_id(&pair.1) || wanted.iter().any(|(_, known)| *known == pair) {
            continue;
        }
        wanted.push((key, pair));
    }
    let mut found: std::collections::BTreeMap<(String, String), projects::ProjectMetadata> = wanted.iter()
        .filter(|(_, (origin, _))| *origin == local)
        .filter_map(|(_, pair)| service.projects.local(&pair.1).map(|value| (pair.clone(), value)))
        .collect();
    let catalog: Vec<(String, String)> = wanted.iter().map(|(_, pair)| pair).filter(|pair| !found.contains_key(*pair)).cloned().collect();
    if !catalog.is_empty() && let Ok(replica) = service.replica() {
        for (origin, project, value) in replica.usage_projects(catalog).await? {
            found.entry((origin, project)).or_insert(value);
        }
    }
    Ok(wanted.into_iter().filter_map(|(key, pair)| {
        found.remove(&pair).map(|value| UsageProject {
            key,
            name: value.name,
            repository_key: value.repository_key,
            icon: value.icon.map(|icon| UsageProjectIcon { source_hash: icon.source_hash, data_url: icon.data_url }),
        })
    }).collect())
}
fn attempt_status(a: &core::AttemptDetail) -> String {
    use noli_gateway::{canonical::TimeoutPhase, ledger::AttemptFailure};
    match a.failure {
        Some(AttemptFailure::Preflight { .. }) => "Credential preparation failed".into(),
        Some(AttemptFailure::Timeout { phase }) => format!("Timed out ({})", match phase {
            TimeoutPhase::Admission => "admission",
            TimeoutPhase::FirstEvent => "first event",
            TimeoutPhase::StreamIdle => "stream idle",
            TimeoutPhase::Delivery => "delivery",
            TimeoutPhase::Total => "total",
        }),
        Some(AttemptFailure::Cancelled) => "Cancelled".into(),
        Some(AttemptFailure::Interrupted) => "Interrupted".into(),
        Some(AttemptFailure::Unauthorized) => "Authorization ended".into(),
        Some(AttemptFailure::Internal) => "Failed".into(),
        Some(AttemptFailure::Upstream { diagnostic }) => format!("Upstream failed ({diagnostic})"),
        None => status(&a.status),
    }
}
fn status(status: &str) -> String {
    match status {
        "open" => "In progress",
        "succeeded" => "Completed",
        "cancelled" => "Cancelled",
        "interrupted" => "Interrupted",
        _ => "Failed",
    }
    .into()
}
fn quality(q: core::Quality) -> UsageQuality {
    match q {
        core::Quality::Reported => UsageQuality::Reported,
        core::Quality::Partial => UsageQuality::Partial,
        core::Quality::Estimated => UsageQuality::Estimated,
        core::Quality::Unknown => UsageQuality::Unknown,
    }
}
fn completeness(
    value: noli_gateway::pricing::normalize::UsageCompleteness,
) -> noli_ui_api::gateway::UsageCompleteness {
    use noli_gateway::pricing::normalize::UsageCompleteness as Core;
    use noli_ui_api::gateway::UsageCompleteness as Api;
    match value {
        Core::Unknown => Api::Unknown,
        Core::Partial => Api::Partial,
        Core::Complete => Api::Complete,
    }
}
fn tok(s: core::Sum) -> Tok {
    Tok {
        value: s.value(),
        quality: quality(s.quality()),
        completeness: completeness(s.completeness()),
    }
}
fn money(s: core::Sum) -> Money {
    Money {
        usd: s.value().map(|v| v as f64 / 1_000_000.0),
        quality: quality(s.quality()),
        completeness: completeness(s.completeness()),
    }
}
pub(super) fn totals(t: core::Totals) -> UsageTotals {
    UsageTotals {
        interval: t.interval.map(|i| UsageInterval {
            resolution: match i.resolution {
                core::Resolution::Hour => UsageResolution::Hour,
                core::Resolution::Day => UsageResolution::Day,
            },
            start_ms: i.start_ms,
            end_ms: i.end_ms,
        }),
        requests: t.requests,
        attempts: t.attempts,
        failures: t.failures,
        input: tok(t.input),
        output: tok(t.output),
        cache_read: tok(t.cache_read),
        cache_write: tok(t.cache_write),
        reasoning: tok(t.reasoning),
        api_charges_usd: money(t.api),
        subscription_value_usd: money(t.subscription),
        ttft_p50_ms: core::median(&t.ttft),
        latency_p50_ms: core::median(&t.latency),
    }
}
fn stale_reason(reason: noli_gateway::quota::QuotaStaleReason) -> QuotaStaleReason {
    match reason {
        noli_gateway::quota::QuotaStaleReason::ObservationOld => QuotaStaleReason::ObservationOld,
        noli_gateway::quota::QuotaStaleReason::ObservationFuture => QuotaStaleReason::ObservationFuture,
        noli_gateway::quota::QuotaStaleReason::ResetElapsed => QuotaStaleReason::ResetElapsed,
    }
}
pub(super) fn quota_view(w: ObservedWindow) -> QuotaWindowView {
    QuotaWindowView {
        label: w.label(),
        used_percent: w.window.used_bp.map(|v| v as f32 / 100.0),
        resets_ms: w.window.resets_ms,
        observed_ms: w.observed_ms,
        stale: w.stale,
        stale_reason: w.stale_reason.map(stale_reason),
        depletion_ms: w.depletion_ms,
        burn_rate_percent_per_hour: w.burn_rate_percent_per_hour,
    }
}

/// Provider fractions become percentages; nothing absent is filled in.
pub(super) fn rate_limit_view(w: noli_gateway::quota::ObservedUnified) -> noli_ui_api::gateway::RateLimitView {
    let percent = |fraction: Option<f64>| fraction.map(|n| n * 100.0);
    let state = w.state;
    noli_ui_api::gateway::RateLimitView {
        status: state.status,
        resets_ms: state.resets_ms,
        fallback_available: state.fallback_available,
        representative_claim: state.representative_claim,
        overage_status: state.overage_status,
        overage_resets_ms: state.overage_resets_ms,
        overage_disabled_reason: state.overage_disabled_reason,
        overage_scope: state.overage_scope,
        overage_in_use: state.overage_in_use,
        upgrade_paths: state.upgrade_paths,
        overage_period_monthly_percent: percent(state.overage_period_monthly_utilization),
        overage_period_channel_percent: percent(state.overage_period_channel_utilization),
        grace_5h_percent: percent(state.grace_5h_utilization),
        grace_7d_percent: percent(state.grace_7d_utilization),
        thresholds: state.windows.into_iter().map(|window| noli_ui_api::gateway::RateLimitThresholdView {
            window: window.window,
            surpassed_percent: window.surpassed_threshold * 100.0,
        }).collect(),
        observed_ms: w.observed_ms,
        stale: w.stale,
        stale_reason: w.stale_reason.map(stale_reason),
    }
}

pub(super) fn credit_view(w: ObservedCredit) -> CreditBalanceView {
    CreditBalanceView {
        label: w.credit.label,
        balance: w.credit.balance,
        used: w.credit.used,
        limit: w.credit.limit,
        unit: w.credit.unit,
        unlimited: w.credit.unlimited,
        enabled: w.credit.enabled,
        observed_ms: w.observed_ms,
        stale: w.stale,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    // #177: model rows carry the providers that served them and a catalog
    // name that does not depend on this machine's accounts; historical
    // shortcuts and unresolved requests keep their raw keys and no name.
    #[tokio::test]
    async fn model_rows_name_retired_models_and_keep_shortcuts_unnamed() {
        let dir = tempfile::tempdir().unwrap();
        let service = GatewayService::open_with_pricing_feed(
            dir.path(),
            std::sync::Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))),
            "http://127.0.0.1:0/prices".into(),
        )
        .unwrap();
        service.initialize_auth(noli_gateway::ids::MachineId::new("native-instance")).unwrap();
        service.store().unwrap().write_blocking(|c| {
            c.execute_batch("INSERT INTO requests(id,origin_machine,caller_kind,thread_id,client_protocol,requested_model,status,created_ms,finished_ms) VALUES \
                ('r-retired','native-instance','{}','thread','anthropic_messages','claude-opus-4-1','succeeded',100,150), \
                ('r-alias','native-instance','{}','thread','anthropic_messages','default','succeeded',100,150), \
                ('r-mixed','native-instance','{}','thread','anthropic_messages','claude-opus-5-5','succeeded',100,150), \
                ('r-unknown','native-instance','{}','thread','open_ai_chat','gpt-unlisted','succeeded',100,150), \
                ('r-none','native-instance','{}','thread','anthropic_messages','','failed',100,150); \
                INSERT INTO attempts(id,request_id,n,account_id,provider,upstream_model,channel,upstream_protocol,route_reason,status,started_ms,finished_ms,cost_kind) VALUES \
                ('a-retired','r-retired',1,'plan','anthropic','claude-opus-4-1','{}','anthropic_messages','{}','succeeded',100,150,'unknown'), \
                ('a-alias','r-alias',1,'plan','anthropic','default','{}','anthropic_messages','{}','succeeded',100,150,'unknown'), \
                ('a-mixed-1','r-mixed',1,'plan','anthropic','claude-opus-5-5','{}','anthropic_messages','{}','failed_before_delivery',100,120,'unknown'), \
                ('a-mixed-2','r-mixed',2,'zen','opencode','claude-opus-5-5','{}','anthropic_messages','{}','succeeded',120,150,'unknown'), \
                ('a-unknown','r-unknown',1,'key','open_ai','gpt-unlisted','{}','open_ai_chat','{}','succeeded',100,150,'unknown');").unwrap();
            Ok(())
        }).unwrap();
        let q = UsageQuery { from_ms: 0, to_ms: i64::MAX, machines: UsageMachines::Fleet, accounts: None, models: None, thread_id: None, component: None };
        let rows = handle_breakdown(&service, q, Dimension::Model, 100).await.unwrap();
        let mut rows = rows.iter()
            .map(|row| (row.key.as_str(), row.label.as_str(), row.providers.clone(), row.name.as_deref(), row.totals.attempts))
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| row.0);
        assert_eq!(rows, [
            ("", "", vec![], None, 0),
            ("claude-opus-4-1", "claude-opus-4-1", vec![ProviderKind::Anthropic], Some("Claude Opus 4.1"), 1),
            ("claude-opus-5-5", "claude-opus-5-5", vec![ProviderKind::Anthropic, ProviderKind::OpenCode], Some("Claude Opus 5.5"), 2),
            ("default", "default", vec![ProviderKind::Anthropic], None, 1),
            ("gpt-unlisted", "gpt-unlisted", vec![ProviderKind::OpenAi], None, 1),
        ]);
    }

    #[test]
    fn claude_code_shortcuts_are_exact_quick_picks() {
        for id in ["default", "opus", "sonnet[1m]", "opusplan", "fable", "haiku"] {
            assert!(claude_code_shortcut(id), "{id}");
        }
        for id in ["", "claude-opus-5-5", "opus-4", "default[2m]", "best"] {
            assert!(!claude_code_shortcut(id), "{id}");
        }
    }
}
