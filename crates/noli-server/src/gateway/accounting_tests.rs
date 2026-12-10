#![allow(clippy::unwrap_used)]
use super::*;
use noli_gateway::{
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::SecretRef,
    caller::{CallerIdentity, CallerKind, TokenScope},
    canonical::{UsageReport, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    ledger::{
        AttemptOutcome, AttemptStatus, NewAttempt, NewRequest, RequestOutcome, RequestStatus,
    },
    policy::ScheduleMode,
    pricing::{
        Pricing, Rates,
        normalize::{AccountingReport, Counter},
    },
    provider::{Channel, ProviderFamily},
    quota::{CreditBalance, QuotaObservation, QuotaReader, QuotaSource, QuotaWindow},
    router::ReasonCode,
};
use noli_ui_api::gateway::*;
use serde_json::json;
fn service() -> (tempfile::TempDir, GatewayService) {
    let dir = tempfile::tempdir().unwrap();
    let service = GatewayService::open_with_pricing_feed(
        dir.path(),
        Arc::new(crate::secrets::FileStore::new(
            dir.path().join("secrets.json"),
        )),
        "http://127.0.0.1:0/prices".into(),
    )
    .unwrap();
    service
        .initialize_auth(MachineId::new("native-instance"))
        .unwrap();
    (dir, service)
}
fn query(scope: UsageMachines) -> UsageQuery {
    UsageQuery {
        from_ms: 0,
        to_ms: i64::MAX,
        machines: scope,
        accounts: None,
        models: None,
        thread_id: None,
        component: None,
    }
}
fn seed(service: &GatewayService) {
    service.store().unwrap().write_blocking(|c|{c.execute_batch("INSERT INTO requests(id,origin_machine,caller_kind,thread_id,client_protocol,requested_model,status,created_ms,finished_ms) VALUES ('request-local','native-instance','{}','thread','open_ai_chat','model','succeeded',100,150), ('request-other','other-instance','{}','thread','open_ai_chat','model','succeeded',100,150); INSERT INTO attempts(id,request_id,n,account_id,provider,upstream_model,channel,upstream_protocol,route_reason,status,started_ms,finished_ms,upstream_response_id,input,input_quality,output,output_quality,cost_micros,cost_kind) VALUES ('a-local','request-local',1,'account','open_ai','model','{}','open_ai_chat','{}','succeeded',100,150,'response',10,'reported',20,'reported',123,'api_estimate'), ('a-other','request-other',1,'account','open_ai','model','{}','open_ai_chat','{}','succeeded',100,150,'response',30,'reported',40,'reported',200,'subscription_equiv');").unwrap();Ok(())}).unwrap();
}
#[tokio::test]
async fn all_usage_rpcs_read_ledger_and_echo_machine_instance_keys() {
    let (_dir, service) = service();
    seed(&service);
    let overview = rpc_usage::handle_overview(&service, query(UsageMachines::Fleet))
        .await
        .unwrap();
    assert_eq!((overview.totals.requests, overview.totals.attempts), (2, 2));
    assert_eq!(overview.totals.input.value, Some(40));
    assert_eq!(overview.totals.api_charges_usd.usd, Some(0.000123));
    assert_eq!(overview.totals.subscription_value_usd.usd, Some(0.0002));
    let local = rpc_usage::handle_overview(&service, query(UsageMachines::ThisMachine))
        .await
        .unwrap();
    assert_eq!(local.totals.input.value, Some(10));
    let rows = rpc_usage::handle_breakdown(
        &service,
        query(UsageMachines::Fleet),
        Dimension::Machine,
        10,
    )
    .await
    .unwrap();
    assert!(rows.iter().any(|r| r.key == "native-instance"));
    let only = rpc_usage::handle_overview(
        &service,
        query(UsageMachines::Only(vec!["other-instance".into()])),
    )
    .await
    .unwrap();
    assert_eq!(only.totals.input.value, Some(30));
    assert_eq!(
        rpc_usage::handle_series(&service, query(UsageMachines::Fleet), UsageBucket::Hour)
            .await
            .unwrap()[0]
            .totals
            .requests,
        2
    );
    let page = rpc_usage::handle_requests(&service, query(UsageMachines::Fleet), None, 1)
        .await
        .unwrap();
    assert!(page.next.is_some());
    assert_eq!(page.rows.len(), 1);
    let last = rpc_usage::handle_requests(
        &service,
        query(UsageMachines::Fleet),
        page.next,
        1,
    )
    .await
    .unwrap();
    assert_eq!(last.rows.len(), 1);
    assert_eq!(last.rows[0].machine_label, "This machine");
    assert_ne!(page.rows[0].machine_label, last.rows[0].machine_label);
    assert!(last.next.is_none());
    let messages = rpc_usage::handle_messages(&service, "thread".into(), vec!["response".into()])
        .await
        .unwrap();
    assert_eq!(messages[0].totals.input.value, Some(10));
    let missing =
        rpc_usage::handle_messages(&service, "another-thread".into(), vec!["response".into()])
            .await
            .unwrap();
    assert!(missing.is_empty());
}

// #286, rule 11 "Lock freedom": opening Metrics never waits on the Gateway
// writer. Machine names are read from the reader pool (the writer is used only
// when a name changes), so every page RPC answers while a writer job is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn metrics_page_rpcs_answer_while_the_writer_is_busy() {
    let (_dir, service) = service();
    seed(&service);
    let store = service.store().unwrap().clone();
    let (started, entered) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let busy = std::thread::spawn(move || {
        store.write_blocking(move |_| {
            started.send(()).unwrap();
            let _ = held.recv_timeout(std::time::Duration::from_secs(10));
            Ok(())
        })
    });
    entered.recv().unwrap();
    let begun = std::time::Instant::now();
    let q = query(UsageMachines::Fleet);
    let page = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(
            rpc_usage::handle_overview(&service, q.clone()),
            rpc_usage::handle_series(&service, q.clone(), UsageBucket::Day),
            rpc_usage::handle_breakdown(&service, q.clone(), Dimension::Model, 10_000),
            rpc_usage::handle_breakdown(&service, q.clone(), Dimension::Machine, 10_000),
        )
    })
    .await
    .expect("Metrics RPCs waited for the busy writer");
    let elapsed = begun.elapsed();
    release.send(()).unwrap();
    busy.join().unwrap().unwrap();
    assert_eq!(page.0.unwrap().totals.requests, 2);
    assert_eq!(page.1.unwrap()[0].totals.requests, 2);
    assert_eq!(page.2.unwrap()[0].label, "model");
    assert!(page.3.unwrap().iter().any(|row| row.key == "native-instance" && row.label == "This machine"));
    assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
}

// #286 review: a failed refold keeps its dirty hours and retries with bounded
// exponential backoff on time alone, so a failure that clears with no further
// write still converges; a success returns to commit-driven waking.
#[tokio::test(start_paused = true)]
async fn usage_refold_retries_a_cleared_failure_without_another_commit() {
    use noli_gateway::ledger::aggregate::Refold;
    let (revisions, receiver) = tokio::sync::watch::channel(0u64);
    let calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen = calls.clone();
    let stop = tokio_util::sync::CancellationToken::new();
    let start = tokio::time::Instant::now();
    let task = tokio::spawn(accounting::refold_loop(
        move |_| {
            let seen = seen.clone();
            async move {
                let mut calls = seen.lock();
                calls.push(tokio::time::Instant::now());
                Some(if calls.len() <= 3 { Err("database is locked".to_string()) } else { Ok(Refold { hours: 0, open: false }) })
            }
        },
        receiver,
        stop.clone(),
    ));
    let seconds = || calls.lock().iter().map(|at| (at.duration_since(start).as_millis() + 500) / 1000).collect::<Vec<_>>();
    tokio::time::sleep(std::time::Duration::from_secs(120)).await;
    assert_eq!(seconds(), [0, 1, 3, 7], "retries back off without a usage commit, then stop once it succeeds");
    revisions.send_replace(1);
    tokio::time::sleep(std::time::Duration::from_secs(31)).await;
    assert_eq!(calls.lock().len(), 5, "a later commit wakes one coalesced pass");
    stop.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn native_anthropic_message_costs_correlate_and_keep_subscription_value_separate() {
    use noli_gateway::pricing::normalize::UsageCompleteness as Complete;
    let (_dir, service) = service();
    let store = service.store().unwrap();
    noli_gateway::ledger::aggregate::UsageReader::new(store.clone(), MachineId::new("native-instance")).initialize().unwrap();
    let version = Pricing::new(store.clone()).set(
        "anthropic/claude-opus-5-5".into(),
        Rates { input: Some(4.0), output: Some(20.0), cache_read: Some(0.2), cache_write: Some(5.0), ..Default::default() },
        0, 0,
    ).unwrap();
    for (label, channel, priced) in [
        ("api", Channel::ApiKey { workspace_id: None }, true),
        ("plan", Channel::Subscription, true),
        ("unpriced-plan", Channel::Subscription, false),
        ("partial-plan", Channel::Subscription, false),
        ("partial-api", Channel::ApiKey { workspace_id: None }, false),
    ] {
        let account = AccountId::generate();
        store.upsert(AccountRecord {
            id: account.clone(), secret: SecretRef::for_account(&account),
            family: ProviderFamily::Anthropic, channel: channel.clone(), label: label.into(),
            plan: None, state: AccountState::Ready, origin: MachineId::new("native-instance"),
            sync: SecretSyncScope::Fleet, created_ms: 0, updated_ms: 0,
        }).unwrap();
        let request = RequestId::generate();
        store.begin_request(NewRequest {
            id: request.clone(), origin: MachineId::new("native-instance"),
            caller: CallerIdentity {
                machine: MachineId::new("native-instance"),
                kind: CallerKind::ManagedSession {
                    thread_id: "priced-thread".into(), binding_id: "binding".into(), native_session_id: "session".into(),
                },
                scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
            },
            subagent_hint: None, project_id: None, fleet_project_id: None,
            client_protocol: WireProtocol::AnthropicMessages, requested_model: "claude-opus-5-5".into(),
            resolved_model: None, created_ms: 10,
        }).await.unwrap();
        let attempt = store.begin_attempt(NewAttempt {
            id: AttemptId::generate(), request: request.clone(), n: 1, account,
            provider: ProviderFamily::Anthropic, channel,
            upstream_model: "claude-opus-5-5".into(), upstream_protocol: WireProtocol::AnthropicMessages,
            route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced), started_ms: 10, injected_tools: vec![],
        }).await.unwrap();
        let accounting = AccountingReport {
            completeness: Complete::Complete, input: Counter::Reported(100), output: Counter::Reported(20),
            cache_read: Counter::Reported(0), cache_write: Counter::Reported(0),
            cache_write_5m: Counter::Reported(0), cache_write_1h: Counter::Reported(0),
            reasoning: Counter::Unknown, images: if label == "unpriced-plan" { Counter::Unknown } else { Counter::NotApplicable },
            web_search_calls: if priced { Counter::NotApplicable } else { Counter::Unknown },
        };
        store.finish_attempt(&attempt, AttemptOutcome {
            status: AttemptStatus::Succeeded, http_status: Some(200), failure: None,
            error_class: None, retry_after_ms: None, upstream_response_id: Some(format!("msg-{label}")),
            usage: UsageReport { input: accounting.input.canonical(), output: accounting.output.canonical(), ..Default::default() },
            accounting, finished_ms: 20,
        }).await.unwrap();
        store.finish_request(&request, RequestOutcome {
            status: RequestStatus::Succeeded, resolved_model: Some("claude-opus-5-5".into()),
            first_byte_ms: None, finished_ms: 20,
        }).await.unwrap();
    }
    let pinned = store.read_blocking(move |db| {
        let mut stmt = db.prepare("SELECT price_card_id FROM attempts ORDER BY id").unwrap();
        Ok(stmt.query_map([], |row| row.get::<_, String>(0)).unwrap().collect::<std::result::Result<Vec<_>, _>>().unwrap())
    }).unwrap();
    assert_eq!(pinned, vec![version.id; 5], "native routed model pins the canonical Anthropic price, not the UI's noli-anthropic namespace");
    let messages = rpc_usage::handle_messages(&service, "priced-thread".into(),
        vec!["msg-api".into(), "msg-plan".into(), "msg-unpriced-plan".into(), "msg-partial-plan".into(), "msg-partial-api".into()]).await.unwrap();
    assert_eq!(messages.len(), 5);
    let api = messages.iter().find(|message| message.response_id == "msg-api").unwrap();
    assert!(!api.included);
    assert_eq!(api.model_label, "claude-opus-5-5");
    assert_eq!(api.totals.api_charges_usd.usd, Some(0.0008));
    assert_eq!(api.totals.subscription_value_usd.usd, Some(0.0));
    let plan = messages.iter().find(|message| message.response_id == "msg-plan").unwrap();
    assert!(plan.included);
    assert_eq!(plan.totals.api_charges_usd.usd, Some(0.0));
    assert_eq!(plan.totals.subscription_value_usd.usd, Some(0.0008));
    let unpriced = messages.iter().find(|message| message.response_id == "msg-unpriced-plan").unwrap();
    assert!(unpriced.included);
    assert_eq!(unpriced.totals.subscription_value_usd.usd, None);
    assert_eq!(unpriced.totals.input.value, Some(100));
    let partial_plan = messages.iter().find(|message| message.response_id == "msg-partial-plan").unwrap();
    assert!(partial_plan.included);
    assert_eq!(partial_plan.totals.subscription_value_usd.usd, Some(0.0008));
    assert_eq!(partial_plan.totals.subscription_value_usd.quality, UsageQuality::Partial);
    assert_eq!(partial_plan.totals.api_charges_usd.usd, Some(0.0));
    let partial_api = messages.iter().find(|message| message.response_id == "msg-partial-api").unwrap();
    assert!(!partial_api.included);
    assert_eq!(partial_api.totals.api_charges_usd.usd, Some(0.0008));
    assert_eq!(partial_api.totals.api_charges_usd.quality, UsageQuality::Partial);
    assert!(rpc_usage::handle_messages(&service, "different-thread".into(), vec!["msg-api".into()]).await.unwrap().is_empty());
    let threads = noli_gateway::ledger::aggregate::UsageReader::new(store.clone(), MachineId::new("native-instance")).threads().unwrap();
    assert_eq!(threads["priced-thread"].api.value(), Some(1600));
    assert_eq!(threads["priced-thread"].subscription.value(), Some(1600));
    assert_eq!(threads["priced-thread"].api.pricing_partial, 1);
    assert_eq!(threads["priced-thread"].subscription.pricing_partial, 1);
}

async fn seed_retry(service: &GatewayService) {
    let store = service.store().unwrap();
    let machine = MachineId::new("native-instance");
    for (id, label, channel) in [
        ("api", "API account", Channel::ApiKey { workspace_id: None }),
        ("plan", "Subscription account", Channel::Subscription),
    ] {
        let id = AccountId::new(id);
        store
            .upsert(AccountRecord {
                id: id.clone(),
                family: ProviderFamily::OpenAi,
                channel,
                label: label.into(),
                plan: None,
                secret: SecretRef::for_account(&id),
                state: AccountState::Ready,
                origin: machine.clone(),
                sync: SecretSyncScope::Fleet,
                created_ms: 0,
                updated_ms: 0,
            })
            .unwrap();
    }
    for model in ["openai/model-a", "openai/model-b"] {
        Pricing::new(store.clone())
            .set(
                model.into(),
                Rates {
                    input: Some(1.0),
                    output: Some(2.0),
                    ..Default::default()
                },
                0,
                0,
            )
            .unwrap();
    }
    let request = store
        .begin_request(NewRequest {
            id: RequestId::new("retry"),
            origin: machine.clone(),
            caller: CallerIdentity {
                machine,
                kind: CallerKind::ManagedSession {
                    thread_id: "retry-thread".into(),
                    binding_id: "binding".into(),
                    native_session_id: "session".into(),
                },
                scope: TokenScope {
                    models: None,
                    budget_usd_micros: None,
                    expires_ms: i64::MAX,
                },
            },
            subagent_hint: None,
            project_id: None,
            fleet_project_id: None,
            client_protocol: WireProtocol::OpenAiResponses,
            requested_model: "model-a".into(),
            resolved_model: None,
            created_ms: 100,
        })
        .await
        .unwrap();
    for (n, account, channel, model, started, first_byte, finished, counters) in [
        (1, "api", Channel::ApiKey { workspace_id: None }, "model-a", 100, Some(103), 110, Some((10, 2))),
        (2, "api", Channel::ApiKey { workspace_id: None }, "model-missing", 120, None, 125, None),
        (3, "plan", Channel::Subscription, "model-b", 130, Some(135), 150, Some((30, 4))),
    ] {
        let attempt = store
            .begin_attempt(NewAttempt {
                id: AttemptId::new(format!("retry-{n}")),
                request: request.clone(),
                n,
                account: AccountId::new(account),
                provider: ProviderFamily::OpenAi,
                channel,
                upstream_model: model.into(),
                upstream_protocol: WireProtocol::OpenAiResponses,
                route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
                started_ms: started,
                injected_tools: Default::default(),
            })
            .await
            .unwrap();
        if let Some(first_byte) = first_byte {
            store.mark_first_byte(&attempt, first_byte);
        }
        let accounting = counters.map_or_else(AccountingReport::default, |(input, output)| {
            AccountingReport {
                completeness: noli_gateway::pricing::normalize::UsageCompleteness::Complete,
                input: Counter::Reported(input),
                output: Counter::Reported(output),
                cache_read: Counter::Reported(0),
                cache_write: Counter::NotApplicable,
                cache_write_5m: Counter::NotApplicable,
                cache_write_1h: Counter::NotApplicable,
                reasoning: Counter::Reported(0),
                images: Counter::NotApplicable,
                web_search_calls: Counter::NotApplicable,
            }
        });
        store
            .finish_attempt(
                &attempt,
                AttemptOutcome {
                    status: if n == 3 {
                        AttemptStatus::Succeeded
                    } else {
                        AttemptStatus::FailedBeforeDelivery
                    },
                    http_status: Some(if n == 3 { 200 } else { 500 }),
                    failure: None,
                    error_class: None,
                    retry_after_ms: None,
                    upstream_response_id: (n == 3).then(|| "retry-response".into()),
                    usage: UsageReport {
                        input: accounting.input.canonical(),
                        output: accounting.output.canonical(),
                        cache_read: accounting.cache_read.canonical(),
                        reasoning: accounting.reasoning.canonical(),
                        ..Default::default()
                    },
                    accounting,
                    finished_ms: finished,
                },
            )
            .await
            .unwrap();
    }
    store
        .finish_request(
            &request,
            RequestOutcome {
                status: RequestStatus::Succeeded,
                resolved_model: Some("resolved-model-b".into()),
                first_byte_ms: Some(135),
                finished_ms: 150,
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn usage_rpcs_preserve_retry_attribution_quality_and_filtered_attempts() {
    let (_dir, service) = service();
    seed_retry(&service).await;
    let q = query(UsageMachines::ThisMachine);
    let total = rpc_usage::handle_overview(&service, q.clone()).await.unwrap().totals;
    assert_eq!((total.requests, total.attempts, total.failures), (1, 3, 2));
    assert_eq!(total.input, Tok { value: Some(40), quality: UsageQuality::Partial, completeness: UsageCompleteness::Unknown });
    assert_eq!(total.output, Tok { value: Some(6), quality: UsageQuality::Partial, completeness: UsageCompleteness::Unknown });
    assert_eq!(total.cache_read, Tok { value: Some(0), quality: UsageQuality::Partial, completeness: UsageCompleteness::Unknown });
    assert_eq!(total.api_charges_usd, Money { usd: Some(0.000014), quality: UsageQuality::Partial, completeness: UsageCompleteness::Unknown });
    assert_eq!(total.subscription_value_usd, Money { usd: Some(0.000038), quality: UsageQuality::Estimated, completeness: UsageCompleteness::Complete });
    assert_eq!((total.ttft_p50_ms, total.latency_p50_ms), (Some(4), Some(16)));
    let accounts = rpc_usage::handle_breakdown(&service, q.clone(), Dimension::Account, 10)
        .await
        .unwrap();
    assert_eq!(accounts.len(), 2);
    let api = accounts.iter().find(|row| row.key == "api").unwrap();
    assert_eq!(api.label, "API account");
    assert_eq!((api.totals.requests, api.totals.attempts, api.totals.failures), (0, 2, 2));
    let plan = accounts.iter().find(|row| row.key == "plan").unwrap();
    assert_eq!((plan.totals.requests, plan.totals.attempts, plan.totals.failures), (1, 1, 0));
    for (accounts, models, expected_requests, expected_attempts, expected_label, expected_model) in [
        (Some(vec!["api".into()]), None, 0, 2, "API account", "model-missing"),
        (None, Some(vec!["model-b".into()]), 1, 1, "Subscription account", "resolved-model-b"),
        (None, Some(vec!["model-missing".into()]), 0, 1, "API account", "model-missing"),
    ] {
        let scoped = UsageQuery { accounts, models, ..q.clone() };
        let mut expected = rpc_usage::handle_overview(&service, scoped.clone()).await.unwrap().totals;
        assert_eq!((expected.requests, expected.attempts), (expected_requests, expected_attempts));
        if expected_requests == 0 && expected_attempts == 1 {
            assert_eq!(expected.input, Tok::default());
            assert_eq!(expected.api_charges_usd, Money::default());
            assert_eq!((expected.ttft_p50_ms, expected.latency_p50_ms), (None, Some(8)));
        }
        let points = rpc_usage::handle_series(&service, scoped.clone(), UsageBucket::Hour).await.unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].totals.input, expected.input);
        assert_eq!(points[0].totals.api_charges_usd, expected.api_charges_usd);
        let page = rpc_usage::handle_requests(&service, scoped, None, 10).await.unwrap();
        assert_eq!(page.rows.len(), 1);
        assert!(page.next.is_none());
        expected.interval = None;
        assert_eq!(page.rows[0].totals, expected);
        assert_eq!(page.rows[0].account_label, expected_label);
        assert_eq!(page.rows[0].model_label, expected_model);
        assert_eq!(page.rows[0].attempts.len(), expected_attempts as usize);
        assert!(page.rows[0].attempts.iter().all(|a| a.account_label == expected_label));
    }
    let page = rpc_usage::handle_requests(&service, q, None, 10).await.unwrap();
    assert_eq!(page.rows[0].status_label, "Completed");
    assert_eq!(page.rows[0].model_label, "resolved-model-b");
    assert_eq!(page.rows[0].attempts.iter().map(|a| a.ttft_ms).collect::<Vec<_>>(), vec![Some(3), None, Some(5)]);
    assert_eq!(page.rows[0].attempts.iter().map(|a| a.latency_ms).collect::<Vec<_>>(), vec![Some(10), Some(5), Some(20)]);
    let messages = rpc_usage::handle_messages(&service, "retry-thread".into(), vec!["retry-response".into()]).await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!((messages[0].totals.requests, messages[0].totals.attempts), (1, 1));
    assert_eq!(messages[0].totals.input, Tok { value: Some(30), quality: UsageQuality::Reported, completeness: UsageCompleteness::Complete });
    assert_eq!(messages[0].totals.cache_write, Tok { value: Some(0), quality: UsageQuality::Estimated, completeness: UsageCompleteness::Complete });
    // A subscription-only message has no API charge channel, not unknown
    // provider usage that would poison the combined conversation finality.
    assert_eq!(messages[0].totals.api_charges_usd, Money { usd: Some(0.0), quality: UsageQuality::Estimated, completeness: UsageCompleteness::Complete });
    assert_eq!(messages[0].totals.subscription_value_usd.completeness, UsageCompleteness::Complete);
    let empty = rpc_usage::handle_overview(&service, query(UsageMachines::Only(vec!["other-instance".into()]))).await.unwrap();
    assert_eq!((empty.totals.requests, empty.totals.attempts), (0, 0));
    assert_eq!(empty.totals.input, Tok::default());
    assert_eq!(empty.totals.api_charges_usd, Money::default());
    assert_eq!((empty.totals.ttft_p50_ms, empty.totals.latency_p50_ms), (None, None));
}
#[tokio::test]
async fn pricing_commands_and_account_windows_project_persisted_state() {
    let (_dir, service) = service();
    let at = crate::reactor::now_ms() + 1000;
    let price = rpc_pricing::handle_set(
        &service,
        "openai/model".into(),
        RatesInput {
            input: Some(2.0),
            cache_write: Some(3.0),
            cache_write_5m: Some(4.0),
            cache_write_1h: Some(5.0),
            ..Default::default()
        },
        at,
    )
    .await
    .unwrap();
    assert!(price.overridden);
    assert_eq!(price.rates.cache_write, Some(3.0));
    assert_eq!(price.rates.cache_write_5m, Some(4.0));
    assert_eq!(price.rates.cache_write_1h, Some(5.0));
    assert_eq!(
        rpc_pricing::handle_list(&service, None).await.unwrap(),
        vec![price]
    );
    assert!(
        rpc_pricing::handle_set(&service, "openai/model".into(), RatesInput::default(), 0)
            .await
            .is_err()
    );
    let failed = rpc_pricing::handle_refresh(&service).await.unwrap();
    assert!(failed.stale);
    assert!(failed.message.is_some());
    let id = AccountId::new("subscription");
    service
        .store()
        .unwrap()
        .upsert(AccountRecord {
            id: id.clone(),
            family: ProviderFamily::OpenAi,
            channel: Channel::Subscription,
            label: "My plan".into(),
            plan: None,
            secret: SecretRef::for_account(&id),
            state: AccountState::Disabled,
            origin: MachineId::new("native-instance"),
            sync: SecretSyncScope::Fleet,
            created_ms: 0,
            updated_ms: 0,
        })
        .unwrap();
    QuotaReader::new(service.store().unwrap().clone())
        .observe(
            &id,
            QuotaObservation {
                windows: vec![QuotaWindow {
                    window: "primary".into(),
                    used_bp: None,
                    resets_ms: Some(at + 1000),
                    limit_window_seconds: Some(18_000),
                }],
                credits: vec![],
                retry_after_ms: None,
                observed_ms: crate::reactor::now_ms(),
                source: QuotaSource::Passive,
                unified: None,
            },
        )
        .unwrap();
    let accounts = service.auth().unwrap().list().await.unwrap();
    assert_eq!(accounts[0].quota[0].used_percent, None);
    assert!(!accounts[0].quota[0].stale);
    let overview = rpc_usage::handle_overview(&service, query(UsageMachines::ThisMachine))
        .await
        .unwrap();
    assert!(overview.quota.is_empty());
    assert!(!accounts[0].enabled, "disabled accounts remain manageable with cached observations");
}

#[tokio::test]
async fn current_provider_limits_ignore_history_preserve_unknown_and_respect_account_scope() {
    let (_dir, service) = service();
    let store = service.store().unwrap();
    let now = crate::reactor::now_ms();
    for (id, label, family, channel) in [
        ("observed", "Observed subscription", ProviderFamily::Anthropic, Channel::Subscription),
        ("missing", "Unobserved subscription", ProviderFamily::OpenAi, Channel::Subscription),
        ("credit", "Credit-only API", ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }),
    ] {
        let id = AccountId::new(id);
        store
            .upsert(AccountRecord {
                id: id.clone(),
                family,
                channel,
                label: label.into(),
                plan: None,
                secret: SecretRef::for_account(&id),
                state: AccountState::Ready,
                origin: MachineId::new("native-instance"),
                sync: SecretSyncScope::Fleet,
                created_ms: 0,
                updated_ms: 0,
            })
            .unwrap();
    }
    let quota = QuotaReader::new(store.clone());
    quota
        .observe(
            &AccountId::new("observed"),
            QuotaObservation {
                windows: vec![],
                credits: vec![CreditBalance {
                    label: "Extra usage".into(),
                    balance: Some(12.0),
                    used: Some(3.0),
                    limit: Some(15.0),
                    unit: "USD".into(),
                    unlimited: Some(false),
                    enabled: Some(true),
                }],
                retry_after_ms: None,
                observed_ms: now - 900_001,
                source: QuotaSource::Probe,
                unified: None,
            },
        )
        .unwrap();
    quota
        .observe(
            &AccountId::new("observed"),
            QuotaObservation {
                windows: vec![
                    QuotaWindow {
                        window: "primary".into(),
                        used_bp: None,
                        resets_ms: Some(now + 3_600_000),
                        limit_window_seconds: Some(18_000),
                    },
                    QuotaWindow {
                        window: "secondary".into(),
                        used_bp: Some(1250),
                        resets_ms: None,
                        limit_window_seconds: Some(604_800),
                    },
                    QuotaWindow {
                        window: "weekly_scoped Fable".into(),
                        used_bp: Some(2100),
                        resets_ms: Some(now + 86_400_000),
                        limit_window_seconds: Some(604_800),
                    },
                ],
                credits: vec![],
                retry_after_ms: None,
                observed_ms: now,
                source: QuotaSource::Passive,
                unified: None,
            },
        )
        .unwrap();
    quota
        .observe(
            &AccountId::new("credit"),
            QuotaObservation {
                windows: vec![],
                credits: vec![CreditBalance {
                    label: "Provider credits".into(),
                    balance: None,
                    used: None,
                    limit: None,
                    unit: "credits".into(),
                    unlimited: None,
                    enabled: None,
                }],
                retry_after_ms: None,
                observed_ms: now,
                source: QuotaSource::Probe,
                unified: None,
            },
        )
        .unwrap();
    let historic = UsageQuery {
        to_ms: 1,
        models: Some(vec!["never-used-model".into()]),
        ..query(UsageMachines::Fleet)
    };
    let overview = rpc_usage::handle_overview(&service, historic.clone()).await.unwrap();
    assert_eq!((overview.totals.requests, overview.totals.attempts), (0, 0));
    assert_eq!(overview.totals.api_charges_usd, Money::default());
    assert_eq!(overview.quota.len(), 3);
    let observed = overview.quota.iter().find(|a| a.account_label == "Observed subscription").unwrap();
    assert_eq!(observed.windows.len(), 3);
    let primary = observed.windows.iter().find(|w| w.label == "5-hour").unwrap();
    assert_eq!(primary.used_percent, None);
    assert_eq!(primary.resets_ms, Some(now + 3_600_000));
    assert_eq!(primary.observed_ms, now);
    assert!(!primary.stale);
    let weekly = observed.windows.iter().find(|w| w.label == "Weekly").unwrap();
    assert_eq!(weekly.used_percent, Some(12.5));
    assert_eq!(weekly.resets_ms, None);
    let fable = observed.windows.iter().find(|w| w.label == "Weekly · Fable").unwrap();
    assert_eq!(fable.used_percent, Some(21.0));
    assert_eq!(fable.resets_ms, Some(now + 86_400_000));
    assert_eq!(fable.observed_ms, now);
    assert!(!fable.stale);
    let credits = &observed.credits[0];
    assert_eq!((credits.balance, credits.used, credits.limit), (Some(12.0), Some(3.0), Some(15.0)));
    assert_eq!(credits.unit, "USD");
    assert_eq!(credits.observed_ms, now - 900_001);
    assert!(credits.stale, "passive quota must not refresh credit observations");
    let missing = overview.quota.iter().find(|a| a.account_label == "Unobserved subscription").unwrap();
    assert!(missing.windows.is_empty());
    assert!(missing.credits.is_empty());
    let credit = overview.quota.iter().find(|a| a.account_label == "Credit-only API").unwrap();
    assert!(credit.windows.is_empty());
    assert_eq!((credit.credits[0].balance, credit.credits[0].used, credit.credits[0].limit), (None, None, None));
    assert!(!credit.credits[0].stale);
    let scoped = rpc_usage::handle_overview(&service, UsageQuery {
        accounts: Some(vec!["observed".into()]),
        ..historic.clone()
    }).await.unwrap();
    assert_eq!(scoped.quota, vec![observed.clone()]);
    let local = rpc_usage::handle_overview(&service, UsageQuery {
        machines: UsageMachines::ThisMachine,
        ..historic.clone()
    }).await.unwrap();
    assert_eq!(local.quota, overview.quota);
    let remote = rpc_usage::handle_overview(&service, UsageQuery {
        machines: UsageMachines::Only(vec!["other-instance".into()]),
        ..historic
    }).await.unwrap();
    assert!(remote.quota.is_empty(), "local observations must not masquerade as remote account limits");
}

#[tokio::test]
async fn current_allowances_follow_effective_availability_without_rewriting_history() {
    let (dir, service) = service();
    let replica = Arc::new(replica::ReplicaService::new(
        service.store().unwrap().clone(),
        Arc::new(crate::native_settings::NativeSettingsStore::open(
            dir.path(), "native-instance".into(),
        ).unwrap()),
        service.cancellation(),
        std::sync::Weak::new(),
    ));
    service.replica.set(replica).unwrap();
    seed_retry(&service).await;
    let store = service.store().unwrap();
    for (id, label, family, state) in [
        ("missing", "Unobserved Devin", ProviderFamily::Devin, AccountState::Ready),
        ("state-disabled", "Disabled Kimi", ProviderFamily::Kimi, AccountState::Disabled),
    ] {
        let id = AccountId::new(id);
        store.upsert(AccountRecord {
            id: id.clone(),
            family,
            channel: Channel::Subscription,
            label: label.into(),
            plan: Some("Pro".into()),
            secret: SecretRef::for_account(&id),
            state,
            origin: MachineId::new("native-instance"),
            sync: SecretSyncScope::Fleet,
            created_ms: 0,
            updated_ms: 0,
        }).unwrap();
    }
    let now = crate::reactor::now_ms();
    let quota = QuotaReader::new(store.clone());
    for id in ["api", "plan", "state-disabled"] {
        quota.observe(&AccountId::new(id), QuotaObservation {
            windows: if id == "api" { vec![] } else { vec![QuotaWindow {
                window: "primary".into(),
                used_bp: Some(2500),
                resets_ms: Some(now + 3_600_000),
                limit_window_seconds: Some(18_000),
            }] },
            credits: vec![CreditBalance {
                label: "Cached credits".into(),
                balance: Some(12.0),
                used: Some(3.0),
                limit: Some(15.0),
                unit: "USD".into(),
                unlimited: Some(false),
                enabled: Some(true),
            }],
            retry_after_ms: None,
            observed_ms: now,
            source: QuotaSource::Probe,
            unified: None,
        }).unwrap();
    }
    let q = query(UsageMachines::ThisMachine);
    let before = rpc_usage::handle_overview(&service, q.clone()).await.unwrap();
    assert_eq!(before.quota.len(), 3);
    assert_eq!((before.totals.requests, before.totals.attempts), (1, 3));
    assert_eq!(before.totals.api_charges_usd.usd, Some(0.000014));
    assert_eq!(before.totals.subscription_value_usd.usd, Some(0.000038));
    let plan = before.quota.iter().find(|a| a.account_label == "Subscription account").unwrap().clone();
    assert_eq!(plan.windows[0].used_percent, Some(25.0));
    assert_eq!(plan.credits[0].balance, Some(12.0));
    let missing = before.quota.iter().find(|a| a.account_label == "Unobserved Devin").unwrap();
    assert!(missing.windows.is_empty() && missing.credits.is_empty());
    let breakdown = rpc_usage::handle_breakdown(&service, q.clone(), Dimension::Account, 10).await.unwrap();
    let series = rpc_usage::handle_series(&service, q.clone(), UsageBucket::Hour).await.unwrap();
    let requests = rpc_usage::handle_requests(&service, q.clone(), None, 10).await.unwrap();
    let plan_query = UsageQuery { accounts: Some(vec!["plan".into()]), ..q.clone() };
    let plan_history = rpc_usage::handle_overview(&service, plan_query.clone()).await.unwrap().totals;

    let mut policy = rpc_policy::handle_get(&service).await.unwrap();
    for id in ["api", "plan", "missing"] {
        policy = rpc_policy::handle_set(&service, policy.revision, PolicyScope::Fleet, PolicyEdit::Set {
            field: format!("/accounts/{id}/enabled"),
            value: json!(false),
        }).await.unwrap();
    }
    let disabled = rpc_usage::handle_overview(&service, q.clone()).await.unwrap();
    assert!(disabled.quota.is_empty(), "fleet-disabled cached and unobserved accounts must disappear");
    assert!(rpc_usage::handle_overview(&service, query(UsageMachines::Fleet)).await.unwrap().quota.is_empty());
    let selected_disabled = rpc_usage::handle_overview(&service, plan_query).await.unwrap();
    assert!(selected_disabled.quota.is_empty());
    assert_eq!(selected_disabled.totals, plan_history, "explicit account history remains queryable after disable");
    assert_eq!(disabled.totals, before.totals);
    assert_eq!(rpc_usage::handle_breakdown(&service, q.clone(), Dimension::Account, 10).await.unwrap(), breakdown);
    assert_eq!(rpc_usage::handle_series(&service, q.clone(), UsageBucket::Hour).await.unwrap(), series);
    assert_eq!(rpc_usage::handle_requests(&service, q.clone(), None, 10).await.unwrap(), requests);
    let managed = service.auth().unwrap().list().await.unwrap();
    assert_eq!(managed.len(), 4, "availability must not remove editable account records");
    assert!(managed.iter().all(|a| !a.enabled));
    assert_eq!(managed.iter().find(|a| a.id == "plan").unwrap().credits.len(), 1);

    policy = rpc_policy::handle_set(&service, policy.revision, PolicyScope::ThisMachine, PolicyEdit::Set {
        field: "/accounts/plan/enabled".into(),
        value: json!(true),
    }).await.unwrap();
    assert!(!policy.fleet_policy.accounts["plan"].enabled);
    assert!(policy.policy.accounts["plan"].enabled);
    let local_override = rpc_usage::handle_overview(&service, q.clone()).await.unwrap();
    assert_eq!(local_override.quota, vec![plan]);
    assert_eq!(local_override.totals, before.totals);
    policy = rpc_policy::handle_set(&service, policy.revision, PolicyScope::ThisMachine, PolicyEdit::Set {
        field: "/accounts/state-disabled/enabled".into(),
        value: json!(true),
    }).await.unwrap();
    assert!(policy.policy.accounts["state-disabled"].enabled);
    assert_eq!(rpc_usage::handle_overview(&service, q.clone()).await.unwrap().quota, local_override.quota,
        "an enabled policy cannot override the disabled account state");
    policy = rpc_policy::handle_set(&service, policy.revision, PolicyScope::ThisMachine, PolicyEdit::Inherit {
        field: "/accounts/plan/enabled".into(),
    }).await.unwrap();
    assert!(rpc_usage::handle_overview(&service, q.clone()).await.unwrap().quota.is_empty());

    for id in ["api", "plan", "missing"] {
        policy = rpc_policy::handle_set(&service, policy.revision, PolicyScope::Fleet, PolicyEdit::Set {
            field: format!("/accounts/{id}/enabled"),
            value: json!(true),
        }).await.unwrap();
    }
    let restored = rpc_usage::handle_overview(&service, q.clone()).await.unwrap();
    assert_eq!(restored.quota, before.quota, "re-enable restores cached cards without a provider fetch");
    assert_eq!(restored.totals, before.totals);
    policy = rpc_policy::handle_set(&service, policy.revision, PolicyScope::ThisMachine, PolicyEdit::Set {
        field: "/accounts/api/enabled".into(),
        value: json!(false),
    }).await.unwrap();
    assert!(policy.fleet_policy.accounts["api"].enabled);
    let machine_disabled = rpc_usage::handle_overview(&service, q.clone()).await.unwrap();
    assert_eq!(machine_disabled.quota.len(), 2);
    assert!(machine_disabled.quota.iter().all(|a| a.account_label != "API account"));
    assert_eq!(machine_disabled.totals, before.totals);
    rpc_policy::handle_set(&service, policy.revision, PolicyScope::ThisMachine, PolicyEdit::Inherit {
        field: "/accounts/api/enabled".into(),
    }).await.unwrap();
    assert_eq!(rpc_usage::handle_overview(&service, q.clone()).await.unwrap().quota, before.quota);

    let mut account = store.get(&AccountId::new("state-disabled")).unwrap();
    account.state = AccountState::Ready;
    store.upsert(account).unwrap();
    let state_enabled = rpc_usage::handle_overview(&service, q.clone()).await.unwrap();
    assert_eq!(state_enabled.quota.len(), 4);
    let kimi = state_enabled.quota.iter().find(|a| a.account_label == "Disabled Kimi").unwrap();
    assert_eq!(kimi.windows[0].used_percent, Some(25.0));
    assert_eq!(kimi.credits[0].balance, Some(12.0));
    assert_eq!(state_enabled.totals, before.totals);
    assert_eq!(rpc_usage::handle_breakdown(&service, q.clone(), Dimension::Account, 10).await.unwrap(), breakdown);
    assert_eq!(rpc_usage::handle_series(&service, q.clone(), UsageBucket::Hour).await.unwrap(), series);
    assert_eq!(rpc_usage::handle_requests(&service, q, None, 10).await.unwrap(), requests);
}

#[tokio::test]
async fn live_updates_follow_usage_revisions_coalesce_and_cancel_on_shutdown() {
    async fn record(service: &GatewayService, id: &str, input: u64) {
        let store = service.store().unwrap();
        let now = crate::reactor::now_ms();
        let machine = MachineId::new("native-instance");
        let request = store.begin_request(NewRequest {
            id:RequestId::new(id), origin:machine.clone(),
            caller:CallerIdentity { machine, kind:CallerKind::ManagedSession { thread_id:"thread".into(), binding_id:"binding".into(), native_session_id:"session".into() }, scope:TokenScope { models:None, budget_usd_micros:None, expires_ms:i64::MAX } },
            subagent_hint:None, project_id:None, fleet_project_id:None,
            client_protocol:WireProtocol::OpenAiResponses, requested_model:"model".into(), resolved_model:None, created_ms:now,
        }).await.unwrap();
        let attempt = store.begin_attempt(NewAttempt {
            id:AttemptId::new(format!("{id}-attempt")), request:request.clone(), n:1,
            account:AccountId::new("live-account"), provider:ProviderFamily::OpenAi,
            channel:Channel::ApiKey { workspace_id: None }, upstream_model:"model".into(), upstream_protocol:WireProtocol::OpenAiResponses,
            route_reason:ReasonCode::ColdPick(ScheduleMode::Balanced), started_ms:now, injected_tools:Vec::new(),
        }).await.unwrap();
        let accounting = AccountingReport { input:Counter::Reported(input), output:Counter::Reported(2), ..Default::default() };
        store.finish_attempt(&attempt, AttemptOutcome {
            status:AttemptStatus::Succeeded, http_status:Some(200), error_class:None, failure:None, retry_after_ms:None,
            upstream_response_id:Some(format!("{id}-response")), usage:UsageReport { input:accounting.input.canonical(), output:accounting.output.canonical(), ..Default::default() },
            accounting, finished_ms:now + 1,
        }).await.unwrap();
        store.finish_request(&request, RequestOutcome { status:RequestStatus::Succeeded, resolved_model:None, first_byte_ms:None, finished_ms:now + 1 }).await.unwrap();
    }
    async fn live_with_input(updates: &mut tokio::sync::watch::Receiver<GatewaySnapshot>, input: u64) -> LiveUsage {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                updates.changed().await.unwrap();
                if let Some(GatewayItem::Live(live)) = updates.borrow_and_update().get(&StateKey::Live)
                    && live.threads.first().is_some_and(|thread| thread.totals.input.value == Some(input))
                { break live.clone(); }
            }
        }).await.unwrap()
    }
    let (_dir, service) = service();
    let id = AccountId::new("live-account");
    service.store().unwrap().upsert(AccountRecord {
        id:id.clone(), secret:SecretRef::for_account(&id), family:ProviderFamily::OpenAi, channel:Channel::ApiKey { workspace_id: None },
        label:"Live test".into(), plan:None, state:AccountState::Ready, origin:MachineId::new("native-instance"),
        sync:SecretSyncScope::Fleet, created_ms:0, updated_ms:0,
    }).unwrap();
    record(&service, "initial", 10).await;
    let mut updates = service.subscribe();
    service.start();
    let initial = live_with_input(&mut updates, 10).await;

    // Catalog/account writes still publish their own state, but must neither
    // wake usage accounting nor invalidate the existing Live payload.
    let store = service.store().unwrap();
    let revision = store.usage_revision();
    store.save_catalog_snapshot(&id, 1, Some(Vec::new())).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(store.usage_revision(), revision);
    assert_eq!(updates.borrow().get(&StateKey::Live), Some(&GatewayItem::Live(initial)));

    record(&service, "second", 1).await;
    let next = live_with_input(&mut updates, 11).await;
    assert_eq!((next.threads[0].totals.requests, next.threads[0].totals.attempts), (2, 2));
    record(&service, "third", 1).await;
    let after_delay = live_with_input(&mut updates, 12).await;
    assert_eq!((after_delay.threads[0].totals.requests, after_delay.threads[0].totals.attempts), (3, 3));
    assert!(after_delay.updated_ms - next.updated_ms >= 40, "usage commits share a short coalescing debounce");

    // Retention advances usage_revision, but preserves caller totals. A wake
    // with identical totals must not send a new Live item or updated_ms.
    let revision = store.usage_revision();
    let retained = store.retain_usage(crate::reactor::now_ms() + noli_gateway::ledger::retention::RAW_RETENTION_MS + 100, 100).await.unwrap();
    assert_eq!(retained.requests, 3);
    assert!(store.usage_revision() > revision);
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(updates.borrow().get(&StateKey::Live), Some(&GatewayItem::Live(after_delay)));
    assert!(updates.borrow().contains_key(&StateKey::Pricing));
    service.shutdown();
    let snapshot = updates.borrow_and_update().clone();
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(*updates.borrow(), snapshot);
}

/// Catalog records change no totals, yet an open Metrics view must learn of
/// them: a project metadata change republishes the Live item, and nothing
/// else does.
#[tokio::test]
async fn project_metadata_changes_republish_live_usage() {
    let (_dir, service) = service();
    let mut updates = service.subscribe();
    service.start();
    let initial = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(GatewayItem::Live(live)) = updates.borrow_and_update().get(&StateKey::Live) { break live.clone(); }
            updates.changed().await.unwrap();
        }
    }).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(updates.borrow_and_update().get(&StateKey::Live), Some(&GatewayItem::Live(initial.clone())), "idle: no republish");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    // Publishing/applying catalog records commits the usage revision before
    // notifying metadata. Both are pending when the biased select resumes.
    service.store().unwrap().write_blocking(|db| {
        db.execute("UPDATE usage_projection_meta SET revision=revision+1 WHERE singleton=1", []).unwrap();
        Ok(())
    }).unwrap();
    service.projects.metadata_changed();
    let next = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            updates.changed().await.unwrap();
            if let Some(GatewayItem::Live(live)) = updates.borrow_and_update().get(&StateKey::Live)
                && live.updated_ms > initial.updated_ms
            { break live.clone(); }
        }
    }).await.unwrap();
    assert_eq!(next.threads, initial.threads, "totals are unchanged; only the item is new");
    service.shutdown();
}

async fn accounts_where(updates: &mut tokio::sync::watch::Receiver<GatewaySnapshot>, ok: impl Fn(&[AccountView]) -> bool) -> Vec<AccountView> {
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            if let Some(GatewayItem::Accounts(accounts)) = updates.borrow_and_update().get(&StateKey::Accounts)
                && ok(accounts)
            { return accounts.clone(); }
            updates.changed().await.unwrap();
        }
    }).await.unwrap()
}

#[tokio::test]
async fn account_list_follows_account_revision_and_freshness_deadline_only() {
    use std::sync::atomic::Ordering;
    let (_dir, service) = service();
    let store = service.store().unwrap();
    let id = AccountId::new("listed-account");
    let record = AccountRecord {
        id:id.clone(), secret:SecretRef::for_account(&id), family:ProviderFamily::OpenAi, channel:Channel::ApiKey { workspace_id: None },
        label:"Before".into(), plan:None, state:AccountState::Ready, origin:MachineId::new("native-instance"),
        sync:SecretSyncScope::ThisMachine, created_ms:0, updated_ms:0,
    };
    store.upsert(record.clone()).unwrap();
    // The observation stays fresh for three more seconds; nothing commits when
    // it turns stale, so only a time-based wake can republish it.
    let observed = crate::reactor::now_ms() - noli_gateway::quota::FRESH_MS + 3_000;
    QuotaReader::new(store.clone()).observe(&id, QuotaObservation {
        windows: vec![QuotaWindow { window: "5h".into(), used_bp: Some(100), resets_ms: None, limit_window_seconds: None }],
        credits: Vec::new(), retry_after_ms: None, observed_ms: observed, source: QuotaSource::Probe,
        unified: None,
    }).unwrap();
    let mut updates = service.subscribe();
    service.start();
    let auth = service.auth().unwrap().clone();
    let stale = |accounts: &[AccountView]| accounts.first().and_then(|account| account.quota.first()).map(|window| window.stale);
    accounts_where(&mut updates, |accounts| stale(accounts) == Some(false)).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let runs = auth.list_runs.load(Ordering::SeqCst);

    // Usage and other unrelated commits never re-run the account list.
    let revision = store.revision();
    seed(&service);
    record_unrelated(&service).await;
    assert!(store.revision() > revision);
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert_eq!(auth.list_runs.load(Ordering::SeqCst), runs, "unrelated writes must not re-list accounts");

    // Staleness is published at its deadline without any commit.
    accounts_where(&mut updates, |accounts| stale(accounts) == Some(true)).await;
    let after_deadline = auth.list_runs.load(Ordering::SeqCst);
    assert!((runs + 1..=runs + 2).contains(&after_deadline), "one time-based re-list, not a periodic rescan");
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert_eq!(auth.list_runs.load(Ordering::SeqCst), after_deadline, "no further deadline: the list stays idle");

    // An account commit re-lists promptly.
    store.upsert(AccountRecord { label:"After".into(), updated_ms:1, ..record }).unwrap();
    accounts_where(&mut updates, |accounts| accounts.first().is_some_and(|account| account.label == "After")).await;
    service.shutdown();
}

fn quota_account(service: &GatewayService, id: &str) -> AccountId {
    let id = AccountId::new(id);
    service.store().unwrap().upsert(AccountRecord {
        id:id.clone(), secret:SecretRef::for_account(&id), family:ProviderFamily::OpenAi, channel:Channel::ApiKey { workspace_id: None },
        label:id.to_string(), plan:None, state:AccountState::Ready, origin:MachineId::new("native-instance"),
        sync:SecretSyncScope::ThisMachine, created_ms:0, updated_ms:0,
    }).unwrap();
    id
}

fn insert_quota(service: &GatewayService, account: &AccountId, history: bool, used: i64, resets: i64, observed: i64) {
    if !history {
        // Current observations must publish through the quota cache owner.
        QuotaReader::new(service.store().unwrap().clone()).observe(account, QuotaObservation {
            windows: vec![QuotaWindow { window: "5h".into(), used_bp: Some(u32::try_from(used).unwrap()), resets_ms: Some(resets), limit_window_seconds: None }],
            credits: Vec::new(), retry_after_ms: None, observed_ms: observed, source: QuotaSource::Probe,
            unified: None,
        }).unwrap();
        return;
    }
    let account = account.to_string();
    service.store().unwrap().write_blocking(move |c| {
        c.execute("INSERT INTO quota_observation_history(account_id,window,used_bp,resets_ms,observed_ms,source) VALUES (?1,'5h',?2,?3,?4,'probe')", rusqlite::params![account, used, resets, observed])
            .map(|_| ()).map_err(|error| noli_gateway::store::StoreError::Database(error.to_string()))
    }).unwrap();
}

/// Waits until startup commits and their account lists have finished.
async fn settled_accounts(service: &GatewayService) -> (u64, usize) {
    use std::sync::atomic::Ordering;
    let (store, auth) = (service.store().unwrap(), service.auth().unwrap().clone());
    loop {
        let before = (store.account_revision(), auth.list_runs.load(Ordering::SeqCst));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        if before == (store.account_revision(), auth.list_runs.load(Ordering::SeqCst)) && before.1 > 0 { return before; }
    }
}

#[tokio::test]
async fn account_freshness_crossed_while_listing_is_republished_without_writes() {
    use std::sync::atomic::Ordering;
    let (_dir, service) = service();
    let store = service.store().unwrap();
    let id = quota_account(&service, "slow-list");
    let start = crate::reactor::now_ms();
    // Turns stale 5 s from now.
    insert_quota(&service, &id, false, 100, start + 10 * 3_600_000, start - noli_gateway::quota::FRESH_MS + 5_000);
    let auth = service.auth().unwrap().clone();
    let mut updates = service.subscribe();
    service.start();
    let (_, runs) = settled_accounts(&service).await;
    // One account commit 1.5 s before the boundary starts a list that takes
    // 2.5 s, so the boundary passes while it is running.
    tokio::time::sleep(std::time::Duration::from_millis(u64::try_from(start + 3_500 - crate::reactor::now_ms()).expect("settled before the boundary"))).await;
    *auth.list_delay.lock() = std::time::Duration::from_millis(2_500);
    let revision = store.account_revision();
    store.upsert(AccountRecord {
        id:id.clone(), secret:SecretRef::for_account(&id), family:ProviderFamily::OpenAi, channel:Channel::ApiKey { workspace_id: None },
        label:"relabelled".into(), plan:None, state:AccountState::Ready, origin:MachineId::new("native-instance"),
        sync:SecretSyncScope::ThisMachine, created_ms:0, updated_ms:1,
    }).unwrap();
    let stale = |accounts: &[AccountView]| accounts.first().and_then(|account| account.quota.first()).map(|window| window.stale);
    accounts_where(&mut updates, |accounts| accounts.first().is_some_and(|account| account.label == "relabelled") && stale(accounts) == Some(false)).await;
    accounts_where(&mut updates, |accounts| stale(accounts) == Some(true)).await;
    assert_eq!(store.account_revision(), revision + 1, "only the relabel committed");
    assert_eq!(auth.list_runs.load(Ordering::SeqCst), runs + 2, "the relabel list plus one immediate follow-up");
    service.shutdown();
}

#[tokio::test]
async fn account_forecasts_follow_history_window_and_future_observations_without_writes() {
    let (_dir, service) = service();
    let store = service.store().unwrap();
    let now = crate::reactor::now_ms();
    let reset = now + 10 * 3_600_000;
    // A: fresh observation; its oldest forecast sample leaves the 24 h
    // window in 5 s, which changes the burn rate.
    let sliding = quota_account(&service, "sliding-history");
    let current = now - 60_000;
    insert_quota(&service, &sliding, false, 5_000, reset, current);
    let mut sample = now - 86_400_000 + 5_000;
    let mut used = 1_000;
    while sample < current {
        insert_quota(&service, &sliding, true, used, reset, sample);
        sample += 899_000;
        used += 40;
    }
    // B: an observation slightly in the future is not stale, but forecasts
    // only once it is no longer ahead of the clock (3.5 s from now).
    let future = quota_account(&service, "future-observation");
    insert_quota(&service, &future, false, 5_000, reset, now + 3_500);
    insert_quota(&service, &future, true, 4_000, reset, now - 60_000);
    let mut updates = service.subscribe();
    service.start();
    let (revision, _) = settled_accounts(&service).await;
    let burn = |accounts: &[AccountView], label: &str| accounts.iter().find(|account| account.label == label)
        .and_then(|account| account.quota.first()).and_then(|window| window.burn_rate_percent_per_hour);
    let initial = accounts_where(&mut updates, |accounts| accounts.len() == 2).await;
    assert!(crate::reactor::now_ms() < now + 3_500, "settled before the first transition");
    let before = burn(&initial, "sliding-history").expect("history forecast");
    assert_eq!(burn(&initial, "future-observation"), None, "a future observation has no forecast yet");
    accounts_where(&mut updates, |accounts| burn(accounts, "future-observation").is_some()).await;
    let slid = accounts_where(&mut updates, |accounts| burn(accounts, "sliding-history").is_some_and(|rate| rate != before)).await;
    assert!(burn(&slid, "sliding-history").is_some());
    assert_eq!(store.account_revision(), revision, "forecast transitions were time-driven, not commits");
    service.shutdown();
}

async fn record_unrelated(service: &GatewayService) {
    let store = service.store().unwrap();
    store.write(|c| {
        c.execute_batch("CREATE TABLE IF NOT EXISTS unrelated_probe(value INTEGER); INSERT INTO unrelated_probe VALUES (1);")
            .map_err(|error| noli_gateway::store::StoreError::Database(error.to_string()))
    }).await.unwrap();
}

#[tokio::test]
async fn live_thread_totals_match_full_projection_after_incremental_updates() {
    async fn record(service: &GatewayService, id: &str, thread: &str, input: u64) {
        let store = service.store().unwrap();
        let now = crate::reactor::now_ms();
        let machine = MachineId::new("native-instance");
        let request = store.begin_request(NewRequest {
            id:RequestId::new(id), origin:machine.clone(),
            caller:CallerIdentity { machine, kind:CallerKind::ManagedSession { thread_id:thread.into(), binding_id:"binding".into(), native_session_id:"session".into() }, scope:TokenScope { models:None, budget_usd_micros:None, expires_ms:i64::MAX } },
            subagent_hint:None, project_id:None, fleet_project_id:None,
            client_protocol:WireProtocol::OpenAiResponses, requested_model:"model".into(), resolved_model:None, created_ms:now,
        }).await.unwrap();
        let attempt = store.begin_attempt(NewAttempt {
            id:AttemptId::new(format!("{id}-attempt")), request:request.clone(), n:1,
            account:AccountId::new("live-account"), provider:ProviderFamily::OpenAi,
            channel:Channel::ApiKey { workspace_id: None }, upstream_model:"model".into(), upstream_protocol:WireProtocol::OpenAiResponses,
            route_reason:ReasonCode::ColdPick(ScheduleMode::Balanced), started_ms:now, injected_tools:Vec::new(),
        }).await.unwrap();
        let accounting = AccountingReport { input:Counter::Reported(input), output:Counter::Reported(2), ..Default::default() };
        store.finish_attempt(&attempt, AttemptOutcome {
            status:AttemptStatus::Succeeded, http_status:Some(200), error_class:None, failure:None, retry_after_ms:None,
            upstream_response_id:Some(format!("{id}-response")), usage:UsageReport { input:accounting.input.canonical(), output:accounting.output.canonical(), ..Default::default() },
            accounting, finished_ms:now + 1,
        }).await.unwrap();
        store.finish_request(&request, RequestOutcome { status:RequestStatus::Succeeded, resolved_model:None, first_byte_ms:None, finished_ms:now + 1 }).await.unwrap();
    }
    let (_dir, service) = service();
    let store = service.store().unwrap();
    let id = AccountId::new("live-account");
    store.upsert(AccountRecord {
        id:id.clone(), secret:SecretRef::for_account(&id), family:ProviderFamily::OpenAi, channel:Channel::ApiKey { workspace_id: None },
        label:"Live test".into(), plan:None, state:AccountState::Ready, origin:MachineId::new("native-instance"),
        sync:SecretSyncScope::Fleet, created_ms:0, updated_ms:0,
    }).unwrap();
    record(&service, "seed", "thread-0", 1).await;
    let mut updates = service.subscribe();
    service.start();
    let reader = usage_reader(store.clone(), MachineId::new("native-instance"));
    // Deterministic pseudo-random threads and amounts, published in bursts.
    let mut state = 0x2545_f491_u64;
    for round in 0..6 {
        for n in 0..5 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let thread = format!("thread-{}", (state >> 33) % 7);
            record(&service, &format!("r{round}-{n}"), &thread, 1 + (state >> 40) % 1000).await;
        }
        let full = tokio::task::spawn_blocking({
            let reader = reader.clone();
            move || reader.threads().unwrap().into_iter()
                .map(|(thread_id, totals)| ThreadUsage { thread_id, totals: super::rpc_usage::totals(totals) })
                .collect::<Vec<_>>()
        }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(GatewayItem::Live(live)) = updates.borrow_and_update().get(&StateKey::Live)
                    && live.threads == full
                { break; }
                updates.changed().await.unwrap();
            }
        }).await.expect("incremental live totals equal the full projection");
    }
    service.shutdown();
}
#[test]
fn scope_deserialization_accepts_frontend_contract() {
    let query:UsageQuery=serde_json::from_value(json!({"from_ms":0,"to_ms":1,"machines":{"scope":"this_machine"},"accounts":null,"models":null,"thread_id":null,"component":null})).unwrap();
    assert_eq!(query.machines, UsageMachines::ThisMachine);
}

#[tokio::test]
async fn incomplete_reported_usage_projects_observed_cost_and_timeout_without_fake_upstream_status() {
    use noli_gateway::{canonical::TimeoutPhase, ledger::AttemptFailure};
    let (_dir, service) = service();
    seed(&service);
    let report = AccountingReport {
        completeness: noli_gateway::pricing::normalize::UsageCompleteness::Partial,
        input: Counter::Reported(10), output: Counter::Reported(20),
        cache_read: Counter::NotApplicable, cache_write: Counter::NotApplicable,
        cache_write_5m: Counter::NotApplicable, cache_write_1h: Counter::NotApplicable,
        reasoning: Counter::NotApplicable, images: Counter::NotApplicable,
        web_search_calls: Counter::NotApplicable,
    };
    service.store().unwrap().write_blocking(move |conn| {
        conn.execute("UPDATE attempts SET status='failed_after_delivery',http_status=200,failure_json=?1,accounting_json=?2 WHERE id='a-local'", rusqlite::params![
            serde_json::to_string(&AttemptFailure::Timeout { phase: TimeoutPhase::StreamIdle }).unwrap(),
            serde_json::to_string(&report).unwrap(),
        ]).unwrap();
        Ok(())
    }).unwrap();
    let q = query(UsageMachines::ThisMachine);
    let totals = rpc_usage::handle_overview(&service, q.clone()).await.unwrap().totals;
    assert_eq!(totals.input, Tok { value: Some(10), quality: UsageQuality::Reported, completeness: UsageCompleteness::Partial });
    assert_eq!(totals.output.completeness, UsageCompleteness::Partial);
    assert_eq!(totals.api_charges_usd.usd, Some(0.000123));
    assert_eq!(totals.api_charges_usd.completeness, UsageCompleteness::Partial);
    assert_eq!(totals.subscription_value_usd.usd, Some(0.0));
    assert_eq!(totals.subscription_value_usd.completeness, UsageCompleteness::Complete);
    let requests = rpc_usage::handle_requests(&service, q, None, 10).await.unwrap();
    assert_eq!(requests.rows[0].attempts[0].status_label, "Timed out (stream idle)");
    assert_eq!(requests.rows[0].attempts[0].upstream_http_status, Some(200));
    let messages = rpc_usage::handle_messages(&service, "thread".into(), vec!["response".into()]).await.unwrap();
    assert_eq!(messages[0].totals.input.completeness, UsageCompleteness::Partial);
    assert_eq!(messages[0].totals.api_charges_usd.completeness, UsageCompleteness::Partial);
}

#[tokio::test]
async fn legacy_success_does_not_imply_final_accounting_usage() {
    let (_dir, service) = service();
    seed(&service);
    let totals = rpc_usage::handle_overview(&service, query(UsageMachines::ThisMachine)).await.unwrap().totals;
    assert_eq!(totals.input.value, Some(10));
    assert_eq!(totals.input.quality, UsageQuality::Reported);
    assert_eq!(totals.input.completeness, UsageCompleteness::Unknown);
    assert_eq!(totals.api_charges_usd.usd, Some(0.000123));
    assert_eq!(totals.api_charges_usd.completeness, UsageCompleteness::Unknown);
}

#[tokio::test]
async fn upstream_diagnostics_project_readable_status_without_inventing_http_status() {
    use noli_gateway::{
        canonical::{UpstreamDiagnostic, UpstreamErrorCode, UpstreamEvent, UpstreamPhase, UpstreamStatusSource},
        ledger::AttemptFailure,
    };
    let (_dir, service) = service();
    seed(&service);
    for (source, reported_status, http_status) in [
        (UpstreamStatusSource::Http, Some(502), Some(502)),
        (UpstreamStatusSource::InBand, Some(502), Some(200)),
        (UpstreamStatusSource::Inferred, None, Some(101)),
        (UpstreamStatusSource::Inferred, None, None),
    ] {
        let diagnostic = UpstreamDiagnostic {
            phase: UpstreamPhase::SseStream, event: Some(UpstreamEvent::ResponseFailed),
            code: Some(UpstreamErrorCode::ServerError),
            error_type: Some(UpstreamErrorCode::from_token("fixture-secret https://private.invalid")),
            status_source: source, reported_status,
            transport_category: None, websocket_close_code: None, context_tokens: None, detail: None, request_id: None, thinking_binding: None,
        };
        service.store().unwrap().write_blocking(move |conn| {
            conn.execute("UPDATE attempts SET status='failed_after_delivery',http_status=?1,failure_json=?2 WHERE id='a-local'", rusqlite::params![
                http_status, serde_json::to_string(&AttemptFailure::Upstream { diagnostic }).unwrap(),
            ]).unwrap();
            Ok(())
        }).unwrap();
        let page = rpc_usage::handle_requests(&service, query(UsageMachines::ThisMachine), None, 10).await.unwrap();
        let attempt = &page.rows[0].attempts[0];
        assert_eq!(attempt.upstream_http_status, http_status);
        let serialized = serde_json::to_string(&page).unwrap();
        assert!(!serialized.contains("fixture-secret"));
        assert!(!serialized.contains("private.invalid"));
    }
    // Historical upstream failures have no diagnostic and keep the old label.
    service.store().unwrap().write_blocking(|conn| {
        conn.execute("UPDATE attempts SET http_status=NULL,failure_json=NULL WHERE id='a-local'", []).unwrap();
        Ok(())
    }).unwrap();
    let page = rpc_usage::handle_requests(&service, query(UsageMachines::ThisMachine), None, 10).await.unwrap();
    assert_eq!(page.rows[0].attempts[0].upstream_http_status, None);
}

fn plan_savings_service() -> (tempfile::TempDir, GatewayService) {
    let (dir, service) = service();
    Pricing::new(service.store().unwrap().clone()).set("openai/savings-model".into(), Rates {
        input: Some(1.0), output: Some(2.0), ..Default::default()
    }, 0, 0).unwrap();
    let replica = Arc::new(replica::ReplicaService::new(
        service.store().unwrap().clone(),
        Arc::new(crate::native_settings::NativeSettingsStore::open(
            dir.path(), "native-instance".into(),
        ).unwrap()),
        service.cancellation(),
        std::sync::Weak::new(),
    ));
    service.replica.set(replica).unwrap();
    (dir, service)
}

async fn record_plan_value(service: &GatewayService, id: &str, machine: &str, account: &str, dollars: u64) {
    let store = service.store().unwrap();
    let machine = MachineId::new(machine);
    let request = store.begin_request(NewRequest {
        id: RequestId::new(id), origin: machine.clone(),
        caller: CallerIdentity {
            machine, kind: CallerKind::ManagedSession {
                thread_id: "savings-thread".into(), binding_id: "binding".into(), native_session_id: "session".into(),
            },
            scope: TokenScope { models: None, budget_usd_micros: None, expires_ms: i64::MAX },
        },
        subagent_hint: None, project_id: None, fleet_project_id: None,
        client_protocol: WireProtocol::OpenAiResponses,
        requested_model: "savings-model".into(), resolved_model: None, created_ms: 100,
    }).await.unwrap();
    let attempt = store.begin_attempt(NewAttempt {
        id: AttemptId::new(format!("{id}-attempt")), request: request.clone(), n: 1,
        account: AccountId::new(account), provider: ProviderFamily::OpenAi,
        channel: Channel::Subscription, upstream_model: "savings-model".into(),
        upstream_protocol: WireProtocol::OpenAiResponses,
        route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced), started_ms: 100,
        injected_tools: Default::default(),
    }).await.unwrap();
    let accounting = AccountingReport {
        completeness: noli_gateway::pricing::normalize::UsageCompleteness::Complete,
        input: Counter::Reported(dollars * 1_000_000), output: Counter::Reported(0),
        cache_read: Counter::Reported(0), cache_write: Counter::NotApplicable,
        cache_write_5m: Counter::NotApplicable, cache_write_1h: Counter::NotApplicable,
        reasoning: Counter::Reported(0), images: Counter::NotApplicable,
        web_search_calls: Counter::NotApplicable,
    };
    store.finish_attempt(&attempt, AttemptOutcome {
        status: AttemptStatus::Succeeded, http_status: Some(200), failure: None,
        error_class: None, retry_after_ms: None, upstream_response_id: None,
        usage: UsageReport {
            input: accounting.input.canonical(), output: accounting.output.canonical(),
            cache_read: accounting.cache_read.canonical(), reasoning: accounting.reasoning.canonical(),
            ..Default::default()
        },
        accounting, finished_ms: 150,
    }).await.unwrap();
    store.finish_request(&request, RequestOutcome {
        status: RequestStatus::Succeeded, resolved_model: Some("savings-model".into()),
        first_byte_ms: None, finished_ms: 150,
    }).await.unwrap();
}

fn savings_query(machines: UsageMachines) -> UsageQuery {
    UsageQuery { to_ms: 2_629_800_000, ..query(machines) }
}

async fn set_plan_price(service: &GatewayService, scope: PolicyScope, account: &str, price: Option<f64>) {
    let revision = rpc_policy::handle_get(service).await.unwrap().revision;
    rpc_policy::handle_set(service, revision, scope, PolicyEdit::Set {
        field: format!("/accounts/{account}/monthly_plan_usd"), value: json!(price),
    }).await.unwrap();
}

#[tokio::test]
async fn plan_savings_bills_shared_account_once_and_uses_scope_prices() {
    let (_dir, service) = plan_savings_service();
    let store = service.store().unwrap();
    let id = AccountId::new("shared-plan");
    store.upsert(AccountRecord {
        id: id.clone(), family: ProviderFamily::OpenAi, channel: Channel::Subscription,
        label: "Shared plan".into(), plan: None, secret: SecretRef::for_account(&id),
        state: AccountState::Ready, origin: MachineId::new("native-instance"),
        sync: SecretSyncScope::Fleet, created_ms: 0, updated_ms: 0,
    }).unwrap();
    record_plan_value(&service, "savings-local", "native-instance", "shared-plan", 100).await;
    record_plan_value(&service, "savings-remote", "other-instance", "shared-plan", 200).await;
    let unpriced = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    assert_eq!(unpriced.plan_savings.accounts, 1);
    assert_eq!(unpriced.plan_savings.api_equivalent_usd.usd, Some(300.0));
    assert_eq!(unpriced.plan_savings.missing_price_accounts, vec!["Shared plan"]);
    assert_eq!(unpriced.plan_savings.configured_plan_cost_usd, None);
    assert_eq!(unpriced.plan_savings.value_ratio, None);
    set_plan_price(&service, PolicyScope::Fleet, "shared-plan", Some(30.0)).await;
    // An unused configured plan must not add a bill to this interval.
    set_plan_price(&service, PolicyScope::Fleet, "unused-plan", Some(999.0)).await;
    set_plan_price(&service, PolicyScope::ThisMachine, "shared-plan", Some(10.0)).await;
    set_plan_price(&service, PolicyScope::Machine("other-instance".into()), "shared-plan", Some(50.0)).await;
    let fleet = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    assert_eq!(fleet.plan_savings.accounts, 1);
    assert_eq!(fleet.plan_savings.configured_plan_cost_usd, Some(30.0));
    assert_eq!(fleet.plan_savings.value_ratio, Some(10.0));
    assert!(fleet.plan_savings.uses_fleet_prices);
    let local = rpc_usage::handle_overview(&service, savings_query(UsageMachines::ThisMachine)).await.unwrap();
    assert_eq!(local.plan_savings.api_equivalent_usd.usd, Some(100.0));
    assert_eq!(local.plan_savings.configured_plan_cost_usd, Some(10.0));
    assert_eq!(local.plan_savings.value_ratio, Some(10.0));
    assert!(!local.plan_savings.uses_fleet_prices);
    let remote = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Only(vec!["other-instance".into()]))).await.unwrap();
    assert_eq!(remote.plan_savings.api_equivalent_usd.usd, Some(200.0));
    assert_eq!(remote.plan_savings.configured_plan_cost_usd, Some(50.0));
    assert_eq!(remote.plan_savings.value_ratio, Some(4.0));
    let both = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Only(vec!["native-instance".into(), "other-instance".into()]))).await.unwrap();
    assert_eq!(both.plan_savings, fleet.plan_savings);
    let one_day = rpc_usage::handle_overview(&service, UsageQuery {
        to_ms: 86_400_000, ..savings_query(UsageMachines::Fleet)
    }).await.unwrap();
    assert!((one_day.plan_savings.configured_plan_cost_usd.unwrap() - 30.0 / 30.4375).abs() < 1e-12);
    let excluded = rpc_usage::handle_overview(&service, UsageQuery {
        accounts: Some(vec!["unused-plan".into()]), ..savings_query(UsageMachines::Fleet)
    }).await.unwrap();
    assert_eq!(excluded.plan_savings.accounts, 0);
    assert_eq!(excluded.plan_savings.value_ratio, None);
    let mut account = store.get(&id).unwrap();
    account.state = AccountState::Disabled;
    store.upsert(account).unwrap();
    assert_eq!(rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap().plan_savings, fleet.plan_savings,
        "disabling a plan must not rewrite historical costs");
    store.retain_usage(noli_gateway::ledger::retention::RAW_RETENTION_MS + 86_400_000, 100).await.unwrap();
    store.retain_usage(noli_gateway::ledger::retention::HOURLY_RETENTION_MS + 86_400_000, 100).await.unwrap();
    let widened = rpc_usage::handle_overview(&service, UsageQuery {
        from_ms: 50, to_ms: 200, ..savings_query(UsageMachines::Fleet)
    }).await.unwrap();
    assert_eq!(widened.totals.interval.as_ref().unwrap().resolution, UsageResolution::Day);
    assert_eq!(widened.totals.interval.as_ref().unwrap().start_ms, 0);
    assert_eq!(widened.totals.interval.as_ref().unwrap().end_ms, 86_400_000);
    assert_eq!(widened.plan_savings.configured_plan_cost_usd, one_day.plan_savings.configured_plan_cost_usd,
        "plan costs must use the widened answered interval, not requested milliseconds");
}

#[tokio::test]
async fn plan_savings_keeps_remote_and_unpriced_account_history_honest() {
    let (_dir, service) = plan_savings_service();
    // No local credential metadata: synchronized prices are keyed by the same
    // identity as the ledger, not by the locally available account list.
    record_plan_value(&service, "remote-priced", "other-instance", "remote-plan", 100).await;
    set_plan_price(&service, PolicyScope::Fleet, "remote-plan", Some(20.0)).await;
    let priced = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    assert_eq!(priced.plan_savings.accounts, 1);
    assert_eq!(priced.plan_savings.configured_plan_cost_usd, Some(20.0));
    assert_eq!(priced.plan_savings.value_ratio, Some(5.0));
    record_plan_value(&service, "remote-unpriced", "other-instance", "missing-plan", 100).await;
    let missing = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    assert_eq!(missing.plan_savings.accounts, 2);
    assert_eq!(missing.plan_savings.api_equivalent_usd.usd, Some(200.0));
    assert!(missing.plan_savings.missing_price_accounts.is_empty());
    let unlisted = |savings: &PlanSavings, id: &str| savings.unlisted_accounts.iter()
        .find(|account| account.account_id == id).map(|account| (account.label.clone(), account.monthly_plan_usd));
    assert_eq!(missing.plan_savings.unlisted_accounts.len(), 2);
    assert_eq!(unlisted(&missing.plan_savings, "missing-plan"), Some(("Removed account".into(), None)));
    assert_eq!(unlisted(&missing.plan_savings, "remote-plan"), Some(("Removed account".into(), Some(20.0))));
    assert_eq!(missing.plan_savings.configured_plan_cost_usd, None);
    assert_eq!(missing.plan_savings.value_ratio, None);
    // Zero is a configured bill, so only the other plan is charged.
    set_plan_price(&service, PolicyScope::Fleet, "missing-plan", Some(0.0)).await;
    let zero = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    assert_eq!(unlisted(&zero.plan_savings, "missing-plan"), Some(("Removed account".into(), Some(0.0))),
        "a priced unlisted plan stays listed so its price can be corrected");
    assert_eq!(zero.plan_savings.configured_plan_cost_usd, Some(20.0));
    assert_eq!(zero.plan_savings.value_ratio, Some(10.0));
    set_plan_price(&service, PolicyScope::Fleet, "remote-plan", Some(0.0)).await;
    let free = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    assert_eq!(free.plan_savings.configured_plan_cost_usd, None);
    assert_eq!(free.plan_savings.value_ratio, None, "zero price is not an infinite multiplier");
    set_plan_price(&service, PolicyScope::Fleet, "remote-plan", Some(20.0)).await;
    let scoped = rpc_usage::handle_overview(&service, UsageQuery {
        accounts: Some(vec!["remote-plan".into()]), ..savings_query(UsageMachines::Fleet)
    }).await.unwrap();
    assert_eq!(scoped.plan_savings, priced.plan_savings);
    let local = rpc_usage::handle_overview(&service, savings_query(UsageMachines::ThisMachine)).await.unwrap();
    assert_eq!(local.plan_savings.accounts, 0);
    assert_eq!(local.plan_savings.configured_plan_cost_usd, None);
}

/// #152: history under an ID with no record here is priced by that ID, never
/// merged into a live plan that shares its label.
#[tokio::test]
async fn plan_savings_prices_unlisted_history_by_its_ledger_id() {
    let (_dir, service) = plan_savings_service();
    let store = service.store().unwrap();
    let plan = |id: &str| {
        let id = AccountId::new(id);
        AccountRecord {
            id: id.clone(), family: ProviderFamily::OpenAi, channel: Channel::Subscription,
            label: "Max".into(), plan: None, secret: SecretRef::for_account(&id),
            state: AccountState::Ready, origin: MachineId::new("native-instance"),
            sync: SecretSyncScope::Fleet, created_ms: 0, updated_ms: 0,
        }
    };
    store.upsert_with_identity(plan("live-plan"), Some("live@example.com".into())).unwrap();
    set_plan_price(&service, PolicyScope::Fleet, "live-plan", Some(200.0)).await;
    record_plan_value(&service, "live-usage", "native-instance", "live-plan", 300).await;
    // A removed sign-in with the same label and no authenticated email.
    store.upsert(plan("old-plan")).unwrap();
    record_plan_value(&service, "old-usage", "other-instance", "old-plan", 100).await;
    store.remove(&AccountId::new("old-plan")).unwrap();
    let unlisted = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    assert_eq!(unlisted.plan_savings.accounts, 2, "a shared label never merges plans");
    assert_eq!(unlisted.plan_savings.api_equivalent_usd.usd, Some(400.0));
    assert!(unlisted.plan_savings.missing_price_accounts.is_empty(), "the live plan is priced");
    assert_eq!(unlisted.plan_savings.unlisted_accounts, vec![UnlistedPlanAccount {
        account_id: "old-plan".into(), label: "Max".into(), monthly_plan_usd: None,
    }]);
    assert_eq!(unlisted.plan_savings.configured_plan_cost_usd, None);
    assert_eq!(unlisted.plan_savings.value_ratio, None);
    set_plan_price(&service, PolicyScope::Fleet, "old-plan", Some(0.0)).await;
    let priced = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    assert_eq!(priced.plan_savings.unlisted_accounts[0].monthly_plan_usd, Some(0.0));
    assert_eq!(priced.plan_savings.api_equivalent_usd.usd, Some(400.0));
    assert_eq!(priced.plan_savings.configured_plan_cost_usd, Some(200.0), "the live price counts once");
    assert_eq!(priced.plan_savings.value_ratio, Some(2.0));
    store.retain_usage(noli_gateway::ledger::retention::RAW_RETENTION_MS + 86_400_000, 100).await.unwrap();
    let retained = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    let interval = retained.totals.interval.as_ref().unwrap();
    assert_eq!(interval.resolution, UsageResolution::Hour);
    assert_eq!(retained.plan_savings.unlisted_accounts, priced.plan_savings.unlisted_accounts,
        "projected history keeps its ID and price");
    assert_eq!(retained.plan_savings.api_equivalent_usd, priced.plan_savings.api_equivalent_usd);
    // Plan cost follows the widened hourly interval; only the live price counts.
    let months = (interval.end_ms - interval.start_ms) as f64 / (30.4375 * 86_400_000.0);
    assert!((retained.plan_savings.configured_plan_cost_usd.unwrap() - 200.0 * months).abs() < 1e-9);
    set_plan_price(&service, PolicyScope::Fleet, "old-plan", None).await;
    let cleared = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    assert_eq!(cleared.plan_savings.unlisted_accounts[0].monthly_plan_usd, None);
    assert_eq!(cleared.plan_savings.value_ratio, None);
}

#[tokio::test]
async fn plan_savings_never_turns_unknown_cost_into_free_usage() {
    let (_dir, service) = plan_savings_service();
    record_plan_value(&service, "known-plan", "native-instance", "plan", 100).await;
    record_plan_value(&service, "unknown-plan", "other-instance", "unknown-plan", 100).await;
    set_plan_price(&service, PolicyScope::Fleet, "plan", Some(10.0)).await;
    set_plan_price(&service, PolicyScope::Fleet, "unknown-plan", Some(10.0)).await;
    service.store().unwrap().write_blocking(|db| {
        db.execute("UPDATE attempts SET cost_kind='unknown',cost_micros=NULL WHERE id='unknown-plan-attempt'", []).unwrap();
        Ok(())
    }).unwrap();
    let unknown = rpc_usage::handle_overview(&service, savings_query(UsageMachines::Fleet)).await.unwrap();
    assert_eq!(unknown.plan_savings.accounts, 2);
    assert_eq!(unknown.plan_savings.configured_plan_cost_usd, Some(20.0));
    assert_eq!(unknown.plan_savings.api_equivalent_usd.quality, UsageQuality::Partial);
    assert_eq!(unknown.plan_savings.api_equivalent_usd.usd, Some(100.0));
    assert_eq!(unknown.plan_savings.value_ratio, Some(5.0), "known value is compared with both configured plan bills");
    let entirely_unknown = rpc_usage::handle_overview(&service, UsageQuery {
        accounts: Some(vec!["unknown-plan".into()]), ..savings_query(UsageMachines::Fleet)
    }).await.unwrap();
    assert_eq!(entirely_unknown.plan_savings.configured_plan_cost_usd, Some(10.0));
    assert_eq!(entirely_unknown.plan_savings.api_equivalent_usd.usd, None);
    assert_eq!(entirely_unknown.plan_savings.value_ratio, None);
    service.store().unwrap().write_blocking(|db| {
        let json: String = db.query_row("SELECT accounting_json FROM attempts WHERE id='known-plan-attempt'", [], |row| row.get(0)).unwrap();
        let mut report: AccountingReport = serde_json::from_str(&json).unwrap();
        report.completeness = noli_gateway::pricing::normalize::UsageCompleteness::Partial;
        db.execute("UPDATE attempts SET accounting_json=?1 WHERE id='known-plan-attempt'", [serde_json::to_string(&report).unwrap()]).unwrap();
        Ok(())
    }).unwrap();
    let partial = rpc_usage::handle_overview(&service, UsageQuery {
        accounts: Some(vec!["plan".into()]), ..savings_query(UsageMachines::Fleet)
    }).await.unwrap();
    assert_eq!(partial.plan_savings.api_equivalent_usd.completeness, UsageCompleteness::Partial);
    assert_eq!(partial.plan_savings.value_ratio, Some(10.0));
    service.store().unwrap().write_blocking(|db| {
        let json: String = db.query_row("SELECT accounting_json FROM attempts WHERE id='known-plan-attempt'", [], |row| row.get(0)).unwrap();
        let mut report: AccountingReport = serde_json::from_str(&json).unwrap();
        report.completeness = noli_gateway::pricing::normalize::UsageCompleteness::Unknown;
        db.execute("UPDATE attempts SET accounting_json=?1 WHERE id='known-plan-attempt'", [serde_json::to_string(&report).unwrap()]).unwrap();
        Ok(())
    }).unwrap();
    let finality_unknown = rpc_usage::handle_overview(&service, UsageQuery {
        accounts: Some(vec!["plan".into()]), ..savings_query(UsageMachines::Fleet)
    }).await.unwrap();
    assert_eq!(finality_unknown.plan_savings.api_equivalent_usd.completeness, UsageCompleteness::Unknown);
    assert_eq!(finality_unknown.plan_savings.value_ratio, Some(10.0));
}

#[tokio::test]
async fn usage_machine_names_follow_gateway_authors_and_survive_identity_changes() {
    let (dir, service) = service();
    seed(&service);
    let settings = Arc::new(crate::native_settings::NativeSettingsStore::open(
        dir.path(), "native-instance".into(),
    ).unwrap());
    let peer = crate::native_sync::NativeSyncState::new("other-instance".into()).unwrap();
    settings.gateway_admit_pair("mesh-transport".into(), peer.identity().unwrap(),
        "usage-group".into(), "workstation-a".into(), None).await.unwrap();
    assert!(settings.status().await.peers.is_empty(), "Gateway pairing must not authorize native settings sync");
    service.replica.set(Arc::new(replica::ReplicaService::new(
        service.store().unwrap().clone(), settings.clone(), service.cancellation(), std::sync::Weak::new(),
    ))).unwrap();
    let rows = rpc_usage::handle_breakdown(&service, query(UsageMachines::Fleet), Dimension::Machine, 10).await.unwrap();
    let named = rows.iter().find(|row| row.key == "other-instance").unwrap();
    assert_eq!(named.label, "workstation-a");
    assert_eq!(named.totals.input.value, Some(30));
    let selected = rpc_usage::handle_overview(&service, query(UsageMachines::Only(vec![named.key.clone()]))).await.unwrap();
    assert_eq!(selected.totals.input.value, Some(30));
    assert_eq!(selected.freshness[0].machine_label, "workstation-a");
    assert!(!selected.freshness[0].online);
    let requests = rpc_usage::handle_requests(&service, query(UsageMachines::Fleet), None, 10).await.unwrap();
    assert_eq!(requests.rows.iter().find(|row| row.totals.input.value == Some(30)).unwrap().machine_label, "workstation-a");

    settings.gateway_reconcile_pairs(&std::collections::BTreeSet::new(), &BTreeMap::new(), settings.gateway_pairing_epoch().await).await.unwrap();
    assert_eq!(rpc_usage::Labels::load(&service).await.unwrap().machine("other-instance"), "workstation-a");
    // A fresh installation/registry no longer has the old grant. Names already
    // observed in the durable ledger still label that identity's historical usage.
    drop(settings);
    drop(service);
    let reopened = GatewayService::open_with_pricing_feed(dir.path(),
        Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))),
        "http://127.0.0.1:0/prices".into()).unwrap();
    reopened.initialize_auth(MachineId::new("new-installation")).unwrap();
    let rows = rpc_usage::handle_breakdown(&reopened, query(UsageMachines::Fleet), Dimension::Machine, 10).await.unwrap();
    assert_eq!(rows.iter().find(|row| row.key == "other-instance").unwrap().label, "workstation-a");
    assert_eq!(rpc_usage::Labels::load(&reopened).await.unwrap().machine("never-named"), "Unknown machine",
        "legacy identities with no saved name cannot be safely relabeled as the current host");
}
