#![allow(clippy::unwrap_used, clippy::expect_used)]
use noli_gateway::{
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::SecretRef,
    caller::{CallerIdentity, CallerKind, Component, TokenScope},
    canonical::{UsageReport, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    ledger::{
        aggregate::{Bucket, Dimension, Machines, Quality, Query, UsageReader},
        store::GatewayStore,
        *,
    },
    policy::ScheduleMode,
    pricing::{
        PriceSource, PriceVersion, Pricing, Rates, Tier, card::PriceCard, compute, feed::Feed,
        normalize,
    },
    provider::{Channel, ProviderFamily},
    quota::{QuotaReader, native, probe},
    router::ReasonCode,
};
use serde_json::json;
use std::sync::Arc;
#[allow(dead_code)]
mod support;
#[path = "support/catalog.rs"]
mod pricing_catalog_support;
use http::Method;
use support::mock_upstream::{MockUpstream, Reply};
fn account(store: &GatewayStore, channel: Channel) -> AccountRecord {
    account_of(store, ProviderFamily::OpenAi, channel)
}
fn account_of(store: &GatewayStore, family: ProviderFamily, channel: Channel) -> AccountRecord {
    let id = AccountId::generate();
    let a = AccountRecord {
        id: id.clone(),
        secret: SecretRef::for_account(&id),
        family,
        channel,
        label: "Work".into(),
        plan: None,
        state: AccountState::Ready,
        origin: MachineId::new("machine-a"),
        sync: SecretSyncScope::Fleet,
        created_ms: 0,
        updated_ms: 0,
    };
    store.upsert(a.clone()).unwrap();
    a
}
fn request(machine: &str, at: i64, background: bool) -> NewRequest {
    NewRequest {
        id: RequestId::generate(),
        origin: MachineId::new(machine),
        caller: CallerIdentity {
            machine: MachineId::new(machine),
            kind: if background {
                CallerKind::Background {
                    component: Component::ThreadTitle,
                    task_id: "title-1".into(),
                }
            } else {
                CallerKind::ManagedSession {
                    thread_id: "thread".into(),
                    binding_id: "binding".into(),
                    native_session_id: "session".into(),
                }
            },
            scope: TokenScope {
                models: None,
                budget_usd_micros: None,
                expires_ms: i64::MAX,
            },
        },
        subagent_hint: None,
        project_id: Some("project".into()),
        fleet_project_id: None,
        client_protocol: WireProtocol::OpenAiResponses,
        requested_model: "model".into(),
        resolved_model: None,
        created_ms: at,
    }
}
fn attempt(r: &RequestId, a: &AccountRecord, n: u32, at: i64) -> NewAttempt {
    NewAttempt {
        id: AttemptId::generate(),
        request: r.clone(),
        n,
        account: a.id.clone(),
        provider: a.family,
        channel: a.channel.clone(),
        upstream_model: "model".into(),
        upstream_protocol: WireProtocol::OpenAiResponses,
        route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
        started_ms: at,
        injected_tools: Vec::new(),
    }
}
fn text_applicability() -> normalize::UsageApplicability {
    use normalize::Applicability::{Applicable, NotApplicable};
    normalize::UsageApplicability {
        cache_read: Applicable,
        cache_write_5m: NotApplicable,
        cache_write_1h: NotApplicable,
        reasoning: Applicable,
        images: NotApplicable,
        web_search_calls: NotApplicable,
        observed_output_images: None,
    }
}
fn usage() -> normalize::AccountingReport {
    normalize::account(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        Some(&json!({"input_tokens":100,"output_tokens":20})),
        &text_applicability(),
    )
}
fn outcome(
    status: AttemptStatus,
    at: i64,
    accounting: normalize::AccountingReport,
) -> AttemptOutcome {
    AttemptOutcome { failure: None, status,
    http_status: Some(200), error_class: None, retry_after_ms: None,
    upstream_response_id: Some("response".into()),
    usage: UsageReport {
        input: accounting.input.canonical(),
        output: accounting.output.canonical(),
        cache_read: accounting.cache_read.canonical(),
        cache_write: accounting.cache_write.canonical(),
        cache_write_5m: accounting.cache_write_5m.canonical(),
        cache_write_1h: accounting.cache_write_1h.canonical(),
        reasoning: accounting.reasoning.canonical(),
        images: accounting.images.canonical(),
        web_search_calls: accounting.web_search_calls.canonical(),
    },
    accounting,
    finished_ms: at, }
}
fn query() -> Query {
    Query {
        from_ms: 0,
        to_ms: i64::MAX,
        machines: Machines::Fleet,
        accounts: None,
        models: None,
        thread_id: None,
        component: None,
    }
}
fn rates(input: f64) -> Rates {
    Rates {
        input: Some(input),
        output: Some(2.0),
        cache_read: Some(0.1),
        ..Default::default()
    }
}
async fn complete(
    store: &GatewayStore,
    a: &AccountRecord,
    machine: &str,
    at: i64,
    background: bool,
) {
    let r = store
        .begin_request(request(machine, at, background))
        .await
        .unwrap();
    let id = store.begin_attempt(attempt(&r, a, 1, at)).await.unwrap();
    store.mark_first_byte(&id, at + 5);
    store
        .finish_attempt(&id, outcome(AttemptStatus::Succeeded, at + 20, usage()))
        .await
        .unwrap();
    store
        .finish_request(
            &r,
            RequestOutcome {
                status: RequestStatus::Succeeded,
                resolved_model: None,
                first_byte_ms: Some(at + 5),
                finished_ms: at + 20,
            },
        )
        .await
        .unwrap();
}
#[tokio::test]
async fn prices_pin_at_dispatch_and_subscription_is_never_a_charge() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    let subscription = account(&store, Channel::Subscription);
    let pricing = Pricing::new(store.clone());
    let first = pricing
        .set("openai/model".into(), rates(1.0), 0, 0)
        .unwrap();
    let r = store
        .begin_request(request("machine-a", 10, false))
        .await
        .unwrap();
    let a = store.begin_attempt(attempt(&r, &api, 1, 10)).await.unwrap();
    let second = pricing
        .set("openai/model".into(), rates(5.0), 20, 20)
        .unwrap();
    assert_ne!(first.id, second.id);
    assert!(
        pricing
            .set("openai/model".into(), rates(2.0), 19, 20)
            .is_err()
    );
    store
        .finish_attempt(&a, outcome(AttemptStatus::Succeeded, 30, usage()))
        .await
        .unwrap();
    complete(&store, &api, "machine-a", 30, false).await;
    complete(&store, &subscription, "machine-a", 40, false).await;
    let reader = UsageReader::new(store.clone(), MachineId::new("machine-a"));
    let t = reader.overview(query()).unwrap();
    assert_eq!(t.api.value(), Some(140 + 540));
    assert_eq!(t.subscription.value(), Some(540));
    assert_eq!(t.requests, 3);
    let pinned = store
        .write_blocking(move |c| {
            Ok(c.query_row(
                "SELECT price_card_id,cost_micros FROM attempts WHERE id=?1",
                [a.as_str()],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .unwrap())
        })
        .unwrap();
    assert_eq!(pinned, (first.id, 140));
    let mut sub = query();
    sub.accounts = Some(vec![subscription.id.to_string()]);
    assert_eq!(reader.overview(sub).unwrap().api.value(), Some(0));
    assert!(
        store
            .write_blocking(|c| Ok(c
                .execute("UPDATE price_cards SET card_json='{}'", [])
                .is_err()))
            .unwrap()
    );
}
#[test]
fn normalization_is_provider_specific_checked_and_evidence_based() {
    use normalize::{Counter, account};
    let app = text_applicability();
    let open = account(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiChat,
        Some(
            &json!({"prompt_tokens":100,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":40},"completion_tokens_details":{"reasoning_tokens":5}}),
        ),
        &app,
    );
    assert_eq!(
        (open.input, open.output, open.reasoning),
        (
            Counter::Reported(60),
            Counter::Reported(20),
            Counter::Reported(5)
        )
    );
    let claude = account(
        ProviderFamily::Anthropic,
        WireProtocol::AnthropicMessages,
        Some(
            &json!({"input_tokens":100,"output_tokens":20,"cache_read_input_tokens":40,"cache_creation_input_tokens":15,"cache_creation":{"ephemeral_5m_input_tokens":5,"ephemeral_1h_input_tokens":10}}),
        ),
        &app,
    );
    assert_eq!(
        (claude.input, claude.cache_write_1h),
        (Counter::Reported(100), Counter::Reported(10))
    );
    let gemini = account(
        ProviderFamily::Gemini,
        WireProtocol::GeminiGenerate,
        Some(
            &json!({"promptTokenCount":100,"candidatesTokenCount":20,"cachedContentTokenCount":40,"thoughtsTokenCount":5}),
        ),
        &app,
    );
    assert_eq!(
        (gemini.input, gemini.output),
        (Counter::Reported(60), Counter::Reported(25))
    );
    let bad = account(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        Some(
            &json!({"input_tokens":10,"output_tokens":5,"input_tokens_details":{"cached_tokens":11}}),
        ),
        &app,
    );
    assert_eq!(bad.input, Counter::Unknown);
    assert_eq!(
        account(
            ProviderFamily::OpenAi,
            WireProtocol::OpenAiResponses,
            None,
            &Default::default()
        ),
        Default::default()
    );
}
#[test]
fn strict_context_tiers_missing_rates_and_plan_ratio() {
    let card = PriceCard {
        model: "model".into(),
        rates: rates(1.0),
        tiers: vec![Tier {
            above_prompt_tokens: 100,
            rates: Rates {
                input: Some(3.0),
                ..Default::default()
            },
        }],
        unsupported_above: None,
        source: PriceSource::Feed,
    };
    let v = PriceVersion {
        id: card.id().unwrap(),
        card,
        effective_from_ms: 0,
    };
    assert_eq!(
        compute::compute(Some(&v), &usage(), &Channel::ApiKey { workspace_id: None }).cost_micros,
        Some(140)
    );
    let mut u = usage();
    u.input = normalize::Counter::Reported(101);
    assert_eq!(
        compute::compute(Some(&v), &u, &Channel::ApiKey { workspace_id: None }).cost_micros,
        Some(343)
    );
    u.input = normalize::Counter::Unknown;
    assert_eq!(
        compute::compute(Some(&v), &u, &Channel::ApiKey { workspace_id: None }).cost_micros,
        None
    );
    assert_eq!(
        compute::compute(Some(&v), &usage(), &Channel::Subscription).kind,
        CostKind::SubscriptionEquiv
    );
    assert_eq!(compute::plan_value_ratio(10.0, None, 1000), None);
    assert_eq!(
        compute::plan_value_ratio(10.0, Some(20.0), 2_629_800_000),
        Some(0.5)
    );
}
#[tokio::test]
async fn retries_survive_restart_as_one_request_and_missing_usage_stays_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    let r = store
        .begin_request(request("machine-a", 10, true))
        .await
        .unwrap();
    for n in 1..=3 {
        let id = store
            .begin_attempt(attempt(&r, &api, n, 10 + n as i64))
            .await
            .unwrap();
        if n < 3 {
            store
                .finish_attempt(
                    &id,
                    outcome(
                        AttemptStatus::FailedBeforeDelivery,
                        20 + n as i64,
                        normalize::account(
                            ProviderFamily::OpenAi,
                            WireProtocol::OpenAiResponses,
                            None,
                            &Default::default(),
                        ),
                    ),
                )
                .await
                .unwrap();
        }
    }
    drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    assert_eq!(store.recover(40).unwrap().attempts_interrupted, 1);
    let reader = UsageReader::new(store, MachineId::new("machine-a"));
    let t = reader.overview(query()).unwrap();
    assert_eq!((t.requests, t.attempts, t.failures), (1, 3, 3));
    assert_eq!(t.input.value(), None);
    assert!(matches!(t.input.quality(), Quality::Unknown));
    let (rows, _) = reader.requests(query(), None, 200).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].attempts.len(), 3);
    assert_eq!(rows[0].status, "interrupted");
    let components = reader.breakdown(query(), Dimension::Component, 20).unwrap();
    assert_eq!(components[0].key, "thread_title");
    assert_eq!(components[0].totals.attempts, 3);
}
// #177: model rows keep the raw recorded key (a historical shortcut such as
// `default` stays its own row; nothing guesses what it meant then) and carry
// the union of the providers that served them, from raw rows, local rollups
// and fleet rollups alike.
#[tokio::test]
async fn model_rows_keep_recorded_keys_and_union_their_providers() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let plan = account_of(&store, ProviderFamily::Anthropic, Channel::Subscription);
    let zen = account_of(&store, ProviderFamily::OpenCode, Channel::ApiKey { workspace_id: None });
    let report = || normalize::account(ProviderFamily::OpenAi, WireProtocol::OpenAiResponses, None, &Default::default());
    // One request falls back from a subscription shortcut to another provider;
    // another used the model directly.
    let r = store.begin_request(request("machine-a", 10, false)).await.unwrap();
    for (n, (a, model)) in [(&plan, "default"), (&zen, "claude-opus-5-5")].into_iter().enumerate() {
        let mut new = attempt(&r, a, n as u32 + 1, 11 + n as i64);
        new.upstream_model = model.into();
        let id = store.begin_attempt(new).await.unwrap();
        store.finish_attempt(&id, outcome(AttemptStatus::Succeeded, 20 + n as i64, report())).await.unwrap();
    }
    let r = store.begin_request(request("machine-a", 30, false)).await.unwrap();
    let mut new = attempt(&r, &plan, 1, 31);
    new.upstream_model = "claude-opus-5-5".into();
    let id = store.begin_attempt(new).await.unwrap();
    store.finish_attempt(&id, outcome(AttemptStatus::Succeeded, 40, report())).await.unwrap();
    // A peer's retained hour, recorded before this machine saw the model.
    store.write_blocking(|conn| {
        let key = serde_json::to_string(&("machine-b", "remote", "opencode_go", "claude-haiku-4-5", "Remote")).unwrap();
        let totals = noli_gateway::ledger::aggregate::Totals { requests: 1, attempts: 1, ..Default::default() };
        conn.execute("INSERT INTO fleet_usage_hourly(hour_ms,dimensions,totals) VALUES (?1,?2,?3)",
            rusqlite::params![3_600_000, key, serde_json::to_string(&totals).unwrap()])
            .map_err(|error| noli_gateway::store::StoreError::Database(error.to_string()))?;
        Ok(())
    }).unwrap();
    let reader = UsageReader::new(store.clone(), MachineId::new("machine-a"))
        .with_source(Arc::new(noli_gateway::replica::usage::FleetUsageSource::new("machine-a")));
    let rows = || reader.breakdown(query(), Dimension::Model, 20).unwrap().into_iter()
        .map(|row| (row.key, row.label, row.providers.into_iter().collect::<Vec<_>>(), row.totals.requests, row.totals.attempts))
        .collect::<Vec<_>>();
    let raw = rows();
    // A request counts toward its final attempt's model; the shortcut keeps its attempt.
    let owned = |key: &str, providers: &[&str], requests, attempts| {
        (key.to_owned(), key.to_owned(), providers.iter().map(|p| p.to_string()).collect::<Vec<_>>(), requests, attempts)
    };
    assert_eq!(raw, [
        owned("claude-opus-5-5", &["anthropic", "opencode"], 2, 2),
        owned("claude-haiku-4-5", &["opencode_go"], 1, 1),
        owned("default", &["anthropic"], 0, 1),
    ]);
    store.retain_usage(noli_gateway::ledger::retention::RAW_RETENTION_MS + 100, 10).await.unwrap();
    assert_eq!(rows(), raw, "compacted rows keep their keys and providers");
}
#[tokio::test]
async fn fleet_instance_scoping_keyset_pages_and_utc_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    complete(&store, &api, "machine-a", 3_599_999, false).await;
    complete(&store, &api, "machine-b", 3_600_000, false).await;
    complete(&store, &api, "machine-a", 7_200_000, true).await;
    let reader = UsageReader::new(store, MachineId::new("machine-a"));
    assert_eq!(reader.overview(query()).unwrap().requests, 3);
    let mut local = query();
    local.machines = Machines::ThisMachine;
    assert_eq!(reader.overview(local).unwrap().requests, 2);
    let rows = reader.breakdown(query(), Dimension::Machine, 10).unwrap();
    let mut one = query();
    one.machines = Machines::Only(vec![rows[0].key.clone()]);
    assert_eq!(reader.overview(one).unwrap().requests, 2);
    let mut q = query();
    q.to_ms = 7_200_000;
    let series = reader.series(q, Bucket::Hour).unwrap();
    assert_eq!(
        series.iter().map(|(at, _)| *at).collect::<Vec<_>>(),
        vec![0, 3_600_000]
    );
    assert_eq!(Bucket::Week.start(0), -259_200_000);
    assert_eq!(Bucket::Day.start(-1), -86_400_000);
    let (first, next) = reader.requests(query(), None, 2).unwrap();
    let (second, end) = reader.requests(query(), next, 2).unwrap();
    assert_eq!((first.len(), second.len()), (2, 1));
    assert!(end.is_none());
    let messages = reader
        .messages("thread".into(), vec!["response".into()])
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].2.attempts, 1);
}
#[tokio::test]
async fn retention_chunks_preserve_daily_totals_filters_and_open_work() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    Pricing::new(store.clone())
        .set("openai/model".into(), rates(1.0), 0, 0)
        .unwrap();
    for at in 1..=5 {
        complete(&store, &api, "machine-a", at, false).await;
    }
    store
        .begin_request(request("machine-a", 0, true))
        .await
        .unwrap();
    let reader = UsageReader::new(store.clone(), MachineId::new("machine-a"));
    let before = reader.overview(query()).unwrap();
    let now = noli_gateway::ledger::retention::RAW_RETENTION_MS + 100;
    assert_eq!(store.retain_usage(now, 2).await.unwrap().requests, 2);
    assert_eq!(reader.overview(query()).unwrap(), before);
    assert_eq!(store.retain_usage(now, 2).await.unwrap().requests, 2);
    assert_eq!(store.retain_usage(now, 2).await.unwrap().requests, 1);
    assert_eq!(store.retain_usage(now, 2).await.unwrap().requests, 0);
    assert_eq!(reader.overview(query()).unwrap(), before);
    let mut filtered = query();
    filtered.accounts = Some(vec![api.id.to_string()]);
    assert_eq!(reader.overview(filtered).unwrap().requests, 5);
    assert_eq!(reader.requests(query(), None, 200).unwrap().0.len(), 1);
}
#[tokio::test]
async fn feed_etag_304_zstd_and_offline_restart_preserve_last_good() {
    let upstream = MockUpstream::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let url = format!("{}/prices", upstream.base_url());
    let body =
        serde_json::to_vec(&json!({"openai":{"models":{"model":{"cost":{"input":1,"output":2}}}}}))
            .unwrap();
    let compressed = zstd::stream::encode_all(body.as_slice(), 1).unwrap();
    upstream.push(
        Method::GET,
        "/prices",
        Reply::bytes(http::StatusCode::OK, "application/zstd", compressed).header("ETag", "\"v1\""),
    );
    let feed = Feed::new(store.clone(), url.clone(), 100).unwrap();
    assert_eq!(feed.refresh(100).await.models, 1);
    upstream.push(
        Method::GET,
        "/prices",
        Reply::bytes(
            http::StatusCode::NOT_MODIFIED,
            "application/json",
            Vec::new(),
        ),
    );
    assert!(!feed.refresh(200).await.stale);
    assert_eq!(
        upstream.requests()[1].headers.get("if-none-match").unwrap(),
        "\"v1\""
    );
    assert_eq!(
        store
            .write_blocking(|c| Ok(c
                .query_row("SELECT COUNT(*) FROM price_versions", [], |r| r
                    .get::<_, u32>(0))
                .unwrap()))
            .unwrap(),
        1
    );
    drop(feed);
    drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let feed = Feed::new(store.clone(), url, 300).unwrap();
    assert_eq!(feed.status(300).models, 1);
    upstream.push(
        Method::GET,
        "/prices",
        Reply::json(http::StatusCode::OK, &json!({"bad":"shape"})),
    );
    assert!(feed.refresh(300).await.stale);
    assert!(
        Pricing::new(store)
            .at("openai/model", 400)
            .unwrap()
            .is_some()
    );
}
#[test]
fn quota_passive_probe_unknown_and_freshness_are_preserved() {
    let dir=tempfile::tempdir().unwrap();
    let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api=account(&store,Channel::Subscription);
    let reader=QuotaReader::new(store);
    let observation=native::parse(ProviderFamily::OpenAi,&json!({"rateLimits":{"primary":{"resetsAt":2000}}}),1000).unwrap().observation;
    assert_eq!(observation.source,noli_gateway::quota::QuotaSource::Passive);
    assert_eq!(observation.windows[0].used_bp,None);
    assert_eq!(observation.windows[0].limit_window_seconds,None);
    reader.observe(&api.id,observation).unwrap();
    assert!(!reader.windows(&api.id,1000).unwrap()[0].stale);
    assert!(reader.windows(&api.id,902000).unwrap()[0].stale);
    reader.observe(&api.id,native::parse(ProviderFamily::OpenAi,&json!({"rateLimitsByLimitId":null,
        "rateLimits":{"primary":{"usedPercent":42,"resetsAt":2000}}}),2000).unwrap().observation).unwrap();
    assert_eq!(reader.windows(&api.id,2000).unwrap()[0].window.used_bp,Some(4200));
    assert!(reader.windows(&api.id,2000000).unwrap()[0].stale);
    assert!(reader.windows(&api.id,-60000).unwrap()[0].stale);
    let claude=native::parse(ProviderFamily::Anthropic,&json!({"status":"allowed",
        "rateLimitType":"five_hour","resetsAt":1791331200}),2000).unwrap().observation;
    assert_eq!(claude.windows[0].used_bp,None);
    assert_eq!(claude.windows[0].resets_ms,Some(1791331200000));
}

#[test]
fn null_invalid_and_absent_usage_cannot_become_a_charge() {
    for payload in [
        json!({}),
        json!({"input_tokens":null,"output_tokens":20}),
        json!({"input_tokens":10,"output_tokens":null}),
        json!({"input_tokens":10,"output_tokens":20,"input_tokens_details":{"cached_tokens":null}}),
        json!({"input_tokens":10,"output_tokens":20,"images":-1}),
    ] {
        let card = PriceCard {
            model: "model".into(),
            rates: rates(1.0),
            tiers: vec![],
            unsupported_above: None,
            source: PriceSource::Feed,
        };
        let version = PriceVersion {
            id: card.id().unwrap(),
            card,
            effective_from_ms: 0,
        };
        let usage = normalize::account(
            ProviderFamily::OpenAi,
            WireProtocol::OpenAiResponses,
            Some(&payload),
            &text_applicability(),
        );
        assert_eq!(
            compute::compute(Some(&version), &usage, &Channel::ApiKey { workspace_id: None }).cost_micros,
            None
        );
    }
    let invalid = normalize::account(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        Some(&json!({"input_tokens":null})),
        &text_applicability(),
    );
    assert_eq!(invalid.input, normalize::Counter::Unknown);
}

#[tokio::test]
async fn origin_local_projects_only_coalesce_with_explicit_fleet_identity() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    for (machine, fleet) in [
        ("machine-a", None),
        ("machine-b", None),
        ("machine-a", Some("fleet-project")),
        ("machine-b", Some("fleet-project")),
    ] {
        let mut new = request(machine, 10, false);
        new.fleet_project_id = fleet.map(str::to_owned);
        let r = store.begin_request(new).await.unwrap();
        let a = store.begin_attempt(attempt(&r, &api, 1, 10)).await.unwrap();
        store
            .finish_attempt(&a, outcome(AttemptStatus::Succeeded, 20, usage()))
            .await
            .unwrap();
        store
            .finish_request(
                &r,
                RequestOutcome {
                    status: RequestStatus::Succeeded,
                    resolved_model: None,
                    first_byte_ms: None,
                    finished_ms: 20,
                },
            )
            .await
            .unwrap();
    }
    let reader = UsageReader::new(store.clone(), MachineId::new("machine-a"));
    let before = reader.breakdown(query(), Dimension::Project, 10).unwrap();
    assert_eq!(before.len(), 3);
    assert_eq!(
        before
            .iter()
            .find(|r| r.key == "fleet-project")
            .unwrap()
            .totals
            .requests,
        2
    );
    assert_eq!(
        store
            .retain_usage(noli_gateway::ledger::retention::RAW_RETENTION_MS + 100, 10)
            .await
            .unwrap()
            .requests,
        4
    );
    assert_eq!(
        reader
            .breakdown(query(), Dimension::Project, 10)
            .unwrap_err(),
        noli_gateway::store::StoreError::UsageDetailExpired
    );
}

#[tokio::test]
async fn retry_rollups_count_each_request_once_across_account_filters() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    let subscription = account(&store, Channel::Subscription);
    Pricing::new(store.clone())
        .set("openai/model".into(), rates(1.0), 0, 0)
        .unwrap();
    let r = store
        .begin_request(request("machine-a", 10, false))
        .await
        .unwrap();
    for (n, a) in [(1, &api), (2, &subscription), (3, &api)] {
        let id = store.begin_attempt(attempt(&r, a, n, 10)).await.unwrap();
        let status = if n == 3 {
            AttemptStatus::Succeeded
        } else {
            AttemptStatus::FailedBeforeDelivery
        };
        store
            .finish_attempt(&id, outcome(status, 20, usage()))
            .await
            .unwrap();
    }
    store
        .finish_request(
            &r,
            RequestOutcome {
                status: RequestStatus::Succeeded,
                resolved_model: None,
                first_byte_ms: None,
                finished_ms: 20,
            },
        )
        .await
        .unwrap();
    let reader = UsageReader::new(store.clone(), MachineId::new("machine-a"));
    let before = reader.overview(query()).unwrap();
    assert_eq!(
        (before.requests, before.attempts, before.failures),
        (1, 3, 2)
    );
    let mut filtered = query();
    filtered.accounts = Some(vec![api.id.to_string()]);
    assert_eq!(reader.overview(filtered.clone()).unwrap().attempts, 2);
    store
        .retain_usage(noli_gateway::ledger::retention::RAW_RETENTION_MS + 100, 10)
        .await
        .unwrap();
    assert_eq!(reader.overview(query()).unwrap(), before);
    let filtered = reader.overview(filtered).unwrap();
    assert_eq!((filtered.requests, filtered.attempts), (1, 2));
    assert_eq!(filtered.api.value(), Some(280));
    assert_eq!(filtered.subscription.value(), Some(0));
}

struct ProbeAccess;
#[async_trait::async_trait]
impl noli_gateway::auth::AccessProvider for ProbeAccess {
    async fn access(
        &self,
        _: &AccountId,
    ) -> Result<noli_gateway::auth::AccessGrant, noli_gateway::auth::AuthError> {
        Ok(noli_gateway::auth::AccessGrant { generation: Default::default(), scopes: Default::default(), header: noli_gateway::auth::AuthHeader::Bearer(zeroize::Zeroizing::new(
            "synthetic-quota-fixture".into(),
        )),
        expires_ms: None,
        })
    }
    fn invalidate(&self, _: &AccountId) {}
}

#[derive(Default)]
struct NativeUsage {
    replies: parking_lot::Mutex<std::collections::VecDeque<Result<serde_json::Value,noli_gateway::provider::ProviderError>>>,
    accounts: parking_lot::Mutex<Vec<AccountRecord>>,
}
impl NativeUsage {
    fn push(&self,value:serde_json::Value) { self.replies.lock().push_back(Ok(value)); }
    fn fail(&self,error:noli_gateway::provider::ProviderError) { self.replies.lock().push_back(Err(error)); }
    fn count(&self)->usize { self.accounts.lock().len() }
}
#[async_trait::async_trait]
impl probe::NativeQuotaClient for NativeUsage {
    async fn quota(&self,account:&noli_gateway::provider::AccountCtx,cancel:&tokio_util::sync::CancellationToken)
        ->Result<serde_json::Value,noli_gateway::provider::ProviderError> {
        if cancel.is_cancelled() { return Err(noli_gateway::provider::ProviderError::Cancelled); }
        assert_eq!(account.record.channel,Channel::Subscription);
        self.accounts.lock().push(account.record.clone());
        self.replies.lock().pop_front().expect("unexpected native usage call")
    }
}

struct ProbeSettings(Arc<GatewayStore>, Option<bool>);
impl noli_gateway::auth::lifecycle::AccountSettings for ProbeSettings {
    fn rule(
        &self,
        id: &AccountId,
    ) -> Result<noli_gateway::policy::AccountRule, noli_gateway::store::StoreError> {
        let mut rule = self
            .0
            .policy()?
            .policy
            .accounts
            .get(id)
            .cloned()
            .unwrap_or_default();
        if let Some(enabled) = self.1 {
            rule.enabled = enabled;
        }
        Ok(rule)
    }
    fn put_rule(
        &self,
        id: &AccountId,
        rule: noli_gateway::policy::AccountRule,
    ) -> Result<(), noli_gateway::store::StoreError> {
        let snapshot = self.0.policy()?;
        let mut policy = snapshot.policy;
        policy.accounts.insert(id.clone(), rule);
        self.0.set_policy(snapshot.revision, policy).map(|_| ())
    }
    fn model_count(&self, id: &AccountId) -> Result<u32, noli_gateway::store::StoreError> {
        Ok(self
            .0
            .catalog_snapshot(id)?
            .map_or(0, |s| s.models.len() as u32))
    }
    fn quota(
        &self,
        id: &AccountId,
        now: i64,
    ) -> Result<Vec<noli_gateway::quota::ObservedWindow>, noli_gateway::store::StoreError> {
        QuotaReader::new(self.0.clone()).windows(id, now)
    }
    fn put_models(
        &self,
        id: &AccountId,
        models: Vec<noli_gateway::provider::DiscoveredModel>,
    ) -> Result<(), noli_gateway::store::StoreError> {
        self.0.save_catalog_snapshot(id, 0, Some(models))
    }
}

#[tokio::test]
async fn active_native_quota_reads_keep_last_good_and_never_retry_or_dispatch_ineligible_accounts() {
    let native=Arc::new(NativeUsage::default());
    let dir=tempfile::tempdir().unwrap();
    let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
    let mut a=account(&store,Channel::Subscription);
    let worker=probe::ProbeWorker::new(store.clone(),Arc::new(ProbeAccess),
        Arc::new(ProbeSettings(store.clone(),None)),native.clone()).unwrap();
    native.push(json!({"rateLimitsByLimitId":null,"rateLimits":{"primary":{"usedPercent":25,"resetsAt":1000}}}));
    worker.probe(&a,100).await.unwrap();
    let reader=QuotaReader::new(store.clone());
    assert_eq!(reader.windows(&a.id,100).unwrap()[0].window.used_bp,Some(2500));
    native.push(json!({"unknown":true}));
    assert!(worker.probe(&a,200).await.is_err());
    assert_eq!(reader.windows(&a.id,200).unwrap()[0].observed_ms,100);
    native.fail(noli_gateway::provider::ProviderError::Transport("synthetic native failure".into()));
    assert!(worker.probe(&a,300).await.is_err());
    assert_eq!(native.count(),3,"native failure is never retried invisibly");
    assert_eq!(reader.windows(&a.id,300).unwrap()[0].observed_ms,100);
    a.state=AccountState::Disabled;
    store.upsert(a.clone()).unwrap();
    worker.probe(&a,400).await.unwrap();
    assert_eq!(native.count(),3);
    // Claude usage checks are on by default; turning them off stops this machine's reads.
    a.state=AccountState::Ready; a.family=ProviderFamily::Anthropic;
    store.upsert(a.clone()).unwrap();
    native.push(json!({"rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":25,"resets_at":null}}}));
    worker.probe(&a,500).await.unwrap();
    assert_eq!(native.count(),4);
    let mut policy=store.policy().unwrap();
    policy.policy.background_usage_polling=false;
    store.set_policy(policy.revision,policy.policy).unwrap();
    worker.probe(&a,600).await.unwrap();
    assert_eq!(native.count(),4,"Claude usage checks turned off never read");
    a.family=ProviderFamily::OpenAi; a.channel=Channel::ApiKey { workspace_id: None };
    store.upsert(a.clone()).unwrap();
    worker.probe(&a,700).await.unwrap();
    assert_eq!(native.count(),4,"metered API accounts never enter native subscription reads");
}

#[tokio::test]
async fn price_versions_reject_deletion_and_a_dispatch_without_prices_stays_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    let r = store
        .begin_request(request("machine-a", 10, false))
        .await
        .unwrap();
    let a = store.begin_attempt(attempt(&r, &api, 1, 10)).await.unwrap();
    Pricing::new(store.clone())
        .set("openai/model".into(), rates(1.0), 20, 20)
        .unwrap();
    store
        .finish_attempt(&a, outcome(AttemptStatus::Succeeded, 30, usage()))
        .await
        .unwrap();
    assert_eq!(
        UsageReader::new(store.clone(), MachineId::new("machine-a"))
            .overview(query())
            .unwrap()
            .api
            .value(),
        None
    );
    store
        .write_blocking(|c| {
            assert!(c.execute("DELETE FROM price_versions", []).is_err());
            assert!(c.execute("DELETE FROM price_cards", []).is_err());
            Ok(())
        })
        .unwrap();
}

struct ReplicaUsage(Vec<noli_gateway::ledger::aggregate::RequestDetail>);
impl noli_gateway::ledger::aggregate::UsageSource for ReplicaUsage {
    fn bundles(
        &self,
        _: &rusqlite::Connection,
        q: &Query,
    ) -> Result<Vec<noli_gateway::ledger::aggregate::Bundle>, noli_gateway::store::StoreError> {
        Ok(self
            .0
            .iter()
            .filter(|r| r.cursor.at_ms >= q.from_ms && r.cursor.at_ms < q.to_ms)
            .map(|r| r.bundle.clone())
            .collect())
    }
    fn requests(
        &self,
        _: &rusqlite::Connection,
        q: &Query,
        response_ids_json: Option<&str>,
    ) -> Result<Vec<noli_gateway::ledger::aggregate::RequestDetail>, noli_gateway::store::StoreError>
    {
        let response_ids: Option<Vec<String>> = response_ids_json
            .map(serde_json::from_str)
            .transpose()
            .map_err(|error| noli_gateway::store::StoreError::Database(error.to_string()))?;
        Ok(self
            .0
            .iter()
            .filter(|r| r.cursor.at_ms >= q.from_ms && r.cursor.at_ms < q.to_ms)
            .filter(|r| response_ids.as_ref().is_none_or(|ids| r.attempts.iter().any(|a| a.response_id.as_ref().is_some_and(|id| ids.contains(id)))))
            .cloned()
            .collect())
    }
}

#[tokio::test]
async fn attached_fleet_source_obeys_shared_scopes_filters_and_pagination() {
    let local_dir = tempfile::tempdir().unwrap();
    let remote_dir = tempfile::tempdir().unwrap();
    let local = Arc::new(GatewayStore::open(local_dir.path()).unwrap());
    let remote = Arc::new(GatewayStore::open(remote_dir.path()).unwrap());
    let local_account = account(&local, Channel::ApiKey { workspace_id: None });
    let remote_account = account(&remote, Channel::Subscription);
    complete(&local, &local_account, "machine-a", 10, false).await;
    complete(&remote, &remote_account, "machine-b", 10, false).await;
    let source = UsageReader::new(remote, MachineId::new("machine-b"))
        .requests(query(), None, 200)
        .unwrap()
        .0;
    let reader = UsageReader::new(local, MachineId::new("machine-a"))
        .with_source(Arc::new(ReplicaUsage(source)));
    assert_eq!(reader.overview(query()).unwrap().requests, 2);
    let mut scope = query();
    scope.machines = Machines::ThisMachine;
    assert_eq!(reader.overview(scope).unwrap().requests, 1);
    let mut scope = query();
    scope.machines = Machines::Only(vec!["machine-b".into()]);
    assert_eq!(reader.overview(scope.clone()).unwrap().requests, 1);
    scope.accounts = Some(vec![local_account.id.to_string()]);
    assert_eq!(reader.overview(scope).unwrap().requests, 0);
    let (first, next) = reader.requests(query(), None, 1).unwrap();
    let (second, next) = reader.requests(query(), next, 1).unwrap();
    assert!(next.is_none());
    assert_ne!(first[0].cursor.machine_id, second[0].cursor.machine_id);
    assert_eq!(
        reader
            .breakdown(query(), Dimension::Project, 10)
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn refreshed_feed_versions_preserve_history_and_user_overrides() {
    let upstream = MockUpstream::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let feed = Feed::new(store.clone(), format!("{}/prices", upstream.base_url()), 0).unwrap();
    let pricing = Pricing::new(store);
    for (at, input) in [(100, 1), (200, 2)] {
        upstream.push(
            Method::GET,
            "/prices",
            Reply::json(
                http::StatusCode::OK,
                &json!({"openai":{"models":{"model":{"cost":{"input":input,"output":2}}}}}),
            ),
        );
        assert!(!feed.refresh(at).await.stale);
    }
    assert!(pricing.at("openai/model", 99).unwrap().is_none());
    assert_eq!(
        pricing
            .at("openai/model", 199)
            .unwrap()
            .unwrap()
            .card
            .rates
            .input,
        Some(1.0)
    );
    assert_eq!(
        pricing
            .at("openai/model", 200)
            .unwrap()
            .unwrap()
            .card
            .rates
            .input,
        Some(2.0)
    );
    pricing
        .set("openai/model".into(), rates(7.0), 250, 200)
        .unwrap();
    upstream.push(
        Method::GET,
        "/prices",
        Reply::json(
            http::StatusCode::OK,
            &json!({"openai":{"models":{"model":{"cost":{"input":3,"output":2}}}}}),
        ),
    );
    assert!(!feed.refresh(300).await.stale);
    assert_eq!(
        pricing
            .at("openai/model", 300)
            .unwrap()
            .unwrap()
            .card
            .rates
            .input,
        Some(7.0)
    );
    assert_eq!(
        pricing
            .at("openai/model", 199)
            .unwrap()
            .unwrap()
            .card
            .rates
            .input,
        Some(1.0)
    );
}

#[test]
fn catalog_tiers_are_strict_and_invalid_rates_fail_closed() {
    let cards=noli_gateway::pricing::feed::parse(&serde_json::to_vec(&json!({"openai":{"models":{"model":{"cost":{"input":1,"output":2,"cache_write":3,"tiers":[{"tier":{"type":"context","size":100},"input":4}]}}}}})).unwrap()).unwrap();
    assert_eq!(cards[0].rates.cache_write, Some(3.0));
    assert_eq!(cards[0].rates.cache_write_5m, None);
    assert_eq!(
        cards[0].tiers[0].rates.inherit(&cards[0].rates).output,
        Some(2.0)
    );
    for cost in [
        json!({"input":-1}),
        json!({"input":"1"}),
        json!({"input":1,"tiers":[{"tier":{"type":"context","size":0}}]}),
    ] {
        assert!(
            noli_gateway::pricing::feed::parse(
                &serde_json::to_vec(&json!({"openai":{"models":{"model":{"cost":cost}}}})).unwrap()
            )
            .is_err()
        );
    }
    let compressed = zstd::stream::encode_all(
        vec![0; noli_gateway::pricing::feed::MAX_BYTES + 1].as_slice(),
        1,
    )
    .unwrap();
    assert!(noli_gateway::pricing::feed::decode(compressed).is_err());
}

#[test]
fn omitted_optional_buckets_require_native_contract_and_explicit_applicability() {
    use normalize::{Applicability, Counter, account};
    let app = text_applicability();
    for (family, protocol, payload) in [
        (
            ProviderFamily::OpenAi,
            WireProtocol::OpenAiChat,
            json!({"prompt_tokens":10,"completion_tokens":2}),
        ),
        (
            ProviderFamily::OpenAi,
            WireProtocol::OpenAiResponses,
            json!({"input_tokens":10,"output_tokens":2}),
        ),
        (
            ProviderFamily::OpenAi,
            WireProtocol::CodexResponses,
            json!({"input_tokens":10,"output_tokens":2}),
        ),
        (
            ProviderFamily::Gemini,
            WireProtocol::GeminiGenerate,
            json!({"promptTokenCount":10,"candidatesTokenCount":2}),
        ),
    ] {
        let r = account(family, protocol, Some(&payload), &app);
        assert_eq!(
            (r.input, r.output),
            (Counter::Reported(10), Counter::Reported(2))
        );
        assert_eq!(
            (r.cache_read, r.reasoning),
            (Counter::ZeroByContract, Counter::ZeroByContract)
        );
        assert_eq!(
            (
                r.cache_write_5m,
                r.cache_write_1h,
                r.images,
                r.web_search_calls
            ),
            (
                Counter::NotApplicable,
                Counter::NotApplicable,
                Counter::NotApplicable,
                Counter::NotApplicable
            )
        );
        let unknown = account(family, protocol, Some(&payload), &Default::default());
        assert_eq!(
            (unknown.cache_read, unknown.reasoning, unknown.images),
            (Counter::Unknown, Counter::Unknown, Counter::Unknown)
        );
    }
    let compatible = account(
        ProviderFamily::OpenAiCompatible,
        WireProtocol::OpenAiChat,
        Some(&json!({"prompt_tokens":10,"completion_tokens":2})),
        &app,
    );
    assert_eq!(compatible.cache_read, Counter::Unknown);
    let mut app = app;
    app.web_search_calls = Applicability::Applicable;
    app.cache_write_5m = Applicability::Applicable;
    app.cache_write_1h = Applicability::Applicable;
    let claude = account(
        ProviderFamily::Anthropic,
        WireProtocol::AnthropicMessages,
        Some(&json!({"input_tokens":10,"output_tokens":2})),
        &app,
    );
    assert_eq!(
        (claude.cache_read, claude.web_search_calls),
        (Counter::ZeroByContract, Counter::ZeroByContract)
    );
    assert_eq!(
        (
            claude.cache_write_5m,
            claude.cache_write_1h,
            claude.reasoning
        ),
        (Counter::Unknown, Counter::Unknown, Counter::Unknown)
    );
    let explicit = account(
        ProviderFamily::OpenAi,
        WireProtocol::OpenAiResponses,
        Some(
            &json!({"input_tokens":10,"output_tokens":2,"input_tokens_details":{"cached_tokens":0}}),
        ),
        &Default::default(),
    );
    assert_eq!(explicit.cache_read, Counter::Reported(0));
    for details in [json!(null), json!("invalid"), json!(-1)] {
        let report = account(
            ProviderFamily::OpenAi,
            WireProtocol::OpenAiResponses,
            Some(&json!({"input_tokens":10,"output_tokens":2,"input_tokens_details":details})),
            &text_applicability(),
        );
        assert_eq!(report.cache_read, Counter::Unknown);
    }
    let report = usage();
    assert_eq!(
        report.cache_read.canonical(),
        noli_gateway::canonical::Count::Unknown
    );
}

#[test]
fn observed_image_outputs_fill_only_absent_provider_counts() {
    use normalize::{Applicability, Counter, UsageApplicability};
    let app = UsageApplicability {
        images: Applicability::Applicable,
        observed_output_images: Some(3),
        ..Default::default()
    };
    let count = |usage: Option<&serde_json::Value>| {
        normalize::account(
            ProviderFamily::OpenAi,
            WireProtocol::OpenAiResponses,
            usage,
            &app,
        )
        .images
    };
    assert_eq!(count(None), Counter::Estimated(3));
    assert_eq!(count(Some(&json!({}))), Counter::Estimated(3));
    for (value, expected) in [
        (json!(0), Counter::Reported(0)),
        (json!(2), Counter::Reported(2)),
        (json!(null), Counter::Unknown),
        (json!(-1), Counter::Unknown),
        (json!("invalid"), Counter::Unknown),
    ] {
        assert_eq!(count(Some(&json!({"images": value}))), expected);
    }
    for malformed in [json!(null), json!("invalid"), json!([])] {
        assert_eq!(count(Some(&malformed)), Counter::Unknown);
    }
    let mut serialized = serde_json::to_value(app).unwrap();
    serialized
        .as_object_mut()
        .unwrap()
        .remove("observed_output_images");
    assert_eq!(
        serde_json::from_value::<UsageApplicability>(serialized)
            .unwrap()
            .observed_output_images,
        None
    );
}

#[tokio::test]
async fn accounting_basis_survives_restart_and_compaction_without_repricing() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    Pricing::new(store.clone())
        .set("openai/model".into(), rates(1.0), 0, 0)
        .unwrap();
    complete(&store, &api, "machine-a", 10, false).await;
    let report: normalize::AccountingReport = store
        .write_blocking(|c| {
            let raw: String = c
                .query_row("SELECT accounting_json FROM attempts", [], |r| r.get(0))
                .unwrap();
            Ok(serde_json::from_str(&raw).unwrap())
        })
        .unwrap();
    assert_eq!(report.cache_read, normalize::Counter::ZeroByContract);
    assert_eq!(report.images, normalize::Counter::NotApplicable);
    drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let reader = UsageReader::new(store.clone(), MachineId::new("machine-a"));
    let before = reader.overview(query()).unwrap();
    assert_eq!(before.api.value(), Some(140));
    assert_eq!(before.cache_read.zero_by_contract, 1);
    assert_eq!(before.cache_write.not_applicable, 1);
    store
        .retain_usage(noli_gateway::ledger::retention::RAW_RETENTION_MS + 100, 10)
        .await
        .unwrap();
    assert_eq!(reader.overview(query()).unwrap(), before);
}

#[test]
fn cache_write_aggregate_never_invents_ttl_attribution() {
    use normalize::{Applicability, Counter};
    let mut app = text_applicability();
    app.cache_write_5m = Applicability::Applicable;
    app.cache_write_1h = Applicability::Applicable;
    for (fields, total, five, hour) in [
        (
            json!({"cache_creation_input_tokens":10}),
            Counter::Reported(10),
            Counter::Unknown,
            Counter::Unknown,
        ),
        (
            json!({"cache_creation_input_tokens":0}),
            Counter::Reported(0),
            Counter::Unknown,
            Counter::Unknown,
        ),
        (
            json!({"cache_creation_input_tokens":10,"cache_creation":{"ephemeral_5m_input_tokens":3}}),
            Counter::Reported(10),
            Counter::Reported(3),
            Counter::Unknown,
        ),
        (
            json!({"cache_creation_input_tokens":10,"cache_creation":{"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":7}}),
            Counter::Reported(10),
            Counter::Reported(3),
            Counter::Reported(7),
        ),
        (
            json!({"cache_creation_input_tokens":10,"cache_creation":{"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":4}}),
            Counter::Reported(10),
            Counter::Unknown,
            Counter::Unknown,
        ),
        (
            json!({"cache_creation":{"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":7}}),
            Counter::Reported(10),
            Counter::Reported(3),
            Counter::Reported(7),
        ),
        (
            json!({"cache_creation":{"ephemeral_5m_input_tokens":3}}),
            Counter::Unknown,
            Counter::Reported(3),
            Counter::Unknown,
        ),
        (
            json!({"cache_creation_input_tokens":null,"cache_creation":{"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":7}}),
            Counter::Unknown,
            Counter::Reported(3),
            Counter::Reported(7),
        ),
        (
            json!({"cache_creation_input_tokens":-1}),
            Counter::Unknown,
            Counter::Unknown,
            Counter::Unknown,
        ),
        (
            json!({"cache_creation":{"ephemeral_5m_input_tokens":u64::MAX,"ephemeral_1h_input_tokens":1}}),
            Counter::Unknown,
            Counter::Reported(u64::MAX),
            Counter::Reported(1),
        ),
    ] {
        let mut raw = json!({"input_tokens":100,"output_tokens":20});
        raw.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let report = normalize::account(
            ProviderFamily::Anthropic,
            WireProtocol::AnthropicMessages,
            Some(&raw),
            &app,
        );
        assert_eq!(
            (
                report.cache_write,
                report.cache_write_5m,
                report.cache_write_1h
            ),
            (total, five, hour),
            "{raw}"
        );
    }
    app.cache_write_1h = Applicability::NotApplicable;
    let report = normalize::account(
        ProviderFamily::Anthropic,
        WireProtocol::AnthropicMessages,
        Some(&json!({"input_tokens":100,"output_tokens":20,"cache_creation_input_tokens":10})),
        &app,
    );
    assert_eq!(
        (
            report.cache_write,
            report.cache_write_5m,
            report.cache_write_1h
        ),
        (
            Counter::Reported(10),
            Counter::Unknown,
            Counter::NotApplicable
        )
    );
}

#[test]
fn cache_write_pricing_uses_ttl_or_explicit_default_without_double_counting() {
    use normalize::{Applicability, Counter};
    let mut app = text_applicability();
    app.cache_write_5m = Applicability::Applicable;
    app.cache_write_1h = Applicability::Applicable;
    let mut report = normalize::account(
        ProviderFamily::Anthropic,
        WireProtocol::AnthropicMessages,
        Some(&json!({"input_tokens":100,"output_tokens":20,"cache_creation_input_tokens":10})),
        &app,
    );
    let mut version = PriceVersion {
        id: "test-card".into(),
        effective_from_ms: 0,
        card: PriceCard {
            model: "anthropic/model".into(),
            source: PriceSource::Feed,
            unsupported_above: None,
            rates: Rates {
                cache_write: Some(3.0),
                cache_write_5m: Some(2.0),
                cache_write_1h: Some(5.0),
                ..rates(1.0)
            },
            tiers: vec![Tier {
                above_prompt_tokens: 110,
                rates: Rates {
                    input: Some(4.0),
                    ..Default::default()
                },
            }],
        },
    };
    assert_eq!(
        compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros,
        Some(170)
    );
    report.cache_write_5m = Counter::Reported(3);
    report.cache_write_1h = Counter::Reported(7);
    assert_eq!(
        compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros,
        Some(181)
    );
    version.card.rates.cache_write_1h = None;
    assert_eq!(
        compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros,
        None
    );
    report.cache_write_1h = Counter::Unknown;
    assert_eq!(
        compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros,
        Some(170)
    );
    version.card.rates.cache_write = None;
    assert_eq!(
        compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros,
        None
    );
    version.card.rates.cache_write = Some(3.0);
    report.cache_write = Counter::Estimated(11);
    assert_eq!(
        compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros,
        Some(473)
    );
    report.cache_write = Counter::Unknown;
    assert_eq!(
        compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros,
        None
    );
    report.cache_write = Counter::Reported(0);
    report.cache_write_5m = Counter::Unknown;
    version.card.rates.cache_write = None;
    assert_eq!(
        compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros,
        Some(140)
    );
}

#[tokio::test]
async fn aggregate_cache_writes_keep_quality_across_queries_restart_and_retention() {
    use noli_gateway::canonical::Count;
    use normalize::{Applicability, Counter};
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    Pricing::new(store.clone())
        .set(
            "openai/model".into(),
            Rates {
                cache_write: Some(3.0),
                ..rates(1.0)
            },
            0,
            0,
        )
        .unwrap();
    let mut app = text_applicability();
    app.cache_write_5m = Applicability::Applicable;
    app.cache_write_1h = Applicability::Applicable;
    let mut ids = Vec::new();
    for (n, total) in [
        Counter::Reported(10),
        Counter::Reported(0),
        Counter::Estimated(7),
        Counter::Unknown,
    ]
    .into_iter()
    .enumerate()
    {
        let at = n as i64 + 1;
        let r = store
            .begin_request(request("machine-a", at, false))
            .await
            .unwrap();
        let id = store.begin_attempt(attempt(&r, &api, 1, at)).await.unwrap();
        let mut report = normalize::account(
            ProviderFamily::Anthropic,
            WireProtocol::AnthropicMessages,
            Some(&json!({"input_tokens":100,"output_tokens":20,"cache_creation_input_tokens":10})),
            &app,
        );
        // Exercise persisted estimated/unknown quality independently of native normalization.
        report.cache_write = total;
        store
            .finish_attempt(&id, outcome(AttemptStatus::Succeeded, at + 20, report))
            .await
            .unwrap();
        store
            .finish_request(
                &r,
                RequestOutcome {
                    status: RequestStatus::Succeeded,
                    resolved_model: None,
                    first_byte_ms: None,
                    finished_ms: at + 20,
                },
            )
            .await
            .unwrap();
        ids.push((id, total.canonical()));
    }
    // A pre-accounting row has canonical aggregate evidence, not accounting_json.
    let legacy = ids[2].0.clone();
    store
        .write_blocking(move |conn| {
            conn.execute(
                "UPDATE attempts SET accounting_json=NULL WHERE id=?1",
                [legacy.as_str()],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
    drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    for (id, total) in ids {
        let u = store.attempt_usage(&id).unwrap().unwrap();
        assert_eq!(
            (u.cache_write, u.cache_write_5m, u.cache_write_1h),
            (total, Count::Unknown, Count::Unknown)
        );
    }
    let reader = UsageReader::new(store.clone(), MachineId::new("machine-a"));
    let before = reader.overview(query()).unwrap();
    assert_eq!(
        (
            before.cache_write.value(),
            before.cache_write.known,
            before.cache_write.unknown,
            before.cache_write.estimated
        ),
        (Some(17), 3, 1, 1)
    );
    assert!(matches!(before.cache_write.quality(), Quality::Partial));
    assert_eq!(
        (before.cache_write_5m.unknown, before.cache_write_1h.unknown),
        (4, 4)
    );
    assert_eq!(
        (before.api.value(), before.api.unknown),
        (Some(170 + 140 + 161), 1)
    );
    assert_eq!(
        reader.breakdown(query(), Dimension::Machine, 10).unwrap()[0].totals,
        before
    );
    let mut daily = reader.series(query(), Bucket::Day).unwrap().remove(0).1;
    daily.interval = before.interval;
    assert_eq!(daily, before);
    assert_eq!(
        reader
            .messages("thread".into(), vec!["response".into()])
            .unwrap()[0]
            .2
            .cache_write,
        before.cache_write
    );
    let now = noli_gateway::ledger::retention::RAW_RETENTION_MS + 100;
    assert_eq!(store.retain_usage(now, 2).await.unwrap().requests, 2);
    assert_eq!(reader.overview(query()).unwrap(), before);
    assert_eq!(store.retain_usage(now, 2).await.unwrap().requests, 2);
    assert_eq!(reader.overview(query()).unwrap(), before);
    assert!(reader.requests(query(), None, 200).unwrap().0.is_empty());
    drop(reader);
    drop(store);
    let reopened = Arc::new(GatewayStore::open(dir.path()).unwrap());
    assert_eq!(
        UsageReader::new(reopened, MachineId::new("machine-a"))
            .overview(query())
            .unwrap(),
        before
    );
}

#[tokio::test]
async fn retained_ranges_preserve_hours_then_explicitly_widen_to_days() {
    use noli_gateway::ledger::{
        aggregate::{Interval, Resolution},
        retention::{HOURLY_RETENTION_MS, RAW_RETENTION_MS},
    };
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    for at in [3_600_000, 72_000_000] {
        complete(&store, &api, "machine-a", at, false).await;
    }
    let reader = UsageReader::new(store.clone(), MachineId::new("machine-a"));
    let mut hour = query();
    hour.from_ms = 3_600_000;
    hour.to_ms = 7_200_000;
    let before = reader.overview(hour.clone()).unwrap();
    let mut day = query();
    day.to_ms = 86_400_000;
    let series = reader.series(day.clone(), Bucket::Hour).unwrap();
    store
        .retain_usage(RAW_RETENTION_MS + 86_400_000 + 1000, 200)
        .await
        .unwrap();
    assert_eq!(reader.overview(hour.clone()).unwrap(), before);
    assert_eq!(reader.series(day.clone(), Bucket::Hour).unwrap(), series);
    let mut partial = hour.clone();
    partial.from_ms += 100;
    partial.to_ms -= 100;
    let widened = reader.overview(partial).unwrap();
    assert_eq!(widened.requests, 1);
    assert_eq!(
        widened.interval,
        Some(Interval {
            resolution: Resolution::Hour,
            start_ms: 3_600_000,
            end_ms: 7_200_000
        })
    );
    store
        .retain_usage(HOURLY_RETENTION_MS + 2 * 86_400_000, 200)
        .await
        .unwrap();
    let daily = reader.overview(hour).unwrap();
    assert_eq!(daily.requests, 2);
    assert_eq!(
        daily.interval,
        Some(Interval {
            resolution: Resolution::Day,
            start_ms: 0,
            end_ms: 86_400_000
        })
    );
    let points = reader.series(day, Bucket::Hour).unwrap();
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].1.interval, daily.interval);
    assert_eq!(points[0].1.requests, 2);
}

#[tokio::test]
async fn retained_cardinality_is_bounded_by_ui_dimensions_and_histogram_bins() {
    use noli_gateway::ledger::retention::HOURLY_RETENTION_MS;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    for n in 0..128 {
        let mut new = request("machine-a", 1000, true);
        new.caller.kind = CallerKind::Background {
            component: Component::ThreadTitle,
            task_id: format!("task-{n}"),
        };
        let r = store.begin_request(new).await.unwrap();
        let id = store
            .begin_attempt(attempt(&r, &api, 1, 1000))
            .await
            .unwrap();
        store.mark_first_byte(&id, 1000 + n);
        store
            .finish_attempt(&id, outcome(AttemptStatus::Succeeded, 1001 + n, usage()))
            .await
            .unwrap();
        store
            .finish_request(
                &r,
                RequestOutcome {
                    status: RequestStatus::Succeeded,
                    resolved_model: None,
                    first_byte_ms: None,
                    finished_ms: 1001 + n,
                },
            )
            .await
            .unwrap();
    }
    store
        .retain_usage(HOURLY_RETENTION_MS + 86_400_000, 200)
        .await
        .unwrap();
    let (rows, payload): (u32, String) = store
        .write_blocking(|conn| {
            Ok(conn
                .query_row(
                    "SELECT count(*),group_concat(dimensions) FROM usage_daily",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap())
        })
        .unwrap();
    assert_eq!(rows, 1);
    assert!(!payload.contains("task-"));
    let totals = UsageReader::new(store, MachineId::new("machine-a"))
        .overview(query())
        .unwrap();
    assert_eq!((totals.requests, totals.attempts), (128, 128));
    assert!(totals.latency.len() <= 34 && totals.ttft.len() <= 34);
    let bucket = noli_gateway::ledger::aggregate::histogram_bucket;
    assert_eq!(bucket(0), 0);
    assert_eq!(bucket(u32::MAX), u32::MAX);
    let bins = [0, u32::MAX]
        .into_iter()
        .chain((0..32).map(|shift| 1 << shift))
        .map(bucket)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(bins.len(), 34);
    assert_eq!(totals.latency.values().sum::<u64>(), 128);
}

#[tokio::test]
async fn quota_probe_uses_bound_identity_and_effective_enablement() {
    use noli_gateway::auth::lifecycle::AccountSettings;
    let native=Arc::new(NativeUsage::default());
    let dir=tempfile::tempdir().unwrap();
    let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api=account(&store,Channel::Subscription);
    let settings=Arc::new(ProbeSettings(store.clone(),None));
    let worker=probe::ProbeWorker::new(store.clone(),Arc::new(ProbeAccess),settings.clone(),native.clone()).unwrap();
    settings.put_rule(&api.id,noli_gateway::policy::AccountRule {enabled:false,..Default::default()}).unwrap();
    worker.probe(&api,100).await.unwrap();
    assert_eq!(native.count(),0);
    settings.put_rule(&api.id,Default::default()).unwrap();
    let local_disabled=probe::ProbeWorker::new(store.clone(),Arc::new(ProbeAccess),
        Arc::new(ProbeSettings(store.clone(),Some(false))),native.clone()).unwrap();
    local_disabled.probe(&api,100).await.unwrap();
    assert_eq!(native.count(),0);
    native.push(json!({"rateLimitsByLimitId":null,"rateLimits":{"primary":{"usedPercent":25,"resetsAt":3600}}}));
    worker.probe(&api,200).await.unwrap();
    assert_eq!(native.accounts.lock()[0],api,"native host receives the selected account, not request-supplied identity headers");
    assert_eq!(QuotaReader::new(store.clone()).windows(&api.id,200).unwrap()[0].window.used_bp,Some(2500));
    store.remove(&api.id).unwrap();
    worker.probe(&api,300).await.unwrap();
    assert_eq!(native.count(),1);
}

#[tokio::test]
async fn dynamic_native_boundaries_flat_unknown_defaults_freshness_and_history() {
    use noli_gateway::{catalog::CatalogStore, policy::{RoutingPolicy, ModelPattern, ModelRule, AccountRule}};
    use pricing_catalog_support::{MockAdapter, model};
    let upstream = MockUpstream::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = CatalogStore::new(store.clone());
    for (id, family, protocol, ids) in [
        ("native", ProviderFamily::OpenAi, WireProtocol::OpenAiResponses, vec!["gpt-5.5", "gpt-6.1-sol", "gpt-5.6-sol-pro", "new-unknown"]),
        ("claude", ProviderFamily::Anthropic, WireProtocol::AnthropicMessages, vec!["claude-haiku-5-5", "claude-sonnet-5-5"]),
        ("reseller", ProviderFamily::OpenAiCompatible, WireProtocol::OpenAiResponses, vec!["gpt-5.5"]),
    ] {
        catalog.register(MockAdapter::new(family, protocol, vec![])).unwrap();
        store.upsert(pricing_catalog_support::account(id, family, Channel::ApiKey { workspace_id: None })).unwrap();
        store.save_catalog_snapshot(&AccountId::new(id), 0, Some(ids.into_iter().map(model).collect())).unwrap();
    }
    let url = format!("{}/prices", upstream.base_url());
    let feed = Arc::new(Feed::new(store.clone(), url.clone(), 0).unwrap());
    catalog.set_pricing_feed(feed.clone());
    let pricing = Pricing::new(store.clone());
    let mut policy = RoutingPolicy::default();
    policy.accounts.insert(AccountId::new("reseller"), AccountRule { prefix: Some("reseller".into()), ..Default::default() });
    policy.models.insert(ModelPattern::new("gpt-5.5"), ModelRule { alias: Some("fast".into()), ..Default::default() });
    // The managed OMP row runs in the standard-pricing window with the tier recorded.
    let projected = |catalog: &noli_gateway::catalog::resolve::Catalog| {
        let projection = catalog.projection(&TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX }, 1).unwrap();
        projection.providers.values().flat_map(|provider| &provider.models).find(|model| model.id == "fast")
            .map(|model| (model.context_window, model.cost.long_context.as_ref().map(|tier| tier.input_threshold))).unwrap()
    };

    let initial = catalog.snapshot_with_policy(&policy, 1).unwrap();
    let bundled = initial.context_pricing("fast").unwrap();
    assert_eq!((bundled.above_tokens, bundled.provenance, bundled.pricing), (Some(272_000), "bundled", "tiered"));
    assert_eq!(bundled.fetched_ms, None);
    let window = initial.models().into_iter().find(|model| model.id == "fast").unwrap().capabilities.context_window.unwrap();
    assert_eq!(projected(&initial), (window.min(272_000), Some(272_000)));
    assert!(initial.context_pricing("reseller/fast").is_none());
    assert_eq!(initial.context_pricing("claude-sonnet-5-5").unwrap().pricing, "flat");
    assert_eq!(initial.context_pricing("gpt-5.6-sol-pro").unwrap().pricing, "unknown");
    let bundled_card = pricing.at("openai/gpt-5.5", 1).unwrap().unwrap();
    let count = store.write_blocking(|c| Ok(c.query_row("SELECT COUNT(*) FROM price_versions", [], |r| r.get::<_, i64>(0)).unwrap())).unwrap();
    catalog.snapshot_with_policy(&policy, 2).unwrap();
    assert_eq!(count, store.write_blocking(|c| Ok(c.query_row("SELECT COUNT(*) FROM price_versions", [], |r| r.get::<_, i64>(0)).unwrap())).unwrap());

    upstream.push(Method::GET, "/prices", Reply::json(http::StatusCode::OK, &json!({
        "openai":{"models":{
            "gpt-5.5":{"cost":{"input":1,"output":2,"cache_read":0.1,"tiers":[{"tier":{"type":"context","size":123456},"input":3}]}},
            "gpt-6.1-sol":{"cost":{"input":2,"output":10}},
            "new-unknown":{"cost":{"input":1,"output":2,"tiers":[{"tier":{"type":"batch","size":42},"input":0.5}]}}
        }},
        "reseller":{"models":{"gpt-5.5":{"canonical_model_id":"openai/gpt-5.5","cost":{"input":99,"output":99,"tiers":[{"tier":{"type":"context","size":1},"input":100}]}}}}
    })).header("ETag", "\"native-v1\""));
    let generation = store.catalog_generation();
    assert!(!feed.refresh(100).await.stale);
    assert_eq!(store.catalog_generation(), generation + 1);
    let snapshot = catalog.snapshot_with_policy(&policy, 100).unwrap();
    let dynamic = snapshot.context_pricing("fast").unwrap();
    assert_eq!((dynamic.above_tokens, dynamic.provenance, dynamic.pricing), (Some(123456), "feed", "tiered"));
    assert_eq!(dynamic.source, url);
    assert_eq!(dynamic.fetched_ms, Some(100));
    assert!(!dynamic.stale);
    assert_eq!(projected(&snapshot), (window.min(123_456), Some(123_456)), "dynamic pricing moves the native compaction window");
    assert_eq!(snapshot.context_pricing("gpt-6.1-sol").unwrap().pricing, "flat");
    let unknown = snapshot.context_pricing("new-unknown").unwrap();
    assert_eq!((unknown.above_tokens, unknown.pricing, unknown.provenance), (None, "unknown", "feed"));
    assert_eq!(snapshot.context_pricing("claude-haiku-5-5").unwrap().provenance, "bundled");
    assert!(snapshot.context_pricing("reseller/gpt-5.5").is_none());
    assert!(pricing.at("openai-compatible/gpt-5.5", 100).unwrap().is_none());
    let dynamic_card = pricing.at("openai/gpt-5.5", 100).unwrap().unwrap();
    assert_ne!(dynamic_card.id, bundled_card.id);
    assert_eq!(dynamic_card.card.tiers[0].above_prompt_tokens, dynamic.above_tokens.unwrap());
    assert!(pricing.at("openai/gpt-6.1-sol", 100).unwrap().unwrap().card.tiers.is_empty());

    upstream.push(Method::GET, "/prices", Reply::bytes(http::StatusCode::NOT_MODIFIED, "application/json", vec![]));
    let generation = store.catalog_generation();
    assert!(!feed.refresh(200).await.stale);
    assert_eq!(store.catalog_generation(), generation + 1);
    assert_eq!(upstream.requests()[1].headers.get("if-none-match").unwrap(), "\"native-v1\"");
    let revalidated = catalog.snapshot_with_policy(&policy, 200).unwrap();
    assert_eq!(revalidated.context_pricing("fast").unwrap().fetched_ms, Some(200));
    assert_eq!(pricing.at("openai/gpt-5.5", 200).unwrap().unwrap().id, dynamic_card.id);
    upstream.push(Method::GET, "/prices", Reply::json(http::StatusCode::BAD_GATEWAY, &json!({})));
    let generation = store.catalog_generation();
    assert!(feed.refresh(300).await.stale);
    assert_eq!(store.catalog_generation(), generation + 1);
    let failed = catalog.snapshot_with_policy(&policy, 300).unwrap().context_pricing("fast").unwrap();
    assert_eq!((failed.above_tokens, failed.fetched_ms, failed.stale), (Some(123456), Some(200), true));
    upstream.push(Method::GET, "/prices", Reply::json(http::StatusCode::BAD_GATEWAY, &json!({})));
    let generation = store.catalog_generation();
    assert!(feed.refresh(301).await.stale);
    assert_eq!(store.catalog_generation(), generation, "unchanged failure is not a catalog invalidation");

    upstream.push(Method::GET, "/prices", Reply::json(http::StatusCode::OK, &json!({"openai":{"models":{"gpt-6.1-sol":{"cost":{"input":2,"output":10}}}}})));
    assert!(!feed.refresh(400).await.stale);
    let fallback = catalog.snapshot_with_policy(&policy, 400).unwrap().context_pricing("fast").unwrap();
    assert_eq!((fallback.above_tokens, fallback.provenance), (Some(272_000), "bundled"));
    assert_eq!(pricing.at("openai/gpt-5.5", 400).unwrap().unwrap().id, bundled_card.id);
    assert_eq!(pricing.at("openai/gpt-5.5", 199).unwrap().unwrap().id, dynamic_card.id);
    assert_eq!(snapshot.context_pricing("fast").unwrap().above_tokens, Some(123456), "old snapshots are immutable");

    upstream.push(Method::GET, "/prices", Reply::json(http::StatusCode::OK, &json!({"openai":{"models":{"gpt-5.5":{"cost":{"input":5,"output":30,"tiers":[{"tier":{"type":"region","size":272000},"input":10}]}}}}})));
    assert!(!feed.refresh(500).await.stale);
    let unsupported = catalog.snapshot_with_policy(&policy, 500).unwrap().context_pricing("fast").unwrap();
    assert_eq!((unsupported.above_tokens, unsupported.pricing, unsupported.provenance), (None, "unknown", "feed"));
    assert!(pricing.at("openai/gpt-5.5", 500).unwrap().unwrap().card.unsupported_above.is_some());
    upstream.push(Method::GET, "/prices", Reply::json(http::StatusCode::OK, &json!({"openai":{"models":{"gpt-5.5":{"cost":{"input":5,"output":30}}}}})));
    assert!(!feed.refresh(600).await.stale);
    let flat = catalog.snapshot_with_policy(&policy, 600).unwrap().context_pricing("fast").unwrap();
    assert_eq!((flat.above_tokens, flat.pricing, flat.provenance), (None, "flat", "feed"));
    assert!(pricing.at("openai/gpt-5.5", 600).unwrap().unwrap().card.tiers.is_empty());
}

#[test]
fn native_missing_tier_types_require_exact_identity_and_threshold_evidence() {
    let cards = noli_gateway::pricing::feed::parse(&serde_json::to_vec(&json!({
        "openai":{"models":{
            "gpt-5.5":{"cost":{"input":5,"output":30,"cache_read":0.5,"tiers":[{"tier":{"size":272000},"input":10,"output":45}]}},
            "gpt-5.4-2026-03-05":{"cost":{"input":2.5,"output":15,"tiers":[{"tier":{"size":272000},"input":5}]}},
            "gpt-6.1-sol":{"cost":{"input":2,"output":10,"tiers":[{"tier":{"size":100000},"input":4}]}},
            "gpt-5.6-sol-pro":{"cost":{"input":4,"output":20,"tiers":[{"tier":{"size":272000},"input":8}]}},
            "new-model":{"cost":{"input":1,"output":2,"input_audio":3}}
        }},
        "reseller":{"models":{"gpt-5.5":{"cost":{"input":5,"output":30,"tiers":[{"tier":{"size":272000},"input":10}]}}}}
    })).unwrap()).unwrap();
    let find = |id: &str| cards.iter().find(|c| c.model == id).unwrap();
    assert_eq!(find("openai/gpt-5.5").tiers[0].above_prompt_tokens, 272000);
    assert_eq!(find("openai/gpt-5.5").tiers[0].rates.cache_read, Some(1.0));
    assert_eq!(find("openai/gpt-5.4-2026-03-05").tiers[0].rates.output, Some(22.5));
    for id in ["openai/gpt-6.1-sol", "openai/gpt-5.6-sol-pro", "reseller/gpt-5.5"] {
        assert!(find(id).tiers.is_empty());
        assert!(find(id).unsupported_above.is_some());
    }
    assert_eq!(find("openai/new-model").unsupported_above, Some(0));
    assert_eq!(noli_gateway::pricing::card::model_ref(ProviderFamily::OpenAi, "openai/gpt-5.5"), "openai/openai/gpt-5.5");
    assert_eq!(noli_gateway::pricing::card::model_ref(ProviderFamily::Anthropic, "anthropic/claude-haiku-5-5"), "anthropic/anthropic/claude-haiku-5-5");
    assert_eq!(noli_gateway::pricing::card::model_ref(ProviderFamily::OpenAiCompatible, "openai/gpt-5.5"), "openai-compatible/openai/gpt-5.5");
}

#[test]
fn inclusive_openai_reads_and_writes_choose_the_total_prompt_tier_once() {
    use normalize::{Counter, Applicability};
    let card = noli_gateway::pricing::feed::parse(&serde_json::to_vec(&json!({"openai":{"models":{"model":{"cost":{"input":1,"output":2,"cache_read":0.1,"cache_write":3,"tiers":[{"tier":{"type":"context","size":100},"input":4,"cache_read":0.2,"cache_write":6}]}}}}})).unwrap()).unwrap().remove(0);
    let version = PriceVersion { id: card.id().unwrap(), card, effective_from_ms: 0 };
    for protocol in [WireProtocol::OpenAiResponses, WireProtocol::CodexResponses, WireProtocol::OpenAiChat] {
        for (total, expected) in [(100, 104), (101, 292)] {
            let raw = if protocol == WireProtocol::OpenAiChat {
                json!({"prompt_tokens":total,"completion_tokens":0,"prompt_tokens_details":{"cached_tokens":40,"cache_write_tokens":20}})
            } else {
                json!({"input_tokens":total,"output_tokens":0,"input_tokens_details":{"cached_tokens":40,"cache_write_tokens":20}})
            };
            let report = normalize::account(ProviderFamily::OpenAi, protocol, Some(&raw), &text_applicability());
            assert_eq!((report.input, report.cache_read, report.cache_write), (Counter::Reported(total - 60), Counter::Reported(40), Counter::Reported(20)));
            assert_eq!((report.cache_write_5m, report.cache_write_1h), (Counter::Unknown, Counter::Unknown));
            assert_eq!(compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros, Some(expected));
        }
    }
    for details in [json!({"cached_tokens":80,"cache_write_tokens":21}), json!({"cached_tokens":40,"cache_write_tokens":null}), json!({"cached_tokens":40,"cache_write_tokens":"20"})] {
        let raw = json!({"input_tokens":100,"output_tokens":0,"input_tokens_details":details});
        let report = normalize::account(ProviderFamily::OpenAi, WireProtocol::OpenAiResponses, Some(&raw), &text_applicability());
        assert_eq!(report.input, Counter::Unknown);
        assert_eq!(compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros, None);
    }
    let mut app = text_applicability();
    app.cache_write_5m = Applicability::Applicable;
    app.cache_write_1h = Applicability::Applicable;
    let raw = json!({"input_tokens":100,"output_tokens":0,"input_tokens_details":{"cached_tokens":40}});
    assert_eq!(normalize::account(ProviderFamily::OpenAi, WireProtocol::OpenAiResponses, Some(&raw), &app).input, Counter::Unknown);
}

/// Explicit opt-in network smoke. No credentials; only aggregate/native fields print.
#[tokio::test]
#[ignore = "live canonical pricing API smoke"]
async fn live_models_dev_native_pricing_smoke() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let feed = Feed::new(store.clone(), noli_gateway::pricing::feed::DEFAULT_URL.into(), 0).unwrap();
    let now = noli_gateway::pricing::feed::now_ms();
    let status = feed.refresh(now).await;
    assert!(!status.stale, "live API must parse completely");
    assert!(status.models > 0);
    let pricing = Pricing::new(store);
    let rows = pricing.list(None, now).unwrap();
    let openai = rows.iter().filter(|v| v.card.model.starts_with("openai/")).count();
    let anthropic = rows.iter().filter(|v| v.card.model.starts_with("anthropic/")).count();
    assert!(openai > 0 && anthropic > 0);
    for (id, threshold) in [("openai/gpt-5.5", 272000), ("openai/gpt-6.1-sol", 272000), ("anthropic/claude-haiku-5-5", 100000)] {
        let card = &rows.iter().find(|v| v.card.model == id).unwrap().card;
        assert_eq!(card.unsupported_above, None);
        assert_eq!(card.tiers[0].above_prompt_tokens, threshold);
        assert!(card.tiers[0].rates.cache_read.unwrap() > card.rates.cache_read.unwrap());
        println!("{id} threshold={threshold} cache_read={:?}->{:?}", card.rates.cache_read, card.tiers[0].rates.cache_read);
    }
    println!("LIVE_NATIVE_PRICING_OK models={} openai={openai} anthropic={anthropic} fetched_ms={:?}", status.models, status.updated_ms);
}

#[tokio::test]
async fn exact_bundled_native_cards_share_strict_total_prompt_accounting() {
    use normalize::Counter;
    use noli_gateway::{catalog::CatalogStore, policy::RoutingPolicy};
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let catalog = CatalogStore::new(store.clone());
    for (id, family, protocol, models) in [
        ("claude", ProviderFamily::Anthropic, WireProtocol::AnthropicMessages, vec!["claude-haiku-5-5"]),
        ("openai", ProviderFamily::OpenAi, WireProtocol::OpenAiResponses, vec!["gpt-6.1-sol", "gpt-5.5-pro"]),
    ] {
        catalog.register(pricing_catalog_support::MockAdapter::new(family, protocol, vec![])).unwrap();
        store.upsert(pricing_catalog_support::account(id, family, Channel::ApiKey { workspace_id: None })).unwrap();
        store.save_catalog_snapshot(&AccountId::new(id), 0, Some(models.into_iter().map(pricing_catalog_support::model).collect())).unwrap();
    }
    let snapshot = catalog.snapshot_with_policy(&RoutingPolicy::default(), 1).unwrap();
    let pricing = Pricing::new(store);
    for (id, threshold, base, premium) in [
        ("anthropic/claude-haiku-5-5", 100000, 1001, 5004),
        ("openai/gpt-6.1-sol", 272000, 27214, 54428),
    ] {
        let version = pricing.at(id, 1).unwrap().unwrap();
        assert_eq!(snapshot.context_pricing(id.split_once('/').unwrap().1).unwrap().above_tokens, Some(threshold));
        for (extra, expected) in [(0, base), (1, premium)] {
            let report = normalize::AccountingReport { completeness: Default::default(), input: Counter::Reported(1 + extra), output: Counter::Reported(1),
            cache_read: Counter::Reported(threshold - 2), cache_write: Counter::Reported(1),
            cache_write_5m: Counter::Unknown, cache_write_1h: Counter::Unknown,
            reasoning: Counter::ZeroByContract, images: Counter::NotApplicable,
            web_search_calls: Counter::NotApplicable, };
            assert_eq!(compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None }).cost_micros, Some(expected), "{id} extra={extra}");
        }
    }
    let pro = pricing.at("openai/gpt-5.5-pro", 1).unwrap().unwrap();
    assert_eq!((pro.card.rates.cache_read, pro.card.rates.cache_write), (None, None));
    let report = normalize::AccountingReport { completeness: Default::default(), input: Counter::Reported(1), output: Counter::Reported(1),
    cache_read: Counter::Reported(272000), cache_write: Counter::NotApplicable,
    cache_write_5m: Counter::NotApplicable, cache_write_1h: Counter::NotApplicable,
    reasoning: Counter::ZeroByContract, images: Counter::NotApplicable,
    web_search_calls: Counter::NotApplicable, };
    assert_eq!(compute::compute(Some(&pro), &report, &Channel::ApiKey { workspace_id: None }).cost_micros, None);
}

#[test]
fn attempt_failure_preserves_legacy_shapes_and_rejects_payload_injection() {
    use noli_gateway::canonical::{ErrorClass, GatewayError, TimeoutPhase, UpstreamDiagnostic, UpstreamErrorCode, UpstreamPhase};
    for (failure, value) in [
        (AttemptFailure::Timeout { phase: TimeoutPhase::StreamIdle }, json!({"cause":"timeout","phase":"stream_idle"})),
        (AttemptFailure::Cancelled, json!({"cause":"cancelled"})),
        (AttemptFailure::Interrupted, json!({"cause":"interrupted"})),
        (AttemptFailure::Unauthorized, json!({"cause":"unauthorized"})),
        (AttemptFailure::Internal, json!({"cause":"internal"})),
    ] {
        assert_eq!(serde_json::to_value(failure).unwrap(), value);
        assert_eq!(serde_json::from_value::<AttemptFailure>(value).unwrap(), failure);
    }
    let legacy: GatewayError = serde_json::from_value(json!({
        "error":"upstream", "class":{"class":"transient"}, "status":502, "retry_after_ms":null
    })).unwrap();
    assert_eq!(AttemptFailure::from_error(&legacy), None);
    let diagnostic = UpstreamDiagnostic {
        code: Some(UpstreamErrorCode::from_token("https://private.invalid/?token=fixture-secret")),
        ..UpstreamDiagnostic::inferred(UpstreamPhase::Decode)
    };
    let error = GatewayError::Upstream { class: ErrorClass::Transient, status: 502, retry_after_ms: None, diagnostic: Some(diagnostic) };
    let failure = AttemptFailure::from_error(&error).unwrap();
    let safe = serde_json::to_value(failure).unwrap();
    assert_eq!(safe["diagnostic"]["code"], "unrecognized");
    assert_eq!(serde_json::from_value::<AttemptFailure>(safe.clone()).unwrap(), failure);
    assert!(safe["diagnostic"].get("transport_category").is_none());
    assert!(safe["diagnostic"].get("websocket_close_code").is_none());
    let legacy_diagnostic = json!({"cause":"upstream","diagnostic":{
        "phase":"transport", "event":"connection_closed", "code":null, "error_type":null,
        "status_source":"inferred", "reported_status":null
    }});
    let legacy_failure: AttemptFailure = serde_json::from_value(legacy_diagnostic.clone()).unwrap();
    assert_eq!(serde_json::to_value(legacy_failure).unwrap(), legacy_diagnostic);
    assert!(!safe.to_string().contains("fixture-secret"));
    for field in ["phase", "event", "code", "error_type", "status_source", "reported_status", "transport_category", "websocket_close_code"] {
        let mut injected = safe.clone();
        injected["diagnostic"][field] = json!("fixture-secret https://private.invalid");
        assert!(serde_json::from_value::<AttemptFailure>(injected).is_err(), "{field}");
    }
    for field in ["message", "payload", "url", "headers", "credential", "access_token", "close_reason", "raw_error"] {
        let mut injected = safe.clone();
        injected["diagnostic"][field] = json!("fixture-secret");
        assert!(serde_json::from_value::<AttemptFailure>(injected).is_err(), "{field}");
        let mut injected = safe.clone();
        injected[field] = json!("fixture-secret");
        assert!(serde_json::from_value::<AttemptFailure>(injected).is_err(), "{field}");
    }
}

#[tokio::test]
async fn upstream_diagnostic_survives_ledger_restart_without_overwriting_http_status() {
    use noli_gateway::canonical::{ErrorClass, GatewayError, TimeoutPhase, UpstreamDiagnostic, UpstreamErrorCode, UpstreamEvent, UpstreamPhase, UpstreamStatusSource};
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::Subscription);
    let r = store.begin_request(request("machine-a", 10, false)).await.unwrap();
    let diagnostic = UpstreamDiagnostic {
        phase: UpstreamPhase::SseStream, event: Some(UpstreamEvent::ResponseFailed),
        code: Some(UpstreamErrorCode::ServerError), error_type: Some(UpstreamErrorCode::Unrecognized),
        status_source: UpstreamStatusSource::InBand, reported_status: Some(502),
        transport_category: None, websocket_close_code: None, context_tokens: None, detail: None, request_id: None, thinking_binding: None,
    };
    let transport_diagnostic = UpstreamDiagnostic {
        event: Some(UpstreamEvent::ConnectionClosed),
        transport_category: Some(noli_gateway::canonical::UpstreamTransportCategory::CloseFrame),
        websocket_close_code: Some(1011),
        ..UpstreamDiagnostic::inferred(UpstreamPhase::Transport)
    };
    let mut ids = Vec::new();
    for (n, failure) in [
        (1, GatewayError::Upstream { class: ErrorClass::Transient, status: 502, retry_after_ms: None, diagnostic: Some(diagnostic) }),
        (2, GatewayError::Upstream { class: ErrorClass::Transient, status: 502, retry_after_ms: None, diagnostic: None }),
        (3, GatewayError::Timeout { phase: TimeoutPhase::StreamIdle }),
        (4, GatewayError::Upstream { class: ErrorClass::Transient, status: 502, retry_after_ms: None, diagnostic: Some(transport_diagnostic) }),
    ] {
        let id = store.begin_attempt(attempt(&r, &api, n, 10 + i64::from(n))).await.unwrap();
        let mut ended = outcome(AttemptStatus::FailedAfterDelivery, 20 + i64::from(n), Default::default());
        ended.failure = Some(failure);
        store.finish_attempt(&id, ended).await.unwrap();
        ids.push(id);
    }
    store.finish_request(&r, RequestOutcome {
        status: RequestStatus::Failed, resolved_model: None, first_byte_ms: None, finished_ms: 30,
    }).await.unwrap();
    let first = ids[0].clone();
    let (failure_json, outbox): (String, String) = store.write_blocking(move |conn| {
        Ok(conn.query_row("SELECT a.failure_json,o.payload_json FROM attempts a JOIN usage_outbox o ON o.attempt_id=a.id WHERE a.id=?1", [first.as_str()], |row| Ok((row.get(0)?, row.get(1)?))).unwrap())
    }).unwrap();
    assert_eq!(serde_json::from_str::<AttemptFailure>(&failure_json).unwrap(), AttemptFailure::Upstream { diagnostic });
    assert_eq!(serde_json::from_str::<noli_gateway::replica::usage::UsageRecord>(&outbox).unwrap().failure, Some(AttemptFailure::Upstream { diagnostic }));
    let before = UsageReader::new(store.clone(), MachineId::new("machine-a")).requests(query(), None, 10).unwrap().0;
    drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    assert_eq!(store.recover(40).unwrap().attempts_interrupted, 0);
    let after = UsageReader::new(store, MachineId::new("machine-a")).requests(query(), None, 10).unwrap().0;
    for rows in [&before, &after] {
        assert_eq!(rows[0].attempts[0].failure, Some(AttemptFailure::Upstream { diagnostic }));
        assert_eq!(rows[0].attempts[1].failure, None);
        assert_eq!(rows[0].attempts[2].failure, Some(AttemptFailure::Timeout { phase: TimeoutPhase::StreamIdle }));
        assert_eq!(rows[0].attempts[3].failure, Some(AttemptFailure::Upstream { diagnostic: transport_diagnostic }));
        assert!(rows[0].attempts.iter().all(|attempt| attempt.http_status == Some(200)));
    }
}

#[tokio::test]
async fn message_usage_selects_response_ids_without_mixing_threads_callers_or_retry_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let api = account(&store, Channel::ApiKey { workspace_id: None });
    for (machine, thread, response_id) in [
        ("machine-a", "thread", "response'quoted"),
        ("machine-a", "other-thread", "response'quoted"),
        ("machine-b", "thread", "response'quoted"),
    ] {
        let mut new = request(machine, 10, false);
        new.caller.kind = CallerKind::ManagedSession {
            thread_id: thread.into(), binding_id: "binding".into(), native_session_id: "session".into(),
        };
        let r = store.begin_request(new).await.unwrap();
        let first = store.begin_attempt(attempt(&r, &api, 1, 10)).await.unwrap();
        let mut first_outcome = outcome(AttemptStatus::FailedAfterDelivery, 20, usage());
        first_outcome.upstream_response_id = Some(response_id.into());
        store.finish_attempt(&first, first_outcome).await.unwrap();
        let retry = store.begin_attempt(attempt(&r, &api, 2, 21)).await.unwrap();
        let mut retry_outcome = outcome(AttemptStatus::Succeeded, 30, usage());
        retry_outcome.upstream_response_id = Some("retry-response".into());
        store.finish_attempt(&retry, retry_outcome).await.unwrap();
    }
    let reader = UsageReader::new(store, MachineId::new("machine-a"));
    let rows = reader.messages("thread".into(), vec!["response'quoted".into(), "missing".into(), "response'quoted".into()]).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((&rows[0].0, &rows[0].1), (&"response'quoted".to_string(), &"model".to_string()));
    assert_eq!((rows[0].2.requests, rows[0].2.attempts, rows[0].2.failures), (1, 1, 1));
    assert_eq!((rows[0].2.input.value(), rows[0].2.output.value()), (Some(100), Some(20)));
    let retry = reader.messages("thread".into(), vec!["retry-response".into()]).unwrap();
    assert_eq!((retry[0].2.attempts, retry[0].2.failures), (1, 0));
    assert!(reader.messages("thread".into(), vec![]).unwrap().is_empty());
    assert!(reader.messages("missing-thread".into(), vec!["response'quoted".into()]).unwrap().is_empty());
}

#[test]
fn claude_one_hour_cache_writes_and_native_web_search_are_priceable() {
    use normalize::{AccountingReport, Applicability, Counter, UsageCompleteness};
    let cards = noli_gateway::pricing::feed::parse(&serde_json::to_vec(&json!({
        "anthropic":{"models":{"claude-opus-5-5":{"cost":{"input":4,"output":20,"cache_read":0.2,"cache_write":5}}}},
        "reseller":{"models":{"claude-opus-5-5":{"cost":{"input":4,"output":20,"cache_read":0.2,"cache_write":5}}}}
    })).unwrap()).unwrap();
    let card = cards.iter().find(|card| card.model == "anthropic/claude-opus-5-5").unwrap();
    assert_eq!(card.rates.cache_write_5m, Some(5.0));
    assert_eq!(card.rates.cache_write_1h, Some(8.0));
    assert_eq!(card.rates.web_search, Some(0.01));
    let reseller = cards.iter().find(|card| card.model.starts_with("reseller/")).unwrap();
    assert_eq!(reseller.rates.cache_write_1h, None);
    assert_eq!(reseller.rates.web_search, None);
    let version = PriceVersion { id: card.id().unwrap(), card: card.clone(), effective_from_ms: 0 };
    let mut app = text_applicability();
    app.cache_write_5m = Applicability::Applicable;
    app.cache_write_1h = Applicability::Applicable;
    app.web_search_calls = Applicability::Unknown;
    let mut raw = json!({"input_tokens":2,"output_tokens":791,"cache_read_input_tokens":642844,
        "cache_creation_input_tokens":2680,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":2680}});
    let mut report = normalize::account(ProviderFamily::Anthropic, WireProtocol::AnthropicMessages, Some(&raw), &app);
    report.completeness = UsageCompleteness::Complete;
    assert_eq!(report.web_search_calls, Counter::ZeroByContract);
    assert_eq!(compute::compute(Some(&version), &report, &Channel::Subscription).cost_micros, Some(165_837));
    raw["server_tool_use"] = json!({"web_search_requests":2});
    let with_search = normalize::account(ProviderFamily::Anthropic, WireProtocol::AnthropicMessages, Some(&raw), &app);
    assert_eq!(with_search.web_search_calls, Counter::Reported(2));
    assert_eq!(compute::compute(Some(&version), &with_search, &Channel::ApiKey { workspace_id: None }).cost_micros, Some(185_837));
    for invalid in [json!(null), json!(-1), json!("0")] {
        raw["server_tool_use"]["web_search_requests"] = invalid;
        assert_eq!(normalize::account(ProviderFamily::Anthropic, WireProtocol::AnthropicMessages, Some(&raw), &app).web_search_calls, Counter::Unknown);
    }
    assert_eq!(normalize::account(ProviderFamily::Anthropic, WireProtocol::AnthropicMessages, None, &app), AccountingReport::default());
    assert_eq!(normalize::account(ProviderFamily::OpenAiCompatible, WireProtocol::AnthropicMessages, Some(&json!({"input_tokens":2,"output_tokens":1})), &app).web_search_calls, Counter::Unknown);
}

#[test]
fn unknown_search_prices_only_the_known_components_and_keeps_other_unknowns_unpriced() {
    use normalize::Counter;
    let card = PriceCard { model: "anthropic/claude-opus-5-5".into(), rates: Rates { web_search: Some(0.01), ..rates(1.0) }, tiers: vec![], unsupported_above: None, source: PriceSource::User };
    let version = PriceVersion { id: card.id().unwrap(), card, effective_from_ms: 0 };
    let mut report = usage();
    let full = compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None });
    assert!(full.cost_micros.is_some());
    assert!(!full.cost_partial);
    report.web_search_calls = Counter::Unknown;
    for channel in [Channel::ApiKey { workspace_id: None }, Channel::Subscription] {
        let partial = compute::compute(Some(&version), &report, &channel);
        assert_eq!(partial.cost_micros, full.cost_micros);
        assert!(partial.cost_partial);
        assert_eq!(partial.kind, compute::cost_kind(&channel));
    }
    assert_eq!(report.web_search_calls, Counter::Unknown);
    for bucket in ["input", "output", "cache_read", "cache_write", "images"] {
        let mut missing = report;
        match bucket {
            "input" => missing.input = Counter::Unknown,
            "output" => missing.output = Counter::Unknown,
            "cache_read" => missing.cache_read = Counter::Unknown,
            "cache_write" => { missing.cache_write = Counter::Unknown; missing.cache_write_5m = Counter::Unknown; missing.cache_write_1h = Counter::Unknown; },
            _ => missing.images = Counter::Unknown,
        }
        let unpriced = compute::compute(Some(&version), &missing, &Channel::ApiKey { workspace_id: None });
        assert_eq!(unpriced.cost_micros, None, "{bucket}");
        assert!(!unpriced.cost_partial);
    }
    report.web_search_calls = Counter::Reported(1);
    let searched = compute::compute(Some(&version), &report, &Channel::ApiKey { workspace_id: None });
    assert_eq!(searched.cost_micros, full.cost_micros.map(|cost| cost + 10_000));
    assert!(!searched.cost_partial);
    assert!(!compute::compute(None, &report, &Channel::ApiKey { workspace_id: None }).cost_partial);
}
