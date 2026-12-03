#![allow(clippy::unwrap_used, clippy::expect_used)]
use noli_gateway::{
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::{AccessGrant, AccessProvider, AuthError, AuthHeader, SecretRef, lifecycle::AccountSettings},
    ids::{AccountId, MachineId},
    ledger::store::GatewayStore,
    policy::AccountRule,
    provider::{AccountCtx, Channel, DiscoveredModel, ProviderError, ProviderFamily},
    quota::{CreditBalance, QuotaObservation, QuotaReader, QuotaSource, QuotaStaleReason, QuotaWindow, native, probe},
    store::StoreError,
};
use serde_json::json;
use std::sync::Arc;
#[allow(dead_code)]
mod support;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct NativeUsage {
    replies: parking_lot::Mutex<std::collections::VecDeque<Result<Value, ProviderError>>>,
    calls: parking_lot::Mutex<Vec<AccountId>>,
    hold: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl NativeUsage {
    fn push(&self, value: Value) { self.replies.lock().push_back(Ok(value)); }
    fn fail(&self, error: ProviderError) { self.replies.lock().push_back(Err(error)); }
    fn count(&self) -> usize { self.calls.lock().len() }
}
#[async_trait::async_trait]
impl probe::NativeQuotaClient for NativeUsage {
    async fn quota(&self, account: &AccountCtx, cancel: &tokio_util::sync::CancellationToken) -> Result<Value, ProviderError> {
        assert_eq!(account.record.channel, Channel::Subscription);
        assert!(matches!(account.record.family, ProviderFamily::Anthropic | ProviderFamily::OpenAi));
        self.calls.lock().push(account.record.id.clone());
        let result = self.replies.lock().pop_front().expect("native read must have a scripted result");
        self.entered.notify_one();
        if self.hold.load(Ordering::SeqCst) {
            tokio::select! { _ = self.release.notified() => {}, _ = cancel.cancelled() => return Err(ProviderError::Cancelled) }
        }
        result
    }
}
fn codex_read(rates: Value) -> Value { json!({"rateLimits":rates,"rateLimitsByLimitId":null}) }
fn native_worker(store: &Arc<GatewayStore>, access: Arc<dyn AccessProvider>, native: Arc<NativeUsage>) -> probe::ProbeWorker {
    probe::ProbeWorker::new(store.clone(), access, Arc::new(ProbeSettings(store.clone())), native).unwrap()
}

fn account(store: &GatewayStore, family: ProviderFamily) -> AccountRecord {
    let id = AccountId::generate();
    let account = AccountRecord {
        secret: SecretRef::for_account(&id),
        id,
        family,
        channel: Channel::Subscription,
        label: "Quota fixture".into(),
        plan: None,
        state: AccountState::Ready,
        origin: MachineId::new("quota-fixture"),
        sync: SecretSyncScope::ThisMachine,
        created_ms: 0,
        updated_ms: 0,
    };
    store.upsert(account.clone()).unwrap();
    account
}
fn credit(balance: Option<f64>) -> CreditBalance {
    CreditBalance {
        label: "Credits".into(),
        balance,
        used: None,
        limit: None,
        unit: "credits".into(),
        unlimited: None,
        enabled: None,
    }
}
fn observation(credits: Vec<CreditBalance>, observed_ms: i64, source: QuotaSource) -> QuotaObservation {
    QuotaObservation {
        windows: Vec::new(),
        credits,
        retry_after_ms: None,
        observed_ms,
        source,
        unified: None,
    }
}

#[test]
fn claude_parsed_model_windows_do_not_spend_unrelated_model_capacity() {
    use noli_gateway::quota::applies_to_model;
    let parsed = native::parse(ProviderFamily::Anthropic, &json!({"rate_limits_available":true,"rate_limits":{
        "five_hour":{"utilization":25,"resets_at":null}, "seven_day":{"utilization":30,"resets_at":null},
        "seven_day_opus":{"utilization":40,"resets_at":null}, "seven_day_sonnet":{"utilization":50,"resets_at":null},
        "model_scoped":[{"display_name":"Fable","utilization":100,"resets_at":null},
            {"display_name":"Claude Sonnet 4.6","utilization":75,"resets_at":null}]
    }}), 1_000).unwrap().observation;
    let applicable = |model| parsed.windows.iter()
        .filter(|window| applies_to_model(ProviderFamily::Anthropic, model, &window.window))
        .map(|window| (window.window.as_str(), window.used_bp)).collect::<Vec<_>>();
    assert_eq!(applicable("claude-opus-5-5"), [("5h",Some(2500)),("7d",Some(3000)),("7d_opus",Some(4000))]);
    assert_eq!(applicable("claude-fable-5-1"), [("5h",Some(2500)),("7d",Some(3000)),("weekly_scoped Fable",Some(10000))]);
    assert!(applicable("claude-sonnet-4-6-20261101").contains(&("weekly_scoped Claude Sonnet 4.6",Some(7500))));
    assert!(!applicable("claude-sonnet-4-5").iter().any(|(name,_)| *name == "weekly_scoped Claude Sonnet 4.6"));
    assert_eq!(parsed.windows.len(), 6, "scope selection must not discard observed metrics");
    let notification = native::parse(ProviderFamily::Anthropic, &json!({"status":"rejected",
        "rateLimitType":"seven_day_overage_included","utilization":1}),1_000).unwrap().observation;
    assert!(applies_to_model(ProviderFamily::Anthropic,"claude-fable-5-1",&notification.windows[0].window));
    assert!(!applies_to_model(ProviderFamily::Anthropic,"claude-opus-5-5",&notification.windows[0].window));
}

#[test]
fn claude_scope_matching_respects_families_versions_and_unknown_labels() {
    use noli_gateway::quota::applies_to_model;
    for (model, window, expected) in [
        ("claude-fable-5-1-latest", "weekly_scoped Fable", true),
        ("claude-fablet-5-1", "weekly_scoped Fable", false),
        ("claude-mythos-5-1", "weekly_scoped Mythos", true),
        ("claude-haiku-5-5", "weekly_scoped Mythos", false),
        ("claude-3-5-sonnet-20241022", "7d_sonnet", true),
        ("claude-3-opus-20240229", "7d_sonnet", false),
        ("claude-sonnet-4-6", "weekly_scoped Sonnet 4.6", true),
        ("claude-sonnet-4-60", "weekly_scoped Sonnet 4.6", false),
        ("claude-sonnet-4-6", "weekly_scoped Sonnet Ultra", true),
        ("claude-opus-5-5", "weekly_scoped Unknown Pool", true),
        ("claude-opus-5-5", "weekly_scoped", true),
        ("claude-opus-5-5", "7d_future", true),
        ("claude-fable-5-1", "overage", true),
        ("claude-fable-5-1", "session", true),
        ("claude-fable-5-1", "weekly_all", true),
    ] {
        assert_eq!(applies_to_model(ProviderFamily::Anthropic, model, window), expected, "{model}: {window}");
    }
    assert!(applies_to_model(ProviderFamily::OpenAi, "gpt-6.1", "7d_oi"), "window names are provider-specific");
}

#[test]
fn codex_scoped_model_windows_preserve_shared_and_unknown_feature_limits() {
    use noli_gateway::quota::applies_to_model;
    let payload = json!({"rateLimits":{"limitId":"codex","primary":{"usedPercent":10}},"rateLimitsByLimitId":{
        "codex":{"limitId":"codex","primary":{"usedPercent":10}},
        "code-review":{"primary":{"usedPercent":15}},
        "opaque-model-pool":{"normalModelSlug":"gpt-5.3-codex","primary":{"usedPercent":100}},
        "spark":{"secondary":{"usedPercent":100}},
        "unknown-pool":{"primary":{"usedPercent":30}}
    }});
    let parsed = native::parse(ProviderFamily::OpenAi,&payload,1_000).unwrap().observation;
    let applicable: Vec<_> = parsed.windows.iter()
        .filter(|window| applies_to_model(ProviderFamily::OpenAi,"gpt-6.1-sol",&window.window))
        .map(|window| window.used_bp).collect();
    assert_eq!(applicable.len(),3);
    assert!(applicable.contains(&Some(1000)) && applicable.contains(&Some(1500)) && applicable.contains(&Some(3000)));
    assert_eq!(parsed.windows.len(),5,"the default bucket is not duplicated");
    for suffix in ["/primary","_secondary","-primary"] {
        assert!(applies_to_model(ProviderFamily::OpenAi,"gpt-5.3-codex-spark-preview",&format!("spark{suffix}")));
        assert!(!applies_to_model(ProviderFamily::OpenAi,"gpt-5.3-codex-sparkle",&format!("spark{suffix}")));
        assert!(!applies_to_model(ProviderFamily::OpenAi,"gpt-5.30-codex",&format!("gpt-5.3{suffix}")));
        assert!(applies_to_model(ProviderFamily::OpenAi,"gpt-5.3-codex-spark",&format!("gpt-5.3-codex{suffix}")));
    }
}

#[test]
fn claude_sparse_model_notification_keeps_model_scope_and_its_own_reset() {
    let parsed = native::parse(ProviderFamily::Anthropic,&json!({"status":"rejected",
        "rateLimitType":"seven_day_overage_included","resetsAt":600,"utilization":1,
        "overageStatus":"rejected","overageResetsAt":900}),1000).unwrap();
    assert_eq!(parsed.observation.source,QuotaSource::Passive);
    assert_eq!(parsed.observation.windows[0].window,"7d_oi");
    assert_eq!(parsed.observation.windows[0].resets_ms,Some(600_000));
    assert_eq!(parsed.observation.unified.unwrap().overage_resets_ms,Some(900_000));
    assert!(parsed.absent_windows.is_empty());
}

#[test]
fn claude_overage_refusal_preserves_healthy_included_allowance() {
    let parsed = native::parse(ProviderFamily::Anthropic,&json!({"status":"allowed",
        "rateLimitType":"five_hour","utilization":0.25,"overageStatus":"rejected",
        "overageDisabledReason":"out_of_credits","overageResetsAt":300}),1000).unwrap().observation;
    assert_eq!(parsed.windows[0].used_bp,Some(2500));
    assert_eq!(parsed.windows.len(),1,"paid refusal does not fabricate exhausted included windows");
    assert!(parsed.credits.is_empty());
    let unified=parsed.unified.unwrap();
    assert_eq!(unified.status.as_deref(),Some("allowed"));
    assert_eq!(unified.overage_status.as_deref(),Some("rejected"));
    assert_eq!(unified.overage_disabled_reason.as_deref(),Some("out_of_credits"));
}

#[test]
fn credit_snapshot_survives_restart_and_passive_quota_does_not_refresh_it() {
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let account = account(&store, ProviderFamily::OpenAi);
        id = account.id;
        let reader = QuotaReader::new(store);
        reader.observe(&id, observation(vec![credit(Some(25.5))], 1_000, QuotaSource::Probe)).unwrap();
        let update = json!({"rateLimits":{"primary":{"usedPercent":3}}});
        reader.observe(&id, native::parse(ProviderFamily::OpenAi,&update,901_001).unwrap().observation).unwrap();
        let current = reader.credits(&id, 901_001).unwrap();
        assert_eq!(current[0].credit.balance, Some(25.5));
        assert_eq!(current[0].observed_ms, 1_000);
        assert!(current[0].stale);
        assert!(!reader.windows(&id, 901_001).unwrap()[0].stale);
    }
    let reader = QuotaReader::new(Arc::new(GatewayStore::open(dir.path()).unwrap()));
    let current = reader.credits(&id, 901_001).unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].credit.balance, Some(25.5));
    assert_eq!(current[0].credit.used, None);
    assert_eq!(current[0].credit.limit, None);
    assert_eq!(current[0].credit.unit, "credits");
    assert_eq!(current[0].observed_ms, 1_000);
    assert!(current[0].stale);
}

#[test]
fn credits_preserve_unknown_zero_and_reported_flags_with_independent_freshness() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    assert!(reader.credits(&account.id, 0).unwrap().is_empty());
    let mut zero = credit(Some(0.0));
    zero.used = Some(0.0);
    zero.limit = Some(0.0);
    zero.enabled = Some(false);
    zero.unlimited = Some(false);
    let mut unknown = credit(None);
    unknown.label = "Unreported balance".into();
    unknown.unlimited = Some(true);
    reader.observe(&account.id, observation(vec![zero.clone(), unknown.clone()], 100, QuotaSource::Probe)).unwrap();
    let current = reader.credits(&account.id, 100).unwrap();
    assert_eq!(current[0].credit, zero);
    assert_eq!(current[1].credit, unknown);
    assert!(!current[0].stale);
    assert!(!reader.credits(&account.id, 900_100).unwrap()[0].stale);
    assert!(reader.credits(&account.id, 900_101).unwrap()[0].stale);
    reader.observe(&account.id, observation(vec![credit(None)], 100_000, QuotaSource::Probe)).unwrap();
    assert!(reader.credits(&account.id, 0).unwrap()[0].stale);
    assert_eq!(reader.credits(&account.id, 100_000).unwrap()[0].credit.balance, None);
}

#[test]
fn newest_credit_snapshot_wins_and_active_empty_cannot_be_resurrected_by_old_data() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    reader.observe(&account.id, observation(vec![credit(Some(10.0))], 200, QuotaSource::Probe)).unwrap();
    for source in [QuotaSource::Passive, QuotaSource::Probe] {
        reader.observe(&account.id, observation(vec![credit(Some(99.0))], 199, source)).unwrap();
    }
    reader.observe(&account.id, observation(vec![credit(Some(99.0))], 200, QuotaSource::Passive)).unwrap();
    assert_eq!(reader.credits(&account.id, 200).unwrap()[0].credit.balance, Some(10.0));
    reader.observe(&account.id, observation(Vec::new(), 300, QuotaSource::Probe)).unwrap();
    assert!(reader.credits(&account.id, 300).unwrap().is_empty());
    reader.observe(&account.id, observation(vec![credit(Some(99.0))], 299, QuotaSource::Probe)).unwrap();
    reader.observe(&account.id, observation(vec![credit(Some(99.0))], 300, QuotaSource::Passive)).unwrap();
    assert!(reader.credits(&account.id, 300).unwrap().is_empty());
    reader.observe(&account.id, observation(vec![credit(Some(0.0))], 301, QuotaSource::Probe)).unwrap();
    assert_eq!(reader.credits(&account.id, 301).unwrap()[0].credit.balance, Some(0.0));
}

#[test]
fn invalid_credit_snapshots_are_rejected_atomically_and_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    reader.observe(&account.id, observation(vec![credit(Some(25.0))], 100, QuotaSource::Probe)).unwrap();
    for bad in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for field in ["balance", "used", "limit"] {
            let mut value = credit(Some(5.0));
            match field {
                "balance" => value.balance = Some(bad),
                "used" => value.used = Some(bad),
                _ => value.limit = Some(bad),
            }
            let mut invalid = observation(vec![value], 200, QuotaSource::Probe);
            invalid.windows.push(QuotaWindow { window: "primary".into(), used_bp: Some(100), resets_ms: None, limit_window_seconds: None });
            assert!(reader.observe(&account.id, invalid).is_err());
        }
    }
    assert!(reader.windows(&account.id, 200).unwrap().is_empty());
    assert_eq!(reader.credits(&account.id, 200).unwrap()[0].credit.balance, Some(25.0));
    assert!(reader.observe(&account.id, observation(vec![credit(Some(0.0))], -1, QuotaSource::Probe)).is_err());
    assert!(reader.observe(&account.id, observation(vec![credit(None); 33], 200, QuotaSource::Probe)).is_err());
    assert!(reader.observe(&account.id, observation(vec![credit(None), credit(None)], 200, QuotaSource::Probe)).is_err());
    for (label, unit) in [("".into(), "credits".into()), ("x".repeat(129), "credits".into()), ("Credits".into(), "x".repeat(65))] {
        let mut value = credit(None);
        value.label = label;
        value.unit = unit;
        assert!(reader.observe(&account.id, observation(vec![value], 200, QuotaSource::Probe)).is_err());
    }
    let escaped = (0..32).map(|index| CreditBalance {
        label: format!("{}{}", "\"".repeat(126), index),
        balance: Some(1.2345678901234567e300),
        used: Some(1.2345678901234567e300),
        limit: Some(1.2345678901234567e300),
        unit: "\"".repeat(64),
        unlimited: None,
        enabled: None,
    }).collect::<Vec<_>>();
    assert!(serde_json::to_string(&escaped).unwrap().len() > 16 * 1024);
    assert!(reader.observe(&account.id, observation(escaped, 200, QuotaSource::Probe)).is_err());
}

#[test]
fn quota_observation_legacy_json_defaults_credits_to_unknown() {
    let value: QuotaObservation = serde_json::from_value(json!({
        "windows": [], "retry_after_ms": null, "observed_ms": 1, "source": "probe"
    })).unwrap();
    assert!(value.credits.is_empty());
}

struct PublicFixtureAccess;
#[async_trait::async_trait]
impl AccessProvider for PublicFixtureAccess {
    async fn access(&self, _: &AccountId) -> Result<AccessGrant, AuthError> {
        Ok(AccessGrant { generation: Default::default(), scopes: Default::default(), header: AuthHeader::Header {
            name: http::HeaderName::from_static("x-quota-fixture"),
            value: zeroize::Zeroizing::new("public".into()),
        },
        expires_ms: None,
        })
    }
    fn invalidate(&self, _: &AccountId) {}
}
struct ProbeSettings(Arc<GatewayStore>);
impl AccountSettings for ProbeSettings {
    fn rule(&self, id: &AccountId) -> Result<AccountRule, StoreError> {
        Ok(self.0.policy()?.policy.accounts.remove(id).unwrap_or_default())
    }
    fn put_rule(&self, _: &AccountId, _: AccountRule) -> Result<(), StoreError> { Ok(()) }
    fn model_count(&self, _: &AccountId) -> Result<u32, StoreError> { Ok(0) }
    fn quota(&self, id: &AccountId, now: i64) -> Result<Vec<noli_gateway::quota::ObservedWindow>, StoreError> {
        QuotaReader::new(self.0.clone()).display_windows(id, now)
    }
    fn put_models(&self, _: &AccountId, _: Vec<DiscoveredModel>) -> Result<(), StoreError> { Ok(()) }
}

#[tokio::test]
async fn subscription_probe_persists_credit_only_response_and_explicit_empty_clears() {
    let native = Arc::new(NativeUsage::default());
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store,ProviderFamily::OpenAi);
    let worker = native_worker(&store,Arc::new(PublicFixtureAccess),native.clone());
    let reader = QuotaReader::new(store);
    native.push(codex_read(json!({"credits":{"hasCredits":true,"unlimited":false,"balance":"25.50"}})));
    worker.probe(&account,100).await.unwrap();
    let credits=reader.credits(&account.id,100).unwrap();
    assert_eq!(credits[0].credit.balance,Some(25.5));
    assert_eq!(credits[0].credit.enabled,Some(true));
    assert_eq!(credits[0].credit.unit,"credits");
    native.push(json!({"unrelated":true}));
    assert!(worker.probe(&account,200).await.is_err());
    assert_eq!(reader.credits(&account.id,200).unwrap()[0].observed_ms,100);
    native.push(codex_read(json!({"credits":null})));
    worker.probe(&account,300).await.unwrap();
    assert!(reader.credits(&account.id,300).unwrap().is_empty());
    assert_eq!(&*native.calls.lock(), &[account.id.clone(),account.id.clone(),account.id]);
}

#[tokio::test]
async fn codex_periodic_probe_and_notifications_use_the_same_native_bucket_keys() {
    let native=Arc::new(NativeUsage::default());
    let dir=tempfile::tempdir().unwrap();
    let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account=account(&store,ProviderFamily::OpenAi);
    let reader=QuotaReader::new(store.clone());
    let initial=native::parse(ProviderFamily::OpenAi,&json!({"rateLimits":{"limitId":"spark",
        "primary":{"usedPercent":100},"secondary":{"usedPercent":100}}}),100).unwrap().observation;
    reader.observe(&account.id,initial).unwrap();
    let payload=json!({"rateLimits":{"primary":{"usedPercent":10},"credits":{"hasCredits":true,"balance":"12.5"}},
        "rateLimitsByLimitId":{"code-review":{"primary":{"usedPercent":5}},
            "spark":{"primary":{"usedPercent":25},"secondary":{"usedPercent":40}}}});
    let worker=native_worker(&store,Arc::new(PublicFixtureAccess),native.clone());
    native.push(payload);
    worker.probe(&account,200).await.unwrap();
    let windows=reader.windows(&account.id,200).unwrap();
    assert_eq!(windows.len(),4);
    for (key,used) in [("spark/primary",2500),("spark/secondary",4000)] {
        let window=windows.iter().find(|window|window.window.window==key).unwrap();
        assert_eq!(window.window.used_bp,Some(used));
        assert_eq!(window.observed_ms,200);
        assert!(!window.stale);
    }
    let signals=noli_gateway::router::signals::QuotaSource::windows(&reader,&account.id,200).unwrap();
    assert_eq!(signals.iter().find(|signal|signal.window=="spark/primary").unwrap().remaining,Some(0.75));
    assert_eq!(reader.credits(&account.id,200).unwrap()[0].credit.balance,Some(12.5));
}

#[test]
fn codex_historical_window_aliases_deduplicate_display_only_by_latest_observation() {
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let account = account(&store, ProviderFamily::OpenAi);
        id = account.id;
        let reader = QuotaReader::new(store);
        for (timestamp, keys, used) in [
            (100, ["spark_primary", "spark_secondary"], 8000),
            (200, ["spark/primary", "spark/secondary"], 3000),
        ] {
            let mut observed = observation(Vec::new(), timestamp, QuotaSource::Probe);
            observed.windows = keys.into_iter().map(|key| QuotaWindow {
                window: key.into(), used_bp: Some(used), resets_ms: Some(2000),
                limit_window_seconds: None,
            }).collect();
            reader.observe(&id, observed).unwrap();
        }
        let raw = reader.windows(&id, 200).unwrap();
        assert_eq!(raw.len(), 4);
        let display = reader.display_windows(&id, 200).unwrap();
        assert_eq!(display.len(), 2);
        for displayed in &display {
            assert_eq!(displayed.window.used_bp, Some(3000));
            assert_eq!(displayed.observed_ms, 200);
            assert_eq!(displayed.window.resets_ms, Some(2000));
            assert!(displayed.window.window.starts_with("spark/"));
        }
        assert!(display.iter().any(|window| window.label() == "spark · primary"));
        assert!(display.iter().any(|window| window.label() == "spark · secondary"));
        let mut latest_legacy = observation(Vec::new(), 300, QuotaSource::Probe);
        latest_legacy.windows.push(QuotaWindow {
            window: "spark_primary".into(), used_bp: None, resets_ms: None,
            limit_window_seconds: None,
        });
        reader.observe(&id, latest_legacy).unwrap();
        let display = reader.display_windows(&id, 300).unwrap();
        let primary = display.iter().find(|window| window.label() == "spark · primary").unwrap();
        assert_eq!(primary.window.window, "spark_primary");
        assert_eq!(primary.window.used_bp, None);
        assert_eq!(primary.window.resets_ms, None);
        assert_eq!(primary.observed_ms, 300);
        let signals = noli_gateway::router::signals::QuotaSource::windows(&reader, &id, 300).unwrap();
        assert_eq!(signals.len(), 4);
        assert_eq!(signals.iter().find(|signal| signal.window == "spark/primary").unwrap().remaining, Some(0.7));
        assert_eq!(signals.iter().find(|signal| signal.window == "spark_primary").unwrap().remaining, None);
        let mut same_time = observation(Vec::new(), 300, QuotaSource::Probe);
        same_time.windows.push(QuotaWindow {
            window: "spark/primary".into(), used_bp: Some(0), resets_ms: None,
            limit_window_seconds: None,
        });
        reader.observe(&id, same_time).unwrap();
        let display = reader.display_windows(&id, 300).unwrap();
        assert_eq!(display.iter().find(|window| window.label() == "spark · primary").unwrap().window.used_bp, Some(0));
        assert_eq!(reader.windows(&id, 300).unwrap().len(), 4);
    }
    let reader = QuotaReader::new(Arc::new(GatewayStore::open(dir.path()).unwrap()));
    assert_eq!(reader.windows(&id, 300).unwrap().len(), 4);
    let display = reader.display_windows(&id, 300).unwrap();
    assert_eq!(display.len(), 2);
    assert_eq!(display.iter().find(|window| window.label() == "spark · primary").unwrap().window.used_bp, Some(0));
    assert!(reader.display_windows(&id, 900_201).unwrap().iter().find(|window| window.label() == "spark · secondary").unwrap().stale);
}

fn window_observation(key: &str, used_bp: Option<u32>, reset: Option<i64>, duration: Option<u64>, at: i64, source: QuotaSource) -> QuotaObservation {
    let mut value = observation(Vec::new(), at, source);
    value.windows.push(QuotaWindow {
        window: key.into(), used_bp, resets_ms: reset, limit_window_seconds: duration,
    });
    value
}

#[test]
fn recent_zero_countdown_secondary_preserves_reports_and_recovers_on_fresh_reset() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    for at in [1_000, 2_000] {
        reader.observe(&account.id, window_observation("secondary", Some(0), Some(at), None, at, QuotaSource::Probe)).unwrap();
        let window = reader.display_windows(&account.id, at).unwrap().remove(0);
        assert_eq!(window.label(), "Secondary");
        assert_eq!(window.window.used_bp, Some(0));
        assert_eq!(window.window.resets_ms, Some(at));
        assert_eq!(window.window.limit_window_seconds, None);
        assert_eq!(window.observed_ms, at);
        assert!(window.stale);
        assert_eq!(window.stale_reason, Some(QuotaStaleReason::ResetElapsed));
        assert_eq!(window.depletion_ms, None);
        assert_eq!(window.burn_rate_percent_per_hour, None);
        let routed = noli_gateway::router::signals::QuotaSource::windows(&reader, &account.id, at).unwrap();
        assert_eq!(routed.len(), 1);
        assert_eq!(routed[0].remaining, Some(1.0));
        assert_eq!(routed[0].resets_ms, Some(at));
        assert!(routed[0].stale, "zero usage cannot override an elapsed reset");
    }
    reader.observe(&account.id, window_observation("secondary", Some(0), Some(10_000), None, 3_000, QuotaSource::Probe)).unwrap();
    let fresh = reader.display_windows(&account.id, 3_000).unwrap().remove(0);
    assert!(!fresh.stale);
    assert_eq!(fresh.stale_reason, None);
    assert_eq!(fresh.depletion_ms, None);
    assert_eq!(fresh.burn_rate_percent_per_hour, None, "old reset samples cannot supply a burn rate");
    assert!(!noli_gateway::router::signals::QuotaSource::windows(&reader, &account.id, 3_000).unwrap()[0].stale);
}

#[test]
fn quota_stale_reasons_respect_exact_boundaries_and_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    for (key, observed, reset) in [
        ("reset", 1_000_000, Some(1_100_000)),
        ("age", 1_000_000, None),
        ("old-reset", 1_000_000, Some(1_100_000)),
        ("future", 1_060_001, Some(900_000)),
        ("future-boundary", 1_060_000, Some(2_000_000)),
    ] {
        reader.observe(&account.id, window_observation(key, Some(10_000), reset, None, observed, QuotaSource::Probe)).unwrap();
    }
    for (key, now, reason) in [
        ("reset", 1_099_999, None),
        ("reset", 1_100_000, Some(QuotaStaleReason::ResetElapsed)),
        ("age", 1_900_000, None),
        ("age", 1_900_001, Some(QuotaStaleReason::ObservationOld)),
        ("old-reset", 1_900_001, Some(QuotaStaleReason::ObservationOld)),
        ("future", 1_000_000, Some(QuotaStaleReason::ObservationFuture)),
        ("future", 1_000_001, Some(QuotaStaleReason::ResetElapsed)),
        ("future-boundary", 1_000_000, None),
    ] {
        let window = reader.display_windows(&account.id, now).unwrap().into_iter().find(|window| window.window.window == key).unwrap();
        assert_eq!(window.stale_reason, reason, "{key} at {now}");
        assert_eq!(window.stale, reason.is_some(), "{key} at {now}");
        let routed = noli_gateway::router::signals::QuotaSource::windows(&reader, &account.id, now).unwrap().into_iter().find(|window| window.window == key).unwrap();
        assert_eq!(routed.stale, reason.is_some(), "{key} at {now}");
        assert_eq!(routed.remaining, Some(0.0));
        if reason.is_some() || window.observed_ms > now {
            assert_eq!(window.depletion_ms, None);
            assert_eq!(window.burn_rate_percent_per_hour, None);
        } else {
            assert_eq!(window.depletion_ms, Some(now));
        }
    }
}

#[test]
fn account_five_hour_and_weekly_depletion_uses_observed_burn_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let account = account(&store, ProviderFamily::Anthropic);
        id = account.id;
        let reader = QuotaReader::new(store);
        // Each Claude reading reports all of the account's windows together.
        let windows = [("5h", 18_000, 18_000_000), ("7d", 604_800, 604_800_000)];
        let reading = |used, observed_ms, source| QuotaObservation {
            windows: windows.iter().map(|(key, duration, reset)| QuotaWindow {
                window: (*key).into(), used_bp: Some(used), resets_ms: Some(*reset), limit_window_seconds: Some(*duration),
            }).collect(),
            credits: Vec::new(), retry_after_ms: None, observed_ms, source, unified: None,
        };
        reader.observe(&id, reading(1000, 1_000, QuotaSource::Probe)).unwrap();
        for (key, _, _) in windows {
            let first = reader.display_windows(&id, 1_000).unwrap().into_iter().find(|window| window.window.window == key).unwrap();
            assert_eq!(first.depletion_ms, None);
            assert_eq!(first.burn_rate_percent_per_hour, None);
        }
        reader.observe(&id, reading(2000, 301_000, QuotaSource::Passive)).unwrap();
    }
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let reader = QuotaReader::new(store.clone());
    let windows = reader.display_windows(&id, 301_000).unwrap();
    assert_eq!(windows.len(), 2);
    for window in windows {
        assert_eq!(window.depletion_ms, Some(2_701_000));
        assert_eq!(window.burn_rate_percent_per_hour, Some(120.0));
        assert!(!window.stale);
    }
    let routed = noli_gateway::router::signals::QuotaSource::windows(&reader, &id, 301_000).unwrap();
    assert_eq!(routed.len(), 2);
    assert!(routed.iter().all(|window| window.remaining == Some(0.8)));
}

/// Rounded native usage snapshots must preserve the full measured segment.
#[test]
fn rounded_probe_plateaus_preserve_segment_burn_and_depletion_after_restart() {
    for family in [ProviderFamily::OpenAi] {
        let dir = tempfile::tempdir().unwrap();
        let id;
        {
            let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
            id = account(&store, family).id;
            let reader = QuotaReader::new(store);
            // Minute-spaced, whole-percent snapshots match the periodic producer.
            for (at, percent) in [(1_000, 10), (61_000, 20), (121_000, 20)] {
                let value = json!({"rateLimitsByLimitId":null,"rateLimits": {
                    "primary": {"usedPercent": percent, "resetsAt": 18_000, "windowDurationMins": 300},
                    "secondary": {"usedPercent": percent, "resetsAt": 604_800, "windowDurationMins": 10080}
                }});
                reader.observe(&id, native::parse(family, &value, at).unwrap().observation).unwrap();
            }
        }
        let reader = QuotaReader::new(Arc::new(GatewayStore::open(dir.path()).unwrap()));
        let windows = reader.display_windows(&id, 121_000).unwrap();
        assert_eq!(windows.len(), 2);
        for window in windows {
            assert_eq!(window.window.used_bp, Some(2000));
            assert_eq!(window.burn_rate_percent_per_hour, Some(300.0), "{family:?}: plateau cannot erase observed consumption");
            assert_eq!(window.depletion_ms, Some(1_081_000), "rate and ETA must use the same 120-second segment");
            // Another unchanged snapshot adds elapsed time, conservatively reducing
            // the rate instead of reusing the last increasing interval unchanged.
            reader.observe(&id, window_observation(&window.window.window, Some(2000), window.window.resets_ms,
                window.window.limit_window_seconds, 181_000, QuotaSource::Passive)).unwrap();
        }
        for window in reader.display_windows(&id, 181_000).unwrap() {
            assert_eq!(window.burn_rate_percent_per_hour, Some(200.0));
            assert_eq!(window.depletion_ms, Some(1_621_000));
        }
    }
}

#[test]
fn codex_native_notifications_preserve_burn_across_probes_and_restart() {
    let dir=tempfile::tempdir().unwrap();
    let id;
    {
        let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
        id=account(&store,ProviderFamily::OpenAi).id;
        let reader=QuotaReader::new(store.clone());
        let payload=codex_read(json!({"primary":{"usedPercent":10,"resetsAt":604800,"windowDurationMins":10080}}));
        reader.observe(&id,native::parse(ProviderFamily::OpenAi,&payload,1000).unwrap().observation).unwrap();
        // A rolling native update omits duration; the same-period read retains it.
        let update=json!({"rateLimits":{"primary":{"usedPercent":20,"resetsAt":604800}}});
        reader.observe(&id,native::parse(ProviderFamily::OpenAi,&update,61421).unwrap().observation).unwrap();
        let passive=reader.display_windows(&id,61421).unwrap().remove(0);
        assert_eq!(passive.window.limit_window_seconds,Some(604800));
        assert_eq!(passive.burn_rate_percent_per_hour,Some(36_000_000.0/60_421.0));
        assert_eq!(passive.depletion_ms,Some(544789));
        let payload=codex_read(json!({"primary":{"usedPercent":20,"resetsAt":604800,"windowDurationMins":10080}}));
        reader.observe(&id,native::parse(ProviderFamily::OpenAi,&payload,121093).unwrap().observation).unwrap();
        let revision=store.revision();
        let current=reader.display_windows(&id,121093).unwrap().remove(0);
        assert_eq!(current.burn_rate_percent_per_hour,Some(36_000_000.0/120_093.0));
        assert_eq!(current.depletion_ms,Some(1081837));
        assert_eq!(store.revision(),revision,"forecast reads must not write");
    }
    let reader=QuotaReader::new(Arc::new(GatewayStore::open(dir.path()).unwrap()));
    let restored=reader.display_windows(&id,121093).unwrap().remove(0);
    assert_eq!(restored.burn_rate_percent_per_hour,Some(36_000_000.0/120_093.0));
    assert_eq!(restored.depletion_ms,Some(1081837));
    let stale=reader.display_windows(&id,1021094).unwrap().remove(0);
    assert_eq!(stale.stale_reason,Some(QuotaStaleReason::ObservationOld));
    assert_eq!(stale.burn_rate_percent_per_hour,None);
    assert_eq!(stale.depletion_ms,None);
}

#[test]
fn plateau_forecasts_cannot_reuse_consumption_across_history_fences() {
    for key in ["reset", "decrease", "missing", "unknown-reset", "duration", "gap", "flat"] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let row = account(&store, ProviderFamily::OpenAi);
        let reader = QuotaReader::new(store);
        let reset = Some(18_000_000);
        let put = |used, reset, duration, at| reader.observe(&row.id,
            window_observation(key, used, reset, duration, at, QuotaSource::Probe)).unwrap();
        put(Some(if key == "flat" { 2000 } else { 1000 }), reset, Some(18_000), 1_000);
        put(Some(2000), reset, Some(18_000), 61_000);
        let fence_used = match key { "decrease" => Some(1000), "missing" => None, _ => Some(2000) };
        let fence_reset = match key { "reset" => Some(36_000_000), "unknown-reset" => None, _ => reset };
        let duration = Some(if key == "duration" { 604_800 } else { 18_000 });
        let fence_at = if key == "gap" { 961_001 } else { 121_000 };
        put(fence_used, fence_reset, duration, fence_at);
        let latest_at = fence_at + 60_000;
        put(fence_used.or(Some(2000)), fence_reset.or(reset), duration, latest_at);
        let window = reader.display_windows(&row.id, latest_at).unwrap().remove(0);
        assert!(!window.stale, "{key}");
        assert_eq!(window.burn_rate_percent_per_hour,
            if matches!(key, "missing" | "unknown-reset") { None } else { Some(0.0) }, "{key}");
        assert_eq!(window.depletion_ms, None, "{key}: old consumption must not cross the fence");
        if key == "missing" {
            put(Some(3000), reset, duration, latest_at + 60_000);
            let recovered = reader.display_windows(&row.id, latest_at + 60_000).unwrap().remove(0);
            assert_eq!(recovered.burn_rate_percent_per_hour, Some(600.0));
            assert_eq!(recovered.depletion_ms, Some(latest_at + 480_000), "only post-unknown consumption establishes a new segment");
        }
    }
}

#[test]
fn plateau_sampling_gaps_and_current_freshness_respect_exact_boundaries() {
    for gap_ms in [899_999, 900_000, 900_001] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let row = account(&store, ProviderFamily::OpenAi);
        let reader = QuotaReader::new(store);
        let latest_at = 61_000 + gap_ms;
        for (at, used) in [(1_000, 1000), (1_000 + gap_ms, 2000), (latest_at, 2000)] {
            reader.observe(&row.id, window_observation("primary", Some(used), Some(18_000_000), Some(18_000), at, QuotaSource::Probe)).unwrap();
        }
        let window = reader.display_windows(&row.id, latest_at).unwrap().remove(0);
        let expected_rate = if gap_ms <= 900_000 { 1000.0 * 36_000.0 / (gap_ms + 60_000) as f64 } else { 0.0 };
        assert_eq!(window.burn_rate_percent_per_hour, Some(expected_rate), "gap {gap_ms}");
        let expected_depletion = (gap_ms <= 900_000).then_some(latest_at + 8 * (gap_ms + 60_000));
        assert_eq!(window.depletion_ms, expected_depletion, "gap {gap_ms}");
        let fresh = reader.display_windows(&row.id, latest_at + 900_000).unwrap().remove(0);
        assert!(!fresh.stale);
        assert_eq!(fresh.burn_rate_percent_per_hour, Some(expected_rate));
        assert_eq!(fresh.depletion_ms, expected_depletion);
        let stale = reader.display_windows(&row.id, latest_at + 900_001).unwrap().remove(0);
        assert_eq!(stale.stale_reason, Some(QuotaStaleReason::ObservationOld));
        assert_eq!(stale.burn_rate_percent_per_hour, None);
        assert_eq!(stale.depletion_ms, None);
    }
}

#[test]
fn plateau_depletion_never_crosses_reset_or_becomes_unobserved_exhaustion() {
    for reset_at in [241_000, 241_001] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let row = account(&store, ProviderFamily::OpenAi);
        let reader = QuotaReader::new(store);
        for (at, used) in [(1_000, 9800), (61_000, 9900), (121_000, 9900)] {
            reader.observe(&row.id, window_observation("primary", Some(used), Some(reset_at), Some(18_000), at, QuotaSource::Probe)).unwrap();
        }
        let window = reader.display_windows(&row.id, 121_000).unwrap().remove(0);
        assert_eq!(window.burn_rate_percent_per_hour, Some(30.0));
        assert_eq!(window.depletion_ms, (reset_at > 241_000).then_some(241_000), "predictions must be strictly before reset");
        let elapsed = reader.display_windows(&row.id, 241_000).unwrap().remove(0);
        assert_eq!(elapsed.window.used_bp, Some(9900));
        assert_eq!(elapsed.depletion_ms, None, "elapsed predictions cannot assert exhaustion");
        assert_eq!(elapsed.burn_rate_percent_per_hour, (reset_at > 241_000).then_some(30.0));
        assert_eq!(elapsed.stale_reason, (reset_at == 241_000).then_some(QuotaStaleReason::ResetElapsed));
    }
}

#[test]
fn depletion_fences_reset_rolling_decrease_flat_missing_and_stale_samples() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::Anthropic);
    let reader = QuotaReader::new(store);
    let reset = 18_000_000;
    let put = |key: &str, used, reset, at| reader.observe(&account.id, window_observation(key, used, reset, Some(18_000), at, QuotaSource::Probe)).unwrap();
    for (key, earlier, latest, earlier_reset, latest_reset) in [
        ("reset", Some(1000), Some(2000), Some(reset), Some(reset + 18_000_000)),
        ("rolling", Some(5000), Some(2000), Some(reset), Some(reset)),
        ("flat", Some(2000), Some(2000), Some(reset), Some(reset)),
        ("missing", None, Some(2000), Some(reset), Some(reset)),
        ("no-reset", Some(1000), Some(2000), None, None),
    ] {
        put(key, earlier, earlier_reset, 1_000);
        put(key, latest, latest_reset, 301_000);
    }
    let windows = reader.display_windows(&account.id, 301_000).unwrap();
    for window in windows {
        assert_eq!(window.depletion_ms, None);
        assert_eq!(window.burn_rate_percent_per_hour, if window.window.window == "flat" { Some(0.0) } else { None });
    }
    // Decreased/reset samples become a new baseline, never summed into old burn.
    put("rolling", Some(3000), Some(reset), 601_000);
    let rolling = reader.display_windows(&account.id, 601_000).unwrap().into_iter().find(|window| window.window.window == "rolling").unwrap();
    assert_eq!(rolling.depletion_ms, Some(2_701_000));
    assert_eq!(rolling.burn_rate_percent_per_hour, Some(120.0));
    put("gap", Some(1000), Some(reset), 1_000);
    put("gap", Some(2000), Some(reset), 901_001);
    let gap = reader.display_windows(&account.id, 901_001).unwrap().into_iter().find(|window| window.window.window == "gap").unwrap();
    assert_eq!(gap.depletion_ms, None);
    assert_eq!(gap.burn_rate_percent_per_hour, None);
    let stale = reader.display_windows(&account.id, 1_801_002).unwrap();
    assert!(stale.iter().all(|window| window.stale && window.depletion_ms.is_none() && window.burn_rate_percent_per_hour.is_none()));
}

#[test]
fn fresh_exhausted_reports_now_but_predictions_never_cross_reset() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    reader.observe(&account.id, window_observation("primary", Some(10_000), Some(18_000_000), Some(18_000), 1_000, QuotaSource::Probe)).unwrap();
    let full = reader.display_windows(&account.id, 2_000).unwrap().remove(0);
    assert_eq!(full.depletion_ms, Some(2_000));
    assert_eq!(full.burn_rate_percent_per_hour, None);
    for at in [900_001, 18_000_000] {
        assert_eq!(reader.display_windows(&account.id, at + 1_000).unwrap()[0].depletion_ms, None);
    }
    for (used, at) in [(1000, 1_000), (1100, 301_000)] {
        reader.observe(&account.id, window_observation("secondary", Some(used), Some(1_000_000), Some(604_800), at, QuotaSource::Probe)).unwrap();
    }
    let weekly = reader.display_windows(&account.id, 301_000).unwrap().into_iter().find(|window| window.window.window == "secondary").unwrap();
    assert_eq!(weekly.depletion_ms, None, "provider resets before projected exhaustion");
    assert_eq!(weekly.burn_rate_percent_per_hour, Some(12.0));
    let routed = noli_gateway::router::signals::QuotaSource::windows(&reader, &account.id, 301_000).unwrap();
    assert_eq!(routed.len(), 2, "exhaustion is an observation, not hidden routing/model identity");
    assert_eq!(routed.iter().find(|window| window.window == "primary").unwrap().remaining, Some(0.0));
}

#[test]
fn history_is_bounded_ordered_and_cascades_with_account_removal() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store.clone());
    for index in 0..200 {
        reader.observe(&account.id, window_observation("primary", Some(index * 10), Some(604_800_000), Some(604_800), 1_000 + i64::from(index) * 1_000, QuotaSource::Probe)).unwrap();
    }
    reader.observe(&account.id, window_observation("primary", Some(9999), Some(604_800_000), Some(604_800), 999, QuotaSource::Probe)).unwrap();
    assert_eq!(reader.windows(&account.id, 200_000).unwrap()[0].window.used_bp, Some(1990));
    let rows = store.write_blocking(|conn| conn.query_row("SELECT count(*) FROM quota_observation_history", [], |row| row.get::<_, i64>(0)).map_err(|_| StoreError::Corrupt("history query failed".into()))).unwrap();
    assert_eq!(rows, 128);
    reader.observe(&account.id, window_observation("primary", Some(2000), Some(604_800_000), Some(604_800), 86_600_001, QuotaSource::Probe)).unwrap();
    let rows = store.write_blocking(|conn| conn.query_row("SELECT count(*) FROM quota_observation_history", [], |row| row.get::<_, i64>(0)).map_err(|_| StoreError::Corrupt("history query failed".into()))).unwrap();
    assert_eq!(rows, 1);
    store.remove(&account.id).unwrap();
    let rows = store.write_blocking(|conn| conn.query_row("SELECT count(*) FROM quota_observation_history", [], |row| row.get::<_, i64>(0)).map_err(|_| StoreError::Corrupt("history query failed".into()))).unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn codex_display_uses_reported_duration_without_changing_routing_keys() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    let payload = json!({"rateLimitsByLimitId":null,"rateLimits": {
        "primary": {"usedPercent": 100, "windowDurationMins": 10080, "resetsAt": 424800},
        "secondary": {"usedPercent": 12, "windowDurationMins": 300, "resetsAt": 10000}
    }});
    reader.observe(&account.id, native::parse(ProviderFamily::OpenAi,&payload,100).unwrap().observation).unwrap();
    let windows = reader.display_windows(&account.id, 100).unwrap();
    assert_eq!(windows.iter().find(|window| window.window.window == "primary").unwrap().label(), "Weekly");
    assert_eq!(windows.iter().find(|window| window.window.window == "secondary").unwrap().label(), "5-hour");
    let routed = noli_gateway::router::signals::QuotaSource::windows(&reader, &account.id, 100).unwrap();
    assert!(routed.iter().any(|window| window.window == "primary" && window.remaining == Some(0.0)));
    for (key, label) in [("primary", "Primary"), ("secondary", "Secondary")] {
        reader.observe(&account.id, window_observation(key, Some(10), None, None, 200, QuotaSource::Probe)).unwrap();
        assert_eq!(reader.display_windows(&account.id, 200).unwrap().into_iter().find(|window| window.window.window == key).unwrap().label(), label);
    }
}

#[test]
fn reported_subscription_plan_updates_live_and_persisted_metadata_without_guessing() {
    for plan in ["max","pro","team","enterprise","ultra"] {
        let parsed=native::parse(ProviderFamily::Anthropic,&json!({"subscription_type":plan,
            "rate_limits_available":true,"rate_limits":{}}),100).unwrap();
        assert_eq!(parsed.plan.as_deref(),Some(plan));
    }
    for value in [json!(null),json!(""),json!("max\nunsafe"),json!(" ")] {
        let parsed=native::parse(ProviderFamily::Anthropic,&json!({"subscription_type":value,
            "rate_limits_available":true,"rate_limits":{}}),100).unwrap();
        assert_eq!(parsed.plan,None);
    }
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let account = account(&store, ProviderFamily::Anthropic);
        id = account.id;
        let reader = QuotaReader::new(store.clone());
        reader.observe_plan(&id, "max", 200).unwrap();
        reader.observe_plan(&id, "pro", 100).unwrap();
        assert_eq!(store.get(&id).unwrap().plan.as_deref(), Some("max"));
        for invalid in ["", "bad\nplan", " "] {
            assert!(reader.observe_plan(&id, invalid, 300).is_err());
        }
    }
    let store = GatewayStore::open(dir.path()).unwrap();
    assert_eq!(store.get(&id).unwrap().plan.as_deref(), Some("max"));
}

const CLAUDE_5H_RESET: i64 = 18_000_000;
const CLAUDE_7D_RESET: i64 = 600_000_000;
fn claude_reading(windows: &[(&str, Option<u32>, Option<i64>)], observed_ms: i64, source: QuotaSource) -> QuotaObservation {
    QuotaObservation {
        windows: windows.iter().map(|(window, used_bp, resets_ms)| QuotaWindow {
            window: (*window).into(), used_bp: *used_bp, resets_ms: *resets_ms, limit_window_seconds: None,
        }).collect(),
        credits: Vec::new(),
        retry_after_ms: None,
        observed_ms,
        source,
        unified: None,
    }
}
fn claude_header(five_hour: Option<u32>, weekly: u32, observed_ms: i64) -> QuotaObservation {
    let mut windows = vec![("7d", Some(weekly), Some(CLAUDE_7D_RESET))];
    windows.extend(five_hour.map(|used| ("5h", Some(used), Some(CLAUDE_5H_RESET))));
    claude_reading(&windows, observed_ms, QuotaSource::Passive)
}
fn current(reader: &QuotaReader, id: &AccountId, now_ms: i64) -> Vec<(String, Option<u32>)> {
    reader.windows(id, now_ms).unwrap().into_iter().map(|window| (window.window.window, window.window.used_bp)).collect()
}
fn labels(reader: &QuotaReader, id: &AccountId, now_ms: i64) -> Vec<String> {
    reader.display_windows(id, now_ms).unwrap().iter().map(|window| window.label()).collect()
}
fn background_polling(store: &GatewayStore, on: bool) {
    let mut policy = store.policy().unwrap();
    policy.policy.background_usage_polling = on;
    store.set_policy(policy.revision, policy.policy).unwrap();
}

/// Native rate-limit notifications contain one window, not a full header snapshot.
#[test]
fn claude_sparse_native_notifications_preserve_unrelated_windows_until_explicit_absence() {
    let dir=tempfile::tempdir().unwrap();
    let id;
    {
        let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
        let account=account(&store,ProviderFamily::Anthropic); id=account.id.clone();
        background_polling(&store,true);
        let reader=QuotaReader::new(store.clone());
        let worker=native_worker(&store,Arc::new(PublicFixtureAccess),Arc::new(NativeUsage::default()));
        let initial=json!({"rate_limits_available":true,"rate_limits":{
            "five_hour":{"utilization":18,"resets_at":"1970-01-01T05:00:00Z"},
            "seven_day":{"utilization":40,"resets_at":"1970-01-07T22:40:00Z"}}});
        worker.observe(&account,native::parse(ProviderFamily::Anthropic,&initial,2000).unwrap()).unwrap();
        // The SDK reports utilization only past a warning threshold, and only on change.
        let update=json!({"status":"allowed_warning","rateLimitType":"seven_day","utilization":0.41,"surpassedThreshold":0.4,"resetsAt":600000});
        reader.observe(&id,native::parse(ProviderFamily::Anthropic,&update,3000).unwrap().observation).unwrap();
        assert_eq!(current(&reader,&id,3000),[("5h".into(),Some(1800)),("7d".into(),Some(4100))]);
        assert_eq!(labels(&reader,&id,3000),["5-hour","Weekly"]);
        let absent=json!({"rate_limits_available":true,"rate_limits":{"five_hour":null}});
        worker.observe(&account,native::parse(ProviderFamily::Anthropic,&absent,3500).unwrap()).unwrap();
        assert_eq!(current(&reader,&id,3500),[("7d".into(),Some(4100))]);
        reader.observe(&id,claude_header(Some(1900),4050,2500)).unwrap();
        assert_eq!(current(&reader,&id,3500),[("7d".into(),Some(4100))],"delayed reports cannot resurrect absence");
    }
    let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
    let reader=QuotaReader::new(store);
    assert_eq!(current(&reader,&id,3500),[("7d".into(),Some(4100))]);
    reader.observe(&id,claude_header(Some(300),4100,4000)).unwrap();
    assert_eq!(current(&reader,&id,4000),[("5h".into(),Some(300)),("7d".into(),Some(4100))]);
}

/// SDK getUsage model_scoped is filtered/additive; only [] proves complete absence.
#[test]
fn claude_native_model_windows_are_additive_except_authoritative_empty_sets() {
    let dir=tempfile::tempdir().unwrap();
    let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account=account(&store,ProviderFamily::Anthropic);
    background_polling(&store,true);
    let reader=QuotaReader::new(store.clone());
    let worker=native_worker(&store,Arc::new(PublicFixtureAccess),Arc::new(NativeUsage::default()));
    let first=json!({"rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":0,"resets_at":null},
        "model_scoped":[{"display_name":"Fable","utilization":12,"resets_at":null}]}});
    worker.observe(&account,native::parse(ProviderFamily::Anthropic,&first,1000).unwrap()).unwrap();
    let omitted=json!({"rate_limits_available":true,"rate_limits":{"seven_day":{"utilization":40,"resets_at":null}}});
    worker.observe(&account,native::parse(ProviderFamily::Anthropic,&omitted,2000).unwrap()).unwrap();
    background_polling(&store,false);
    assert_eq!(current(&reader,&account.id,2000),[("5h".into(),Some(0)),("7d".into(),Some(4000)),("weekly_scoped Fable".into(),Some(1200))]);
    background_polling(&store,true);
    let filtered=json!({"rate_limits_available":true,"rate_limits":{"model_scoped":[{"display_name":"Sonnet","utilization":13,"resets_at":null}]}});
    worker.observe(&account,native::parse(ProviderFamily::Anthropic,&filtered,3000).unwrap()).unwrap();
    assert_eq!(reader.windows(&account.id,3000).unwrap().len(),4,"a filtered nonempty set cannot withdraw hidden buckets");
    for (index,row) in [json!({"display_name":"Fable"}),
        json!({"display_name":"Fable","utilization":0}),
        json!({"display_name":"Fable","resets_at":null}),
        json!({"display_name":"Fable","utilization":"0","resets_at":null}),
        json!({"display_name":"Fable","utilization":-1,"resets_at":null}),
        json!({"display_name":"Fable","utilization":0,"resets_at":"invalid"})].into_iter().enumerate() {
        let at=3100+index as i64*10;
        let malformed=json!({"rate_limits_available":true,"rate_limits":{"model_scoped":[row]}});
        worker.observe(&account,native::parse(ProviderFamily::Anthropic,&malformed,at).unwrap()).unwrap();
        assert_eq!(current(&reader,&account.id,at),[("5h".into(),Some(0)),("7d".into(),Some(4000)),
            ("weekly_scoped Fable".into(),Some(1200)),("weekly_scoped Sonnet".into(),Some(1300))],
            "malformed scoped rows neither replace valid usage nor attest complete absence");
    }
    let empty=json!({"rate_limits_available":true,"rate_limits":{"model_scoped":[]}});
    let clear=native::parse(ProviderFamily::Anthropic,&empty,4000).unwrap();
    assert!(clear.model_windows_complete);
    worker.observe(&account,clear).unwrap();
    assert_eq!(current(&reader,&account.id,4000),[("5h".into(),Some(0)),("7d".into(),Some(4000))]);
    drop(worker); drop(reader); drop(store);
    let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
    let reader=QuotaReader::new(store.clone());
    // An old model label never seen on this machine is fenced too.
    reader.observe(&account.id,claude_reading(&[("weekly_scoped Previously Unseen",Some(10000),None)],3500,QuotaSource::Passive)).unwrap();
    assert_eq!(reader.windows(&account.id,4000).unwrap().len(),2,"complete absence survives restart and unknown-label replay");
    reader.observe(&account.id,claude_reading(&[("weekly_scoped Fable",Some(500),None)],5000,QuotaSource::Passive)).unwrap();
    assert_eq!(reader.windows(&account.id,5000).unwrap().len(),3,"genuinely newer model evidence restores only itself");
    let worker=native_worker(&store,Arc::new(PublicFixtureAccess),Arc::new(NativeUsage::default()));
    worker.observe(&account,native::parse(ProviderFamily::Anthropic,&empty,4500).unwrap()).unwrap();
    assert!(reader.windows(&account.id,5000).unwrap().iter().any(|row|row.window.window=="weekly_scoped Fable"),"an older clear preserves newer accepted evidence");
}

#[test]
fn claude_model_quota_survives_unrelated_headers_and_merges_with_its_named_reading() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let id = account(&store, ProviderFamily::Anthropic).id;
    let reader = QuotaReader::new(store.clone());
    reader.observe(&id, claude_reading(&[("7d_oi", Some(10_500), Some(CLAUDE_7D_RESET))], 1_000, QuotaSource::Passive)).unwrap();
    reader.observe(&id, claude_header(Some(600), 3_600, 2_000)).unwrap();
    let model = reader.display_windows(&id, 2_000).unwrap().into_iter().find(|w| w.window.window == "7d_oi").unwrap();
    assert_eq!((model.window.used_bp, model.observed_ms, model.stale), (Some(10_500), 1_000, false));
    let routing = noli_gateway::router::signals::QuotaSource::windows(&reader, &id, 2_000).unwrap();
    assert_eq!(routing.into_iter().map(|window| window.window).collect::<Vec<_>>(), ["5h", "7d", "7d_oi"], "routing retains model evidence and filters it for the selected model");
    let revision = store.revision();
    let stale = reader.display_windows(&id, 901_001).unwrap().into_iter().find(|w| w.window.window == "7d_oi").unwrap();
    assert_eq!(stale.stale_reason, Some(QuotaStaleReason::ObservationOld));
    assert_eq!(store.revision(), revision, "aging and display reads do not write");
    reader.observe(&id, claude_reading(&[("weekly_scoped Fable", Some(6_600), Some(CLAUDE_7D_RESET))], 3_000, QuotaSource::Probe)).unwrap();
    reader.observe(&id, claude_header(Some(700), 3_700, 4_000)).unwrap();
    let display = reader.display_windows(&id, 4_000).unwrap();
    let models: Vec<_> = display.iter().filter(|w| w.window.window == "7d_oi" || w.window.window.starts_with("weekly_scoped ")).collect();
    assert_eq!(models.len(), 1, "one meter for the header and server-labeled alias");
    assert_eq!((models[0].window.window.as_str(), models[0].window.used_bp, models[0].observed_ms), ("weekly_scoped Fable", Some(6_600), 3_000));
    let routing = reader.windows(&id, 4_000).unwrap();
    let model = routing.iter().find(|window| window.window.window == "weekly_scoped Fable").unwrap();
    assert_eq!((model.window.used_bp, model.observed_ms), (Some(6_600), 3_000));
    assert!(!routing.iter().any(|window| window.window.window == "7d_oi"), "an older alias cannot veto fresh reset evidence");
    drop(reader);
    drop(store);
    let reader = QuotaReader::new(Arc::new(GatewayStore::open(dir.path()).unwrap()));
    let model = reader.display_windows(&id, 4_000).unwrap().into_iter().find(|w| w.window.window == "weekly_scoped Fable").unwrap();
    assert_eq!((model.window.used_bp, model.observed_ms), (Some(6_600), 3_000));
}

#[test]
fn claude_above_cap_usage_roundtrips_without_negative_routing_headroom() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let id = account(&store, ProviderFamily::Anthropic).id;
    let reader = QuotaReader::new(store.clone());
    for (value, at) in [("0.99", 1_000), ("1.02", 301_000)] {
        let value: f64=value.parse().unwrap();
        let notification=json!({"status":"allowed","rateLimitType":"seven_day_overage_included",
            "utilization":value,"resetsAt":600000});
        reader.observe(&id,native::parse(ProviderFamily::Anthropic,&notification,at).unwrap().observation).unwrap();
    }
    let display = reader.display_windows(&id, 301_000).unwrap().remove(0);
    assert_eq!(display.window.used_bp, Some(10_200));
    assert_eq!(display.depletion_ms, Some(301_000));
    assert_eq!(display.burn_rate_percent_per_hour, Some(36.0));
    assert_eq!(noli_gateway::router::signals::QuotaSource::windows(&reader, &id, 301_000).unwrap()[0].remaining, Some(0.0));
    assert_eq!(reader.unified(&id, 301_000).unwrap().unwrap().state.status.as_deref(), Some("allowed"));
    let polled=native::parse(ProviderFamily::Anthropic,&json!({"rate_limits_available":true,"rate_limits":{
        "model_scoped":[{"display_name":"Fable","utilization":103,"resets_at":"1970-01-07T22:40:00Z"}]
    }}),302000).unwrap().observation;
    reader.observe(&id, polled).unwrap();
    assert_eq!(reader.display_windows(&id, 302_000).unwrap()[0].window.used_bp, Some(10_300));
    drop(reader);
    drop(store);
    let reader = QuotaReader::new(Arc::new(GatewayStore::open(dir.path()).unwrap()));
    assert_eq!(reader.display_windows(&id, 302_000).unwrap()[0].window.used_bp, Some(10_300));
}


#[test]
fn weekly_depletion_projects_days_from_continuous_observed_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::Anthropic);
    let reader = QuotaReader::new(store);
    for index in 0..=12 {
        reader.observe(&account.id, window_observation("7d", Some(1000 + index * 5), Some(604_800_000), Some(604_800), 1_000 + i64::from(index) * 300_000, QuotaSource::Probe)).unwrap();
    }
    let weekly = reader.display_windows(&account.id, 3_601_000).unwrap().remove(0);
    assert!((weekly.burn_rate_percent_per_hour.unwrap() - 0.6).abs() < 1e-10);
    assert_eq!(weekly.depletion_ms, Some(540_001_000), "recent measured delta can forecast several days without extrapolating past reset");
}

#[test]
fn passive_same_period_keeps_reported_duration_and_forecast_never_claims_unobserved_exhaustion() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    reader.observe(&account.id, window_observation("primary", Some(9800), Some(10_000_000), Some(604_800), 1_000, QuotaSource::Probe)).unwrap();
    reader.observe(&account.id, window_observation("primary", Some(9900), Some(10_000_000), None, 2_000, QuotaSource::Passive)).unwrap();
    let observed = reader.display_windows(&account.id, 2_000).unwrap().remove(0);
    assert_eq!(observed.label(), "Weekly");
    assert_eq!(observed.window.limit_window_seconds, Some(604_800));
    assert_eq!(observed.depletion_ms, Some(3_000));
    assert_eq!(reader.display_windows(&account.id, 3_000).unwrap()[0].depletion_ms, None, "elapsed prediction must not become an unobserved full-quota claim");
    reader.observe(&account.id, window_observation("primary", Some(100), Some(20_000_000), None, 4_000, QuotaSource::Passive)).unwrap();
    let reset = reader.display_windows(&account.id, 4_000).unwrap().remove(0);
    assert_eq!(reset.label(), "Primary");
    assert_eq!(reset.depletion_ms, None);
    assert_eq!(reset.burn_rate_percent_per_hour, None);
    reader.observe(&account.id, window_observation("primary", Some(10_000), Some(20_000_000), None, 100_000, QuotaSource::Probe)).unwrap();
    let future = reader.display_windows(&account.id, 50_000).unwrap().remove(0);
    assert_eq!(future.depletion_ms, None, "future observation is not measured current exhaustion");
    assert_eq!(future.burn_rate_percent_per_hour, None);
    let legacy: QuotaWindow = serde_json::from_value(json!({"window": "primary", "used_bp": 100, "resets_ms": null})).unwrap();
    assert_eq!(legacy.limit_window_seconds, None);
}

#[test]
fn forecast_requires_elapsed_measured_time_and_same_reported_period() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    let reset = Some(18_000_000);
    for (used, duration, source) in [(1000, Some(18000), QuotaSource::Passive), (2000, Some(18000), QuotaSource::Probe)] {
        reader.observe(&account.id, window_observation("primary", Some(used), reset, duration, 1000, source)).unwrap();
    }
    let same_time = reader.display_windows(&account.id, 1000).unwrap().remove(0);
    assert_eq!(same_time.window.used_bp, Some(2000), "probe wins same-time source tie");
    assert_eq!(same_time.depletion_ms, None);
    assert_eq!(same_time.burn_rate_percent_per_hour, None);
    reader.observe(&account.id, window_observation("primary", Some(3000), reset, Some(604800), 301000, QuotaSource::Probe)).unwrap();
    let duration_change = reader.display_windows(&account.id, 301000).unwrap().remove(0);
    assert_eq!(duration_change.depletion_ms, None);
    assert_eq!(duration_change.burn_rate_percent_per_hour, None);
    reader.observe(&account.id, window_observation("primary", Some(4000), Some(36_000_000), Some(604800), 601000, QuotaSource::Probe)).unwrap();
    let reset_change = reader.display_windows(&account.id, 601000).unwrap().remove(0);
    assert_eq!(reset_change.depletion_ms, None);
    assert_eq!(reset_change.burn_rate_percent_per_hour, None);
    reader.observe(&account.id, window_observation("primary", Some(5000), Some(36_000_000), Some(604800), 901000, QuotaSource::Probe)).unwrap();
    assert_eq!(reader.display_windows(&account.id, 901000).unwrap()[0].depletion_ms, Some(2_401_000));
    reader.observe(&account.id, window_observation("secondary", Some(10000), None, None, 901000, QuotaSource::Probe)).unwrap();
    let full = reader.display_windows(&account.id, 901000).unwrap().into_iter().find(|window| window.window.window == "secondary").unwrap();
    assert_eq!(full.depletion_ms, Some(901000), "reported exhaustion needs no guessed reset");
    assert_eq!(full.burn_rate_percent_per_hour, None);
}

#[test]
fn quota_duration_sqlite_boundary_roundtrips_signed_max_and_rejects_unsigned_overflow() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let account = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    for invalid in [0, i64::MAX as u64 + 1, u64::MAX] {
        assert!(reader.observe(&account.id, window_observation("primary", Some(1000), Some(18_000_000), Some(invalid), 1000, QuotaSource::Probe)).is_err());
    }
    assert!(reader.windows(&account.id, 1000).unwrap().is_empty());
    reader.observe(&account.id, window_observation("primary", Some(1000), Some(18_000_000), Some(i64::MAX as u64), 1000, QuotaSource::Probe)).unwrap();
    reader.observe(&account.id, window_observation("primary", Some(2000), Some(18_000_000), None, 301000, QuotaSource::Passive)).unwrap();
    let observed = reader.display_windows(&account.id, 301000).unwrap().remove(0);
    assert_eq!(observed.window.limit_window_seconds, Some(i64::MAX as u64));
    assert_eq!(observed.burn_rate_percent_per_hour, Some(120.0));
    assert_eq!(observed.depletion_ms, Some(2_701_000));
}

struct CountingProbeAccess {
    calls: std::sync::atomic::AtomicUsize,
    hold: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl CountingProbeAccess {
    fn new() -> Self {
        Self {
            calls: 0.into(), hold: false.into(),
            entered: tokio::sync::Notify::new(), release: tokio::sync::Notify::new(),
        }
    }
}
#[async_trait::async_trait]
impl AccessProvider for CountingProbeAccess {
    async fn access(&self, id: &AccountId) -> Result<AccessGrant, AuthError> {
        use std::sync::atomic::Ordering;
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        if self.hold.load(Ordering::SeqCst) { self.release.notified().await; }
        PublicFixtureAccess.access(id).await
    }
    fn invalidate(&self, _: &AccountId) {}
}

#[tokio::test]
async fn fleet_and_machine_disabled_quota_loopback_smoke_reenables_without_erasing_cache() {
    use noli_gateway::replica::DesiredValue;
    use std::sync::atomic::Ordering;
    let upstream = Arc::new(NativeUsage::default());
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let access = Arc::new(CountingProbeAccess::new());
    let worker = native_worker(&store,access.clone(),upstream.clone());
    let reader = QuotaReader::new(store.clone());
    let families = [ProviderFamily::Anthropic, ProviderFamily::OpenAi];
    let accounts = families.into_iter().map(|family| account(&store, family)).collect::<Vec<_>>();
    for row in &accounts {
        reader.observe(&row.id, observation(vec![credit(Some(25.0))], 10, QuotaSource::Probe)).unwrap();
        support::account_settings::edit(&store, "fleet", &row.id, DesiredValue::Set(json!(false)));
        worker.probe(row, 100).await.unwrap();
    }
    assert_eq!(access.calls.load(Ordering::SeqCst), 0);
    assert!(upstream.count() == 0);
    let row = &accounts[1];
    assert_eq!(reader.credits(&row.id, 100).unwrap()[0].credit.balance, Some(25.0));
    support::account_settings::edit(&store, "machine:worker", &row.id, DesiredValue::Set(json!(true)));
    upstream.push(codex_read(json!({"credits":{"balance":"12"}})));
    worker.probe(row, 200).await.unwrap();
    assert_eq!(upstream.count(), 1, "machine override restores native usage reads");
    assert_eq!(reader.credits(&row.id, 200).unwrap()[0].credit.balance, Some(12.0));
    support::account_settings::edit(&store, "machine:worker", &row.id, DesiredValue::Inherit);
    worker.probe(row, 300).await.unwrap();
    assert_eq!(access.calls.load(Ordering::SeqCst), 1);
    assert_eq!(upstream.count(), 1);
    support::account_settings::edit(&store, "fleet", &row.id, DesiredValue::Set(json!(true)));
    support::account_settings::edit(&store, "machine:worker", &row.id, DesiredValue::Set(json!(false)));
    worker.probe(row, 400).await.unwrap();
    assert_eq!(upstream.count(), 1, "local disable wins over fleet enable");
    support::account_settings::edit(&store, "machine:worker", &row.id, DesiredValue::Inherit);
    upstream.push(codex_read(json!({"credits":{"balance":"8"}})));
    worker.probe(row, 500).await.unwrap();
    assert_eq!(upstream.count(), 2);
    assert_eq!(reader.credits(&row.id, 500).unwrap()[0].credit.balance, Some(8.0));
    assert_eq!(store.list().len(), 2);
}

#[tokio::test]
async fn disable_during_credential_access_prevents_native_quota_read() {
    use noli_gateway::replica::DesiredValue;
    use std::sync::atomic::Ordering;
    let upstream = Arc::new(NativeUsage::default());
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let row = account(&store, ProviderFamily::OpenAi);
    let access = Arc::new(CountingProbeAccess::new());
    access.hold.store(true, Ordering::SeqCst);
    let worker = Arc::new(native_worker(&store,access.clone(),upstream.clone()));
    let owner = worker.clone(); let pending = row.clone();
    let running = tokio::spawn(async move { owner.probe(&pending, 100).await });
    tokio::time::timeout(support::WAIT, access.entered.notified()).await.unwrap();
    support::account_settings::edit(&store, "fleet", &row.id, DesiredValue::Set(json!(false)));
    access.release.notify_one();
    running.await.unwrap().unwrap();
    assert!(upstream.count() == 0);
    assert!(QuotaReader::new(store).windows(&row.id, 100).unwrap().is_empty());
}

#[tokio::test]
async fn disable_during_native_read_cancels_publication_and_preserves_cache() {
    use noli_gateway::replica::DesiredValue;
    let native=Arc::new(NativeUsage::default());
    let dir=tempfile::tempdir().unwrap();
    let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
    let row=account(&store,ProviderFamily::OpenAi);
    let worker=Arc::new(native_worker(&store,Arc::new(PublicFixtureAccess),native.clone()));
    let reader=QuotaReader::new(store.clone());
    reader.observe(&row.id,observation(vec![credit(Some(9.0))],10,QuotaSource::Probe)).unwrap();
    native.push(codex_read(json!({"planType":"pro","primary":{"usedPercent":50}})));
    native.hold.store(true,Ordering::SeqCst);
    let owner=worker.clone(); let pending=row.clone();
    let running=tokio::spawn(async move { owner.probe(&pending,100).await });
    tokio::time::timeout(support::WAIT,native.entered.notified()).await.unwrap();
    support::account_settings::edit(&store,"fleet",&row.id,DesiredValue::Set(json!(false)));
    tokio::time::timeout(support::WAIT,running).await.unwrap().unwrap().unwrap();
    assert_eq!(native.count(),1);
    assert!(reader.windows(&row.id,100).unwrap().is_empty());
    assert_eq!(reader.credits(&row.id,100).unwrap()[0].credit.balance,Some(9.0));
    assert!(store.get(&row.id).unwrap().plan.is_none());
    support::account_settings::edit(&store,"fleet",&row.id,DesiredValue::Set(json!(true)));
    native.hold.store(false,Ordering::SeqCst);
    native.push(codex_read(json!({"primary":{"usedPercent":20}})));
    worker.probe(&row,200).await.unwrap();
    assert_eq!(native.count(),2);
    assert_eq!(reader.windows(&row.id,200).unwrap()[0].window.used_bp,Some(2000));
}

#[test]
fn disabled_probe_observation_cannot_change_quota_or_plan() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let row = account(&store, ProviderFamily::OpenAi);
    let worker = native_worker(&store,Arc::new(PublicFixtureAccess),Arc::new(NativeUsage::default()));
    support::account_settings::edit(&store, "fleet", &row.id, noli_gateway::replica::DesiredValue::Set(json!(false)));
    worker.observe(&row, probe::ProbeSnapshot {
        observation: observation(vec![credit(Some(50.0))], 100, QuotaSource::Probe),
        plan: Some("max".into()),
        absent_windows: Vec::new(),
        model_windows_complete: false,
        recovery: None,
    }).unwrap();
    assert!(QuotaReader::new(store.clone()).credits(&row.id, 100).unwrap().is_empty());
    assert!(store.get(&row.id).unwrap().plan.is_none());
}

/// Header-only Claude quota: an overage status is unified rate-limit state,
/// never an "Extra usage" window or a credit row.
#[test]
fn claude_overage_status_alone_is_rate_limit_state_not_an_extra_usage_window() {
    let dir=tempfile::tempdir().unwrap();
    let store=Arc::new(GatewayStore::open(dir.path()).unwrap());
    let row=account(&store,ProviderFamily::Anthropic);
    let reader=QuotaReader::new(store.clone());
    let passive=native::parse(ProviderFamily::Anthropic,&json!({"status":"allowed",
        "rateLimitType":"five_hour","utilization":0,"overageStatus":"allowed"}),300).unwrap().observation;
    assert!(passive.windows.iter().all(|window|window.window!="overage"));
    reader.observe(&row.id,passive).unwrap();
    assert!(reader.display_windows(&row.id,300).unwrap().iter().all(|window|window.label()!="Extra usage"));
    let unified=reader.unified(&row.id,300).unwrap().unwrap();
    assert_eq!(unified.state.overage_status.as_deref(),Some("allowed"));
    assert!(!unified.stale);
    assert!(reader.credits(&row.id,300).unwrap().is_empty());
}

#[tokio::test]
async fn explicit_codex_null_window_reconciles_cache_and_fences_delayed_observations_after_restart() {
    let upstream = Arc::new(NativeUsage::default());
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let row = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store.clone());
    reader.observe(&row.id, window_observation("secondary", Some(0), Some(100), None, 100, QuotaSource::Passive)).unwrap();
    let worker = native_worker(&store,Arc::new(PublicFixtureAccess),upstream.clone());
    let primary = json!({"usedPercent": 8, "resetsAt": 2_000_000, "windowDurationMins": 10080});
    // Omission is not explicit absence and must retain the last observation.
    upstream.push(json!({"rateLimitsByLimitId":null,"rateLimits": {"primary": primary}}));
    worker.probe(&row, 200).await.unwrap();
    assert!(reader.windows(&row.id, 200).unwrap().iter().any(|window| window.window.window == "secondary"));
    upstream.fail(ProviderError::Transport("synthetic native read failure".into()));
    assert!(worker.probe(&row, 250).await.is_err());
    assert!(reader.windows(&row.id, 250).unwrap().iter().any(|window| window.window.window == "secondary"));
    upstream.push(json!({"rateLimitsByLimitId":null,"rateLimits": {"primary": primary, "secondary": null}}));
    worker.probe(&row, 300).await.unwrap();
    assert_eq!(reader.display_windows(&row.id, 300).unwrap().len(), 1);
    // An older absence must not delete a newer, genuinely reported window.
    reader.observe(&row.id, window_observation("secondary", Some(500), Some(10_000), Some(18000), 400, QuotaSource::Passive)).unwrap();
    upstream.push(json!({"rateLimitsByLimitId":null,"rateLimits": {"primary": primary, "secondary": null}}));
    worker.probe(&row, 350).await.unwrap();
    assert_eq!(reader.windows(&row.id, 400).unwrap().iter().find(|window| window.window.window == "secondary").unwrap().window.used_bp, Some(500));
    // A later absence survives process restart and rejects delayed passive replay.
    upstream.push(json!({"rateLimitsByLimitId":null,"rateLimits": {"primary": primary, "secondary": null}}));
    worker.probe(&row, 500).await.unwrap();
    drop(worker); drop(reader); drop(store);
    let reader = QuotaReader::new(Arc::new(GatewayStore::open(dir.path()).unwrap()));
    reader.observe(&row.id, window_observation("secondary", Some(500), Some(10_000), Some(18000), 450, QuotaSource::Passive)).unwrap();
    assert_eq!(reader.windows(&row.id, 500).unwrap().len(), 1);
    reader.observe(&row.id, window_observation("secondary", Some(600), Some(10_000), Some(18000), 600, QuotaSource::Passive)).unwrap();
    let revived = reader.display_windows(&row.id, 600).unwrap().into_iter().find(|window| window.window.window == "secondary").unwrap();
    assert_eq!(revived.window.used_bp, Some(600));
    assert_eq!(revived.burn_rate_percent_per_hour, None, "absence fences old forecast history");
}

#[test]
fn claude_forecast_tolerates_subsecond_reset_jitter_but_not_new_periods() {
    for (family, jitter, expected) in [
        (ProviderFamily::Anthropic, 421, Some(120.0)),
        (ProviderFamily::Anthropic, -330, Some(120.0)),
        (ProviderFamily::Anthropic, 1000, Some(120.0)),
        (ProviderFamily::Anthropic, 1001, None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let row = account(&store, family);
        let reader = QuotaReader::new(store);
        reader.observe(&row.id, window_observation("7d", Some(1000), Some(18_000_000), Some(604800), 1000, QuotaSource::Probe)).unwrap();
        reader.observe(&row.id, window_observation("7d", Some(2000), Some(18_000_000 + jitter), Some(604800), 301000, QuotaSource::Probe)).unwrap();
        let window = reader.display_windows(&row.id, 301000).unwrap().remove(0);
        assert_eq!(window.burn_rate_percent_per_hour, expected, "{family:?}, jitter {jitter}");
        assert_eq!(window.depletion_ms, expected.map(|_| 2_701_000));
    }
}

#[test]
fn codex_forecast_reset_tolerance_is_bounded_and_never_chained() {
    for (jitter, expected) in [(-1001, None), (-1000, Some(120.0)), (1000, Some(120.0)), (1001, None)] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let row = account(&store, ProviderFamily::OpenAi);
        let reader = QuotaReader::new(store);
        reader.observe(&row.id, window_observation("primary", Some(1000), Some(18_000_000), Some(18_000), 1000, QuotaSource::Probe)).unwrap();
        reader.observe(&row.id, window_observation("primary", Some(2000), Some(18_000_000 + jitter), Some(18_000), 301000, QuotaSource::Passive)).unwrap();
        let window = reader.display_windows(&row.id, 301000).unwrap().remove(0);
        assert_eq!(window.burn_rate_percent_per_hour, expected, "jitter {jitter}");
        assert_eq!(window.depletion_ms, expected.map(|_| 2_701_000));
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let row = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store);
    for (at, used, reset) in [(1000, 1000, 18_000_000), (61_000, 3000, 18_000_900), (121_000, 4000, 18_001_800)] {
        reader.observe(&row.id, window_observation("primary", Some(used), Some(reset), Some(18_000), at, QuotaSource::Probe)).unwrap();
    }
    let window = reader.display_windows(&row.id, 121_000).unwrap().remove(0);
    assert_eq!(window.burn_rate_percent_per_hour, Some(600.0), "compare with the current reset, not adjacent samples");
    assert_eq!(window.depletion_ms, Some(481_000));
}

#[tokio::test]
async fn codex_explicit_null_scoped_windows_withdraw_native_buckets() {
    let upstream = Arc::new(NativeUsage::default());
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let row = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store.clone());
    for key in ["code-review/primary","code-review/secondary","spark/secondary"] {
        reader.observe(&row.id,window_observation(key,Some(500),Some(10_000),Some(18000),100,QuotaSource::Passive)).unwrap();
    }
    let worker=native_worker(&store,Arc::new(PublicFixtureAccess),upstream.clone());
    upstream.push(json!({"rateLimits":{},"rateLimitsByLimitId":{
        "code-review":{"primary":null,"secondary":null},"spark":{"secondary":null}
    }}));
    worker.probe(&row, 200).await.unwrap();
    assert!(reader.windows(&row.id, 200).unwrap().is_empty());
}

// PERFORMANCE.md §5/§11 (no write, no scan): an observation that only
// refreshes the timestamp updates memory, not SQLite. Changed values write at
// once; an unchanged row is re-persisted at most once a minute.
#[test]
fn unchanged_quota_observations_do_not_write() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let record = account(&store, ProviderFamily::OpenAi);
    let reader = QuotaReader::new(store.clone());
    let history = |store: &GatewayStore| store.read_blocking(|conn| conn.query_row("SELECT count(*) FROM quota_observation_history", [], |row| row.get::<_, i64>(0)).map_err(|error| StoreError::Database(error.to_string()))).unwrap();
    let persisted = |store: &GatewayStore| store.read_blocking(|conn| conn.query_row("SELECT observed_ms FROM quota_observations", [], |row| row.get::<_, i64>(0)).map_err(|error| StoreError::Database(error.to_string()))).unwrap();
    let mut passive = window_observation("primary", Some(2500), Some(10_000_000), Some(18_000), 1_000, QuotaSource::Passive);
    passive.credits = vec![credit(Some(5.0))];
    reader.observe(&record.id, passive.clone()).unwrap();
    let (revision, accounts, samples) = (store.revision(), store.account_revision(), history(&store));
    for at in [2_000, 30_000, 60_999] {
        passive.observed_ms = at;
        reader.observe(&record.id, passive.clone()).unwrap();
        assert_eq!((store.revision(), store.account_revision(), history(&store)), (revision, accounts, samples), "observation at {at} wrote");
        assert_eq!(reader.windows(&record.id, at).unwrap()[0].observed_ms, at, "routing sees the newest timestamp");
        assert_eq!(reader.credits(&record.id, at).unwrap()[0].observed_ms, at);
    }
    assert_eq!(persisted(&store), 1_000);
    // An older duplicate neither writes nor moves the timestamp backwards.
    passive.observed_ms = 1_500;
    reader.observe(&record.id, passive.clone()).unwrap();
    assert_eq!(store.revision(), revision);
    assert_eq!(reader.windows(&record.id, 61_000).unwrap()[0].observed_ms, 60_999);
    // A passive report that omits the duration fills it from the stored row.
    passive.windows[0].limit_window_seconds = None;
    passive.observed_ms = 61_000 - 1;
    reader.observe(&record.id, passive.clone()).unwrap();
    assert_eq!(store.revision(), revision);
    // The durability boundary persists one timestamp refresh and one sample.
    passive.observed_ms = 61_000;
    reader.observe(&record.id, passive.clone()).unwrap();
    assert!(store.revision() > revision);
    assert_eq!((persisted(&store), history(&store)), (61_000, samples + 1));
    // A changed value always writes.
    let revision = store.revision();
    passive.windows[0].used_bp = Some(2600);
    passive.observed_ms = 62_000;
    reader.observe(&record.id, passive.clone()).unwrap();
    assert!(store.revision() > revision);
    assert_eq!(reader.windows(&record.id, 62_000).unwrap()[0].window.used_bp, Some(2600));
    // After a restart the committed rows are served again.
    drop(reader);
    drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let windows = QuotaReader::new(store).windows(&record.id, 62_000).unwrap();
    assert_eq!((windows[0].window.used_bp, windows[0].observed_ms), (Some(2600), 62_000));
}


#[test]
fn official_usage_shapes_preserve_unknowns_resets_credits_and_plans() {
    // Released SDKControlGetUsageResponse: the session totals are not allowance.
    let claude = native::parse(ProviderFamily::Anthropic, &json!({
        "session":{"total_cost_usd":99}, "subscription_type":"enterprise",
        "rate_limits_available":true,"rate_limits":{
            "five_hour":{"utilization":null,"resets_at":"2026-11-18T12:34:56Z"},
            "seven_day":{"utilization":0,"resets_at":null},
            "seven_day_opus":null,
            "model_scoped":[{"display_name":"Fable","utilization":102.5,"resets_at":null}],
            "extra_usage":{"is_enabled":false,"monthly_limit":2500,"used_credits":25,"utilization":1,"currency":"USD"}
        }
    }),1000).unwrap();
    assert_eq!(claude.plan.as_deref(),Some("enterprise"));
    assert!(!claude.model_windows_complete,"filtered nonempty SDK model arrays are additive");
    let windows=&claude.observation.windows;
    assert_eq!(windows[0].used_bp,None);
    assert_eq!(windows[0].resets_ms,Some(1_795_005_296_000));
    assert_eq!(windows[0].limit_window_seconds,None,"a named window is not a reported duration");
    assert_eq!((windows[1].used_bp,windows[1].resets_ms),(Some(0),None));
    assert_eq!((windows[2].window.as_str(),windows[2].used_bp,windows[2].resets_ms),("weekly_scoped Fable",Some(10250),None));
    assert_eq!(claude.absent_windows,["7d_opus"]);
    let extra=&claude.observation.credits[0];
    assert_eq!((extra.balance,extra.used,extra.limit),(None,Some(25.0),Some(2500.0)));
    assert_eq!((extra.enabled,extra.unlimited),(Some(false),None));
    assert_eq!(extra.unit,"USD");
    assert_eq!(claude.recovery,None);

    let codex=native::parse(ProviderFamily::OpenAi,&json!({"ordinaryUsageAllowed":true,
        "accountId":"synthetic-account","rateLimitsByLimitId":null,"rateLimits":{
            "planType":"business","primary":{"usedPercent":42.5,"windowDurationMins":300,"resetsAt":2000},
            "secondary":{"usedPercent":null,"windowDurationMins":null,"resetsAt":null},
            "credits":{"hasCredits":true,"unlimited":false,"balance":"12.50"},
            "individualLimit":{"limit":"100","used":"25","remainingPercent":75,"resetsAt":3000}
        }}),1000).unwrap();
    assert_eq!(codex.plan.as_deref(),Some("business"));
    assert_eq!(codex.observation.windows[0],QuotaWindow {window:"primary".into(),used_bp:Some(4250),resets_ms:Some(2000000),limit_window_seconds:Some(18000)});
    assert_eq!(codex.observation.windows[1],QuotaWindow {window:"secondary".into(),used_bp:None,resets_ms:None,limit_window_seconds:None});
    assert_eq!(codex.observation.credits[0].balance,Some(12.5));
    assert_eq!((codex.observation.credits[1].used,codex.observation.credits[1].limit),(Some(25.0),Some(100.0)));
    assert_eq!(codex.observation.windows[2].resets_ms,Some(3000000));
    assert_eq!(codex.recovery,Some(noli_gateway::quota::RecoveryEvidence {allowed:Some(true),limit_reached:Some(false),credits_available:Some(true)}));
}

#[test]
fn native_sparse_updates_never_invent_recovery_or_withdraw_null_metadata() {
    let update=native::parse(ProviderFamily::OpenAi,&json!({"rateLimits":{
        "primary":{"usedPercent":0,"resetsAt":2000},"secondary":null,"credits":null,"planType":null
    }}),1000).unwrap();
    assert_eq!(update.observation.source,QuotaSource::Passive);
    assert!(update.absent_windows.is_empty());
    assert!(update.observation.credits.is_empty());
    assert_eq!((update.plan,update.recovery),(None,None));
    let full=native::parse(ProviderFamily::OpenAi,&codex_read(json!({"secondary":null})),1000).unwrap();
    assert_eq!(full.absent_windows,["secondary"]);
    let missing=native::parse(ProviderFamily::OpenAi,&codex_read(json!({"primary":{"usedPercent":0,"resetsAt":2000}})),1000).unwrap();
    assert_eq!(missing.recovery,None,"zero usage and a future reset do not attest native permission");
    assert!(missing.absent_windows.is_empty());
    for value in [json!({}),json!({"rate_limit":{"primary_window":{"used_percent":0}}}),json!({"credits":{"balance":"12"}})] {
        assert!(native::parse(ProviderFamily::OpenAi,&value,1000).is_none(),"removed HTTP endpoint shapes are not native compatibility aliases");
    }
    // `rate_limits: null` with rate limits available is a usage read that got no answer
    // (throttled or failed): no reading, so the last one stays and ages as stale.
    for value in [json!({"rate_limits_available":false,"rate_limits":null}),json!({"rate_limits_available":true,"rate_limits":null,"subscription_type":"max"}),
        json!({"session":{"total_cost_usd":0}}),json!({"five_hour":{"utilization":0}})] {
        assert!(native::parse(ProviderFamily::Anthropic,&value,1000).is_none());
    }
    assert!(native::parse(ProviderFamily::OpenAi,&codex_read(json!({})), -1).is_none());
}

#[test]
fn native_malformed_numbers_and_metadata_remain_unknown_and_bounded() {
    let snapshot=native::parse(ProviderFamily::OpenAi,&codex_read(json!({
        "planType":"bad\nplan","primary":{"usedPercent":-1,"windowDurationMins":0,"resetsAt":i64::MAX},
        "secondary":{"usedPercent":"0","windowDurationMins":u64::MAX,"resetsAt":-1},
        "credits":{"balance":"NaN"}
    })),1000).unwrap();
    assert_eq!(snapshot.plan,None);
    for window in &snapshot.observation.windows {
        assert_eq!((window.used_bp,window.resets_ms,window.limit_window_seconds),(None,None,None));
    }
    assert_eq!(snapshot.observation.credits[0].balance,None);
    assert_eq!(snapshot.observation.credits[0].unlimited,None);
    let rows:Vec<_>=(0..100).map(|i| json!({"display_name":format!("Bucket {i}"),"utilization":i,"resets_at":null})).collect();
    let bounded=native::parse(ProviderFamily::Anthropic,&json!({"rate_limits_available":true,
        "rate_limits":{"model_scoped":rows}}),1000).unwrap();
    assert_eq!(bounded.observation.windows.len(),64);
    assert!(!bounded.model_windows_complete);
    assert!(serde_json::to_value(&bounded).unwrap().get("model_windows_complete").is_none(),"false evidence does not change retained legacy signed bytes");
}

#[test]
fn codex_explicit_model_associations_preserve_distinct_limits_and_exact_identity() {
    use noli_gateway::quota::applies_to_model;
    let parsed=native::parse(ProviderFamily::OpenAi,&json!({"rateLimits":{},"rateLimitsByLimitId":{
        "pool-a":{"normalModelSlug":"gpt-6.1-sol","primary":{"usedPercent":100}},
        "pool-b":{"normalModelSlug":"gpt-6.1-sol","primary":{"usedPercent":10}},
        "untrusted/limit:pool":{"normalModelSlug":"gpt-6.1-sol/limit:forged","primary":{"usedPercent":20}}
    }}),1000).unwrap().observation;
    assert_eq!(parsed.windows.len(),3);
    assert!(parsed.windows.iter().any(|window|window.window=="model:gpt-6.1-sol/limit:pool-a/primary" && window.used_bp==Some(10000)));
    assert!(parsed.windows.iter().any(|window|window.window=="model:gpt-6.1-sol/limit:pool-b/primary" && window.used_bp==Some(1000)));
    let scoped:Vec<_>=parsed.windows.iter().filter(|window|window.window.starts_with("model:")).collect();
    assert_eq!(scoped.len(),2,"reserved separators cannot forge an explicit model association");
    for window in &scoped {
        assert!(applies_to_model(ProviderFamily::OpenAi,"gpt-6.1-sol",&window.window));
        assert!(!applies_to_model(ProviderFamily::OpenAi,"gpt-6.1-sol-preview",&window.window));
        assert!(!applies_to_model(ProviderFamily::OpenAi,"gpt-6.1-sol-pro",&window.window));
        assert!(!applies_to_model(ProviderFamily::OpenAi,"gpt-6-astra",&window.window));
    }
    for model in ["gpt-6.1-sol","gpt-6-astra"] {
        assert!(applies_to_model(ProviderFamily::OpenAi,model,"model:bad/limit:forged/extra/primary"),"malformed scopes remain conservatively shared");
    }
}

#[test]
fn codex_spend_control_restriction_is_negative_paid_evidence_even_without_credit_metadata() {
    for credits in [json!(null),json!({"hasCredits":true,"unlimited":true,"balance":"100"})] {
        let value=json!({"ordinaryUsageAllowed":true,"rateLimitsByLimitId":null,
            "rateLimits":{"spendControlReached":true,"credits":credits}});
        let snapshot=native::parse(ProviderFamily::OpenAi,&value,1000).unwrap();
        let recovery=snapshot.recovery.unwrap();
        assert_eq!((recovery.allowed,recovery.limit_reached),(Some(true),Some(false)),"ordinary included permission remains independent");
        assert_eq!(recovery.credits_available,Some(false),"paid spend control cannot be bypassed by a credit balance");
        assert!(snapshot.observation.windows.is_empty(),"a status flag does not fabricate utilization or capacity");
    }
}

#[test]
fn claude_native_plan_remains_known_when_usage_scope_is_unavailable() {
    let snapshot=native::parse(ProviderFamily::Anthropic,&json!({"subscription_type":"team",
        "rate_limits_available":false,"rate_limits":null}),1000).unwrap();
    assert_eq!(snapshot.plan.as_deref(),Some("team"));
    assert!(snapshot.observation.windows.is_empty());
    assert!(snapshot.observation.credits.is_empty());
    assert!(snapshot.absent_windows.is_empty());
    assert!(!snapshot.model_windows_complete);
    assert_eq!(snapshot.recovery,None);
}

#[test]
fn native_attempt_quota_accumulation_is_bounded_and_empty_updates_do_not_refresh_evidence() {
    let progress = noli_gateway::provider::AttemptProgress::default();
    let empty = native::parse(ProviderFamily::OpenAi, &json!({"rateLimits":{}}), 1000).unwrap().observation;
    progress.set_quota(empty.clone());
    assert!(progress.take_quota().is_none(), "unavailable metadata alone is not quota evidence");
    for index in 0..80 {
        let value = json!({"rateLimits":{"limitId":format!("pool-{index}"),"primary":{"usedPercent":20}}});
        progress.set_quota(native::parse(ProviderFamily::OpenAi, &value, index).unwrap().observation);
    }
    progress.set_quota(native::parse(ProviderFamily::OpenAi,
        &json!({"rateLimits":{"limitId":"pool-0","primary":{"usedPercent":100}}}), 100).unwrap().observation);
    progress.set_quota(empty);
    let observation = progress.take_quota().unwrap();
    assert_eq!(observation.windows.len(), 64);
    assert_eq!(observation.observed_ms, 100, "empty updates must not refresh retained evidence");
    assert_eq!(observation.windows.iter().find(|window| window.window == "pool-0/primary").unwrap().used_bp, Some(10_000),
        "same-key updates remain accepted even at the observation bound");
    assert!(progress.take_quota().is_none(), "completed attempts cannot lend their evidence to another attempt");
}
