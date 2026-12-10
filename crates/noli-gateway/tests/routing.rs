#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[allow(dead_code)]
mod support;
use noli_gateway::{
    caller::{CallerIdentity, CallerKind, TokenScope},
    canonical::{CapabilityNeeds, ErrorClass, QuotaScope},
    ids::{AccountId, MachineId},
    ledger::store::GatewayStore,
    policy::{
        AccountRule, RoutingPolicy, ScheduleMode,
        project_router::{RouteModel, RouterConfig},
    },
    provider::{Channel, ModelCapabilities, ProviderFamily},
    quota::QuotaObservation,
    router::{
        cooldown::{Cooldown, RoutingState, SqliteRoutingState},
        signals::{PriceSource, QuotaSignal, QuotaSource, UnifiedSignal},
        *,
    },
    store::StoreError,
};
use parking_lot::Mutex;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
};
#[derive(Default)]
struct Signals {
    windows: Mutex<BTreeMap<AccountId, Vec<QuotaSignal>>>,
    unified: Mutex<BTreeMap<AccountId, UnifiedSignal>>,
    prices: Mutex<BTreeMap<String, f64>>,
    observe_barrier: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}
impl QuotaSource for Signals {
    fn windows(&self, account: &AccountId, _: i64) -> Result<Vec<QuotaSignal>, StoreError> {
        Ok(self
            .windows
            .lock()
            .get(account)
            .cloned()
            .unwrap_or_default())
    }
    fn unified(&self, account: &AccountId, _: i64) -> Option<UnifiedSignal> {
        self.unified.lock().get(account).copied()
    }
    fn observe(&self, _: &AccountId, _: QuotaObservation) -> Result<(), StoreError> {
        let barrier = self.observe_barrier.lock().take();
        if let Some((entered, release)) = barrier {
            entered.send(()).unwrap();
            release.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        }
        Ok(())
    }
}
impl PriceSource for Signals {
    fn price(&self, _: ProviderFamily, model: &str, _: i64) -> Result<Option<f64>, StoreError> {
        Ok(self.prices.lock().get(model).copied())
    }
}
#[derive(Default)]
struct Memory(Mutex<BTreeMap<(AccountId, String, noli_gateway::router::cooldown::CooldownScope), Cooldown>>);
impl RoutingState for Memory {
    fn load(&self, loaded_ms: i64) -> Result<Vec<Cooldown>, StoreError> {
        Ok(self.0.lock().values().cloned().map(|entry| Cooldown { observed_ms: loaded_ms, ..entry }).collect())
    }
    fn save(&self, cooldown: &Cooldown) -> Result<(), StoreError> {
        let mut committed = cooldown.clone();
        if let Some(quota) = committed.quota.as_mut() { quota.pending_write = 0; }
        self.0.lock().insert(
            (cooldown.account.clone(), cooldown.model.clone(), cooldown.binding.scope()),
            committed,
        );
        Ok(())
    }
    fn save_ordered(&self, cooldown: &Cooldown, access: Option<Arc<dyn noli_gateway::auth::AccessProvider>>) -> noli_gateway::router::cooldown::PendingSave {
        let current = match cooldown.binding {
            noli_gateway::router::cooldown::CooldownBinding::Credential(generation) => access.as_ref()
                .is_some_and(|access| access.current_generation(&cooldown.account) == Some(generation)),
            _ => true,
        };
        let result = if current { self.save(cooldown).map(|_| Some(cooldown.clone())) } else { Ok(None) };
        Box::new(move || result)
    }
    fn clear(&self, account: &AccountId, model: &str, scope: noli_gateway::router::cooldown::CooldownScope) -> Result<(), StoreError> {
        self.0.lock().remove(&(account.clone(), model.into(), scope));
        Ok(())
    }
}
struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}
struct Simulation {
    router: PolicyRouter,
    signals: Arc<Signals>,
    clock: Arc<TestClock>,
    caller: CallerIdentity,
    needs: CapabilityNeeds,
}
fn model(id: &str, channel: Channel) -> RouteModel {
    RouteModel {
        selector: "model".into(),
        upstream_model: "upstream".into(),
        account: AccountId::new(id),
        family: ProviderFamily::OpenAi,
        channel,
        capabilities: ModelCapabilities {
            context_window: Some(128_000),
            tools: true,
            ..Default::default()
        },
        prefix_pinned: false,
        max_concurrent: None,
    }
}
impl Simulation {
    fn new(mode: ScheduleMode, models: Vec<RouteModel>) -> Self {
        Self::with(mode, models, Arc::new(Memory::default()))
    }
    fn with(mode: ScheduleMode, models: Vec<RouteModel>, durable: Arc<dyn RoutingState>) -> Self {
        let signals = Arc::new(Signals::default());
        let clock = Arc::new(TestClock(AtomicI64::new(1_000)));
        let router = PolicyRouter::new(
            RouterConfig::compile(
                RoutingPolicy {
                    schedule: mode,
                    keep_conversations_together: false,
                    ..Default::default()
                },
                models,
            ),
            signals.clone(),
            signals.clone(),
            durable,
            clock.clone(),
            17,
        )
        .unwrap();
        Self {
            router,
            signals,
            clock,
            caller: CallerIdentity {
                machine: MachineId::new("machine"),
                kind: CallerKind::ManagedSession {
                    thread_id: "thread".into(),
                    binding_id: "binding".into(),
                    native_session_id: "session".into(),
                },
                scope: TokenScope {
                    models: None,
                    budget_usd_micros: None,
                    expires_ms: i64::MAX,
                },
            },
            needs: CapabilityNeeds::default(),
        }
    }
    fn request(&self) -> RouteRequest<'_> {
        RouteRequest {
            caller: &self.caller,
            model: "model",
            needs: &self.needs,
            affinity: None,
            required_account: None,
            tried: &[],
            round: 0,
            now_ms: self.clock.now_ms(),
        }
    }
    fn pick(&self) -> RouteCandidate {
        self.router.plan(&self.request()).unwrap().remove(0)
    }
    fn configure(&self, edit: impl FnOnce(&mut RoutingPolicy, &mut Vec<RouteModel>)) {
        let config = self.router.config();
        let mut policy = (*config.policy).clone();
        let mut models = config.models.values().flatten().cloned().collect();
        edit(&mut policy, &mut models);
        self.router
            .replace_config(RouterConfig::compile(policy, models));
    }
    fn window(&self, id: &str, remaining: f64, at: i64, reset: i64) {
        self.signals.windows.lock().insert(
            AccountId::new(id),
            vec![QuotaSignal {
                window: "window".into(),
                remaining: Some(remaining),
                resets_ms: Some(reset),
                observed_ms: at,
                stale: false,
            }],
        );
    }
    fn observe(
        &self,
        candidate: &RouteCandidate,
        result: AttemptResult,
        affinity: Option<AffinityKey>,
        ttft_ms: Option<u64>,
    ) {
        self.router.observe(
            candidate,
            &AttemptObservation {
                result,
                affinity,
                ttft_ms,
                latency_ms: None,
                quota: None,
                now_ms: self.clock.now_ms(),
            },
        );
    }
    fn counts(&self, n: usize) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for _ in 0..n {
            *counts.entry(self.pick().account.to_string()).or_default() += 1;
        }
        counts
    }
}
fn api_pair() -> Vec<RouteModel> {
    vec![model("a", Channel::ApiKey { workspace_id: None }), model("b", Channel::ApiKey { workspace_id: None })]
}

#[test]
fn required_chain_account_precedes_round_limit_and_keeps_all_admission_fences() {
    let sim = Simulation::new(ScheduleMode::TakeTurns, api_pair());
    sim.configure(|policy, _| { policy.patience.accounts_per_round = Some(1); });
    let a = sim.pick();
    assert_eq!(a.account.as_str(), "a");
    let account = AccountId::new("a");
    let mut request = sim.request();
    request.required_account = Some(&account);
    assert_eq!(sim.router.plan(&request).unwrap()[0].account, account);
    sim.configure(|policy, _| {
        policy.accounts.insert(account.clone(), AccountRule { max_concurrent: Some(1), ..Default::default() });
    });
    let permit = sim.router.admit(&a).unwrap();
    assert!(matches!(sim.router.plan(&request), Err(RouteError::PoolExhausted { .. })), "busy chain may not switch to b");
    drop(permit);
    assert_eq!(sim.router.plan(&request).unwrap()[0].account, account);
    sim.observe(&a, AttemptResult::Failed { class: ErrorClass::RateLimited, retry_after_ms: Some(10_000) }, None, None);
    assert!(matches!(sim.router.plan(&request), Err(RouteError::PoolExhausted { .. })), "cooling chain may not switch to b");
    sim.clock.0.store(20_000, Ordering::Relaxed);
    request.now_ms = sim.clock.now_ms();
    assert_eq!(sim.router.plan(&request).unwrap()[0].account, account);
    sim.configure(|policy, _| { policy.accounts.get_mut(&account).unwrap().enabled = false; });
    // Config compilation removes disabled entries before planning, so the
    // constrained slice can report missing capability rather than pool pressure.
    // The consumer contract is rejection without selecting the ready alternate.
    assert!(sim.router.plan(&request).is_err(), "disabled chain may not switch to b");
    assert_eq!(sim.pick().account.as_str(), "b", "unconstrained fresh request retains ready alternate");
}
#[test]
fn expiring_soonest_orders_future_subscription_resets_and_failover() {
    let sim = Simulation::new(
        ScheduleMode::default(),
        vec![model("a", Channel::Subscription), model("b", Channel::Subscription), model("c", Channel::ApiKey { workspace_id: None })],
    );
    sim.window("a", 0.9, 1_000, 50_000);
    sim.window("b", 0.2, 1_000, 10_000);
    sim.window("c", 1.0, 1_000, 2_000);
    let plan = sim.router.plan(&sim.request()).unwrap();
    assert_eq!(plan.iter().map(|c| c.account.as_str()).collect::<Vec<_>>(), ["b", "a", "c"]);
    assert_eq!(sim.counts(100), BTreeMap::from([("b".into(), 100)]));
    let tried = [AccountId::new("b")];
    let mut request = sim.request();
    request.tried = &tried;
    assert_eq!(sim.router.plan(&request).unwrap()[0].account.as_str(), "a");
    // The earliest of multiple allowance windows wins.
    sim.signals.windows.lock().get_mut(&AccountId::new("a")).unwrap().push(QuotaSignal {
        window: "short".into(), remaining: Some(0.1), resets_ms: Some(5_000), observed_ms: 1_000, stale: false,
    });
    assert_eq!(sim.pick().account.as_str(), "a");
}

#[test]
fn expiring_soonest_ignores_unknown_stale_and_elapsed_resets() {
    let sim = Simulation::new(ScheduleMode::default(),
        ["a", "b", "c", "d", "e"].into_iter().map(|id| model(id, Channel::Subscription)).collect());
    sim.window("a", 0.0, 1_000, 999);
    sim.window("b", 0.0, 1_000, 1_000);
    sim.window("c", 1.0, 1_000, 2_000);
    sim.signals.windows.lock().get_mut(&AccountId::new("c")).unwrap()[0].stale = true;
    sim.window("e", 0.1, 1_000, 10_000);
    assert_eq!(sim.pick().account.as_str(), "e");
    // Unknown expiry is still eligible and uses Balanced scoring, not a fake reset.
    sim.configure(|policy, _| {
        policy.accounts.insert(AccountId::new("e"), AccountRule { enabled: false, ..Default::default() });
    });
    assert_eq!(sim.counts(100), BTreeMap::from([("a".into(), 25), ("b".into(), 25), ("c".into(), 25), ("d".into(), 25)]));
}

#[test]
fn expiring_soonest_ties_use_balanced_headroom_and_user_weights() {
    let sim = Simulation::new(ScheduleMode::default(),
        vec![model("a", Channel::Subscription), model("b", Channel::Subscription)]);
    sim.window("a", 0.8, 1_000, 10_000);
    sim.window("b", 0.2, 1_000, 10_000);
    assert_eq!(sim.counts(100), BTreeMap::from([("a".into(), 80), ("b".into(), 20)]));
    sim.configure(|policy, _| {
        policy.accounts.insert(AccountId::new("b"), AccountRule { weight: 4, ..Default::default() });
    });
    assert_eq!(sim.counts(100), BTreeMap::from([("a".into(), 50), ("b".into(), 50)]));
}

#[test]
fn expiring_soonest_keeps_affinity_until_account_is_ineligible() {
    let sim = Simulation::new(ScheduleMode::default(),
        vec![model("a", Channel::Subscription), model("b", Channel::Subscription)]);
    sim.configure(|policy, _| policy.keep_conversations_together = true);
    sim.window("a", 0.9, 1_000, 50_000);
    let a = sim.pick();
    let conversation = AffinityKey::for_caller(&sim.caller, "conversation");
    sim.observe(&a, AttemptResult::Succeeded, Some(conversation.clone()), None);
    sim.window("b", 0.2, 1_000, 10_000);
    let mut request = sim.request();
    request.affinity = Some(conversation);
    assert_eq!(sim.router.plan(&request).unwrap()[0].account, a.account);
    assert_eq!(sim.pick().account.as_str(), "b");
    sim.observe(&a, AttemptResult::Failed {
        class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(50_000) },
        retry_after_ms: None,
    }, None, None);
    assert_eq!(sim.router.plan(&request).unwrap()[0].account.as_str(), "b");
}

#[test]
fn expiring_soonest_skips_exhausted_allowances_without_changing_codex_credit_eligibility() {
    let sim = Simulation::new(ScheduleMode::default(),
        vec![model("a", Channel::Subscription), model("b", Channel::Subscription)]);
    sim.configure(|_, models| {
        for model in models { model.family = ProviderFamily::Anthropic; }
    });
    sim.window("a", 0.0, 1_000, 2_000);
    sim.window("b", 0.2, 1_000, 10_000);
    assert_eq!(sim.router.plan(&sim.request()).unwrap().iter().map(|c| c.account.as_str()).collect::<Vec<_>>(), ["b"]);
    sim.configure(|_, models| {
        for model in models { model.family = ProviderFamily::OpenAi; }
    });
    assert_eq!(sim.router.plan(&sim.request()).unwrap().iter().map(|c| c.account.as_str()).collect::<Vec<_>>(), ["b", "a"]);
}

#[test]
fn balanced_tightest_headroom_multiplies_user_weight() {
    let sim = Simulation::new(
        ScheduleMode::Balanced,
        vec![
            model("a", Channel::Subscription),
            model("b", Channel::Subscription),
        ],
    );
    sim.window("a", 0.8, 1_000, 100_000);
    sim.window("b", 0.2, 1_000, 100_000);
    assert_eq!(
        sim.counts(100),
        BTreeMap::from([("a".into(), 80), ("b".into(), 20)])
    );
    sim.signals
        .windows
        .lock()
        .get_mut(&AccountId::new("a"))
        .unwrap()
        .push(QuotaSignal {
            window: "weekly".into(),
            remaining: Some(0.1),
            resets_ms: Some(200_000),
            observed_ms: 1_000,
            stale: false,
        });
    sim.configure(|policy, _| {
        policy.accounts.insert(
            AccountId::new("a"),
            AccountRule {
                weight: 2,
                ..Default::default()
            },
        );
    });
    assert_eq!(
        sim.counts(100),
        BTreeMap::from([("a".into(), 50), ("b".into(), 50)])
    );
}
#[test]
fn take_turns_is_strict_and_failover_plans_do_not_spend_extra_turns() {
    let sim = Simulation::new(ScheduleMode::TakeTurns, api_pair());
    for expected in ["a", "b", "a", "b", "a", "b"] {
        assert_eq!(sim.pick().account.as_str(), expected);
    }
    sim.configure(|policy, _| {
        policy.accounts.insert(
            AccountId::new("a"),
            AccountRule {
                weight: 99,
                ..Default::default()
            },
        );
    });
    assert_eq!(
        sim.counts(100),
        BTreeMap::from([("a".into(), 50), ("b".into(), 50)])
    );
}
#[test]
fn predict_names_the_next_pick_without_spending_a_turn() {
    for mode in [ScheduleMode::TakeTurns, ScheduleMode::default(), ScheduleMode::Fastest] {
        let sim = Simulation::new(mode, api_pair());
        for _ in 0..12 {
            let predicted = sim.router.predict(&sim.request()).unwrap();
            assert_eq!(sim.router.predict(&sim.request()).unwrap(), predicted, "{mode:?}: prediction is repeatable");
            assert_eq!(sim.pick(), predicted, "{mode:?}: the next real plan takes the predicted account");
        }
    }
}
#[test]
fn fill_first_and_your_order_respect_priority_then_weights() {
    for mode in [ScheduleMode::OneAtATime, ScheduleMode::YourOrder] {
        let sim = Simulation::new(mode, api_pair());
        sim.configure(|policy, _| {
            policy.accounts.insert(
                AccountId::new("a"),
                AccountRule {
                    order: 2,
                    ..Default::default()
                },
            );
        });
        assert_eq!(sim.counts(100), BTreeMap::from([("b".into(), 100)]));
        let b = sim.pick();
        sim.observe(
            &b,
            AttemptResult::Failed {
                class: ErrorClass::Transient,
                retry_after_ms: None,
            },
            None,
            None,
        );
        assert_eq!(sim.pick().account.as_str(), "a");
    }
    let sim = Simulation::new(ScheduleMode::YourOrder, api_pair());
    sim.configure(|policy, _| {
        policy.accounts.insert(
            AccountId::new("a"),
            AccountRule {
                weight: 3,
                ..Default::default()
            },
        );
    });
    assert_eq!(
        sim.counts(100),
        BTreeMap::from([("a".into(), 75), ("b".into(), 25)])
    );
}
#[test]
fn subscriptions_first_waits_for_every_plan_to_be_limited() {
    let sim = Simulation::new(
        ScheduleMode::SubscriptionsFirst,
        vec![
            model("a", Channel::ApiKey { workspace_id: None }),
            model("b", Channel::Subscription),
            model("c", Channel::GeminiCli),
        ],
    );
    assert!(!sim.counts(50).contains_key("a"));
    sim.window("b", 0.0, 1_000, 5_000);
    assert_eq!(sim.pick().account.as_str(), "c");
    sim.window("c", 0.0, 1_000, 8_000);
    // Included Codex allowance is not its paid-credit limit. Upstream decides.
    let codex = sim.router.plan(&sim.request()).unwrap().into_iter()
        .find(|candidate| candidate.account.as_str() == "b").unwrap();
    sim.observe(&codex, AttemptResult::Failed {
        class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(5000) },
        retry_after_ms: None,
    }, None, None);
    assert_eq!(sim.pick().account.as_str(), "a");
}
#[test]
fn save_for_later_paces_plans_by_measured_burn_before_api_keys() {
    let sim = Simulation::new(
        ScheduleMode::SaveForLater,
        vec![
            model("a", Channel::Subscription),
            model("b", Channel::ApiKey { workspace_id: None }),
            model("c", Channel::Subscription),
        ],
    );
    sim.window("a", 0.9, 1_000, 101_000);
    sim.window("c", 0.9, 1_000, 101_000);
    assert_ne!(sim.pick().account.as_str(), "b");
    sim.clock.0.store(11_000, Ordering::Relaxed);
    sim.window("a", 0.89, 11_000, 101_000);
    sim.window("c", 0.5, 11_000, 101_000);
    assert_eq!(sim.pick().account.as_str(), "a");
    sim.clock.0.store(21_000, Ordering::Relaxed);
    sim.window("a", 0.5, 21_000, 101_000);
    sim.window("c", 0.49, 21_000, 101_000);
    assert_eq!(sim.pick().account.as_str(), "c");
    // Over pace is not exhausted: plans still beat the API key.
    sim.clock.0.store(31_000, Ordering::Relaxed);
    sim.window("a", 0.1, 31_000, 101_000);
    sim.window("c", 0.1, 31_000, 101_000);
    assert!(!sim.counts(20).contains_key("b"));
    for account in ["a", "c"] { exhaust(&sim, account, Channel::Subscription); }
    assert_eq!(sim.pick().account.as_str(), "b");
}
#[test]
fn lowest_cost_uses_plans_first_then_card_prices() {
    let mut models = vec![
        model("a", Channel::Subscription),
        model("b", Channel::ApiKey { workspace_id: None }),
        model("c", Channel::ApiKey { workspace_id: None }),
    ];
    models[1].upstream_model = "expensive".into();
    models[2].upstream_model = "cheap".into();
    let sim = Simulation::new(ScheduleMode::LowestCost, models);
    sim.signals
        .prices
        .lock()
        .extend([("expensive".into(), 12.0), ("cheap".into(), 2.0)]);
    sim.window("a", 0.9, 1_000, 101_000);
    assert_eq!(sim.pick().account.as_str(), "a");
    let order: Vec<_> = sim.router.plan(&sim.request()).unwrap().into_iter().map(|candidate| candidate.account.to_string()).collect();
    assert_eq!(order, ["a", "c", "b"], "API keys follow by card price as failover");
    sim.clock.0.store(11_000, Ordering::Relaxed);
    sim.window("a", 0.1, 11_000, 101_000);
    assert_eq!(sim.pick().account.as_str(), "a", "over pace still beats a paid key");
    exhaust(&sim, "a", Channel::Subscription);
    assert_eq!(sim.pick().account.as_str(), "c");
    sim.signals.prices.lock().remove("cheap");
    assert_eq!(sim.pick().account.as_str(), "b");
}
/// A usage-limit rejection: the same cooldown signal every mode honors.
fn exhaust(sim: &Simulation, account: &str, channel: Channel) {
    let upstream_model = sim.router.config().models["model"].iter()
        .find(|model| model.account.as_str() == account).unwrap().upstream_model.clone();
    sim.observe(
        &RouteCandidate {
            requested_model: "model".into(),
            account: AccountId::new(account),
            upstream_model,
            channel,
            reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
        },
        AttemptResult::Failed {
            class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(50_000) },
            retry_after_ms: None,
        },
        None,
        None,
    );
}
#[test]
fn every_mode_serves_subscriptions_first_and_api_keys_only_on_exhaustion() {
    let key = || model("a-key", Channel::ApiKey { workspace_id: None });
    for mode in ScheduleMode::ALL {
        let sim = Simulation::new(mode, vec![key(), model("z-sub", Channel::Subscription)]);
        // Give the API key every advantage a mode can rank: first in order,
        // heavier, cheaper and faster.
        sim.configure(|policy, _| {
            policy.accounts.insert(AccountId::new("a-key"), AccountRule { order: 0, weight: 50, ..Default::default() });
            policy.accounts.insert(AccountId::new("z-sub"), AccountRule { order: 9, ..Default::default() });
        });
        sim.signals.prices.lock().insert("upstream".into(), 0.0);
        sim.window("z-sub", 0.5, 1_000, 90_000);
        for candidate in sim.router.plan(&sim.request()).unwrap() {
            let fast = candidate.account.as_str() == "a-key";
            sim.observe(&candidate, AttemptResult::Succeeded, None, Some(if fast { 1 } else { 5_000 }));
        }
        // (a) A ready subscription beats a ready API key; the key stays failover.
        assert_eq!(sim.counts(40), BTreeMap::from([("z-sub".into(), 40)]), "{mode:?}");
        let order: Vec<_> = sim.router.plan(&sim.request()).unwrap().into_iter().map(|candidate| candidate.account.to_string()).collect();
        assert_eq!(order, ["z-sub", "a-key"], "{mode:?}");
        // (b) Every subscription at its limit: the key serves while fallback is on.
        exhaust(&sim, "z-sub", Channel::Subscription);
        assert_eq!(sim.pick().account.as_str(), "a-key", "{mode:?}");
        sim.configure(|policy, _| policy.api_key_fallback = false);
        let withheld = sim.router.plan(&sim.request()).unwrap_err();
        let only = Simulation::new(mode, vec![model("z-sub", Channel::Subscription)]);
        exhaust(&only, "z-sub", Channel::Subscription);
        assert_eq!(withheld, only.router.plan(&only.request()).unwrap_err(), "{mode:?}: same error as a plan-only pool");
        assert!(matches!(withheld, RouteError::PoolExhausted {
            reason: noli_gateway::PoolExhaustionReason::QuotaExhausted, next_available_ms: Some(50_000),
        }), "{mode:?}: {withheld:?}");
        // Off never routes to the key while the plan is ready, not even as failover.
        sim.clock.0.store(60_000, Ordering::Relaxed);
        sim.window("z-sub", 0.5, 60_000, 90_000);
        let order: Vec<_> = sim.router.plan(&sim.request()).unwrap().into_iter().map(|candidate| candidate.account.to_string()).collect();
        assert_eq!(order, ["z-sub"], "{mode:?}");
        // (c) A model offered only by API keys is unaffected by the toggle.
        let keys = Simulation::new(mode, api_pair());
        keys.configure(|policy, _| policy.api_key_fallback = false);
        assert_eq!(keys.router.plan(&keys.request()).unwrap().len(), 2, "{mode:?}");
        // A subscription that cannot serve this request is not a reason to withhold keys.
        let image = Simulation::new(mode, vec![key(), model("z-sub", Channel::Subscription)]);
        image.configure(|policy, models| {
            policy.api_key_fallback = false;
            for model in models { model.capabilities.image_in = model.account.as_str() == "a-key"; }
        });
        let mut needs = CapabilityNeeds::default();
        needs.image_in = true;
        let mut request = image.request();
        request.needs = &needs;
        assert_eq!(image.router.plan(&request).unwrap()[0].account.as_str(), "a-key", "{mode:?}");
    }
}
#[test]
fn conversation_on_an_api_key_returns_to_a_ready_subscription() {
    let sim = Simulation::new(ScheduleMode::Balanced,
        vec![model("a-key", Channel::ApiKey { workspace_id: None }), model("z-sub", Channel::Subscription)]);
    sim.configure(|policy, _| policy.keep_conversations_together = true);
    exhaust(&sim, "z-sub", Channel::Subscription);
    let key = sim.pick();
    assert_eq!(key.account.as_str(), "a-key");
    let conversation = AffinityKey::for_caller(&sim.caller, "conversation");
    sim.observe(&key, AttemptResult::Succeeded, Some(conversation.clone()), None);
    let mut request = sim.request();
    request.affinity = Some(conversation);
    assert_eq!(sim.router.plan(&request).unwrap()[0].reason, ReasonCode::AffinityBound);
    request.now_ms = 60_000;
    let next = sim.router.plan(&request).unwrap();
    assert_eq!(next[0].account.as_str(), "z-sub");
    assert_ne!(next[0].reason, ReasonCode::AffinityBound);
}
#[test]
fn fastest_exploration_is_bounded_and_samples_every_account() {
    let sim = Simulation::new(ScheduleMode::Fastest, api_pair());
    let candidates = sim.router.plan(&sim.request()).unwrap();
    for candidate in &candidates {
        sim.observe(
            candidate,
            AttemptResult::Succeeded,
            None,
            Some(if candidate.account.as_str() == "a" {
                10
            } else {
                1_000
            }),
        );
    }
    let counts = sim.counts(1_000);
    assert_eq!(counts["a"], 950);
    assert_eq!(counts["b"], 50);
    sim.clock.0.store(3_601_000, Ordering::Relaxed);
    let b = candidates
        .iter()
        .find(|candidate| candidate.account.as_str() == "b")
        .unwrap();
    for _ in 0..20 {
        sim.observe(b, AttemptResult::Succeeded, None, Some(1));
    }
    assert!(sim.counts(100)["b"] >= 90);
}
#[test]
fn conversation_affinity_toggle_and_hour_ttl() {
    let sim = Simulation::new(ScheduleMode::TakeTurns, api_pair());
    sim.configure(|policy, _| policy.keep_conversations_together = true);
    let conversation = AffinityKey::for_caller(&sim.caller, "conversation");
    let a = sim.pick();
    sim.observe(
        &a,
        AttemptResult::Succeeded,
        Some(conversation.clone()),
        None,
    );
    let mut request = sim.request();
    request.affinity = Some(conversation.clone());
    let candidate = sim.router.plan(&request).unwrap().remove(0);
    assert_eq!(candidate.account, a.account);
    assert_eq!(candidate.reason, ReasonCode::AffinityBound);
    request.now_ms += 3_600_000;
    assert_ne!(
        sim.router.plan(&request).unwrap()[0].reason,
        ReasonCode::AffinityBound
    );
    sim.configure(|policy, _| policy.keep_conversations_together = false);
    request.now_ms = 1_000;
    assert_ne!(
        sim.router.plan(&request).unwrap()[0].reason,
        ReasonCode::AffinityBound
    );
    let mut other = sim.caller.clone();
    other.machine = MachineId::new("other");
    assert_ne!(
        conversation,
        AffinityKey::for_caller(&other, "conversation")
    );
}
#[test]
fn cooldown_survives_restart_and_reports_max_per_account_min_across_pool() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let durable = Arc::new(SqliteRoutingState(store.clone()));
    let sim = Simulation::with(ScheduleMode::TakeTurns, api_pair(), durable);
    let candidates = sim.router.plan(&sim.request()).unwrap();
    for (index, candidate) in candidates.iter().enumerate() {
        sim.observe(
            candidate,
            AttemptResult::Failed {
                class: ErrorClass::QuotaExhausted {
                    scope: QuotaScope::Credential,
                    resets_ms: Some(10_000 + index as i64 * 10_000),
                },
                retry_after_ms: None,
            },
            None,
            None,
        );
    }
    assert_eq!(
        sim.router.plan(&sim.request()),
        Err(RouteError::PoolExhausted {
            reason: noli_gateway::PoolExhaustionReason::QuotaExhausted,
            next_available_ms: Some(10_000)
        })
    );
    drop(sim);
    drop(store);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let sim = Simulation::with(
        ScheduleMode::Balanced,
        api_pair(),
        Arc::new(SqliteRoutingState(store)),
    );
    assert_eq!(
        sim.router.plan(&sim.request()),
        Err(RouteError::PoolExhausted {
            reason: noli_gateway::PoolExhaustionReason::QuotaExhausted,
            next_available_ms: Some(10_000)
        })
    );
    sim.clock.0.store(10_000, Ordering::Relaxed);
    assert_eq!(sim.pick().account.as_str(), "a");
}
#[test]
fn model_cooldown_does_not_block_sibling_and_retry_floor_is_durable() {
    let mut sibling = model("a", Channel::ApiKey { workspace_id: None });
    sibling.selector = "sibling".into();
    sibling.upstream_model = "other".into();
    let sim = Simulation::new(
        ScheduleMode::Balanced,
        vec![model("a", Channel::ApiKey { workspace_id: None }), sibling],
    );
    let first = sim.pick();
    sim.observe(
        &first,
        AttemptResult::Failed {
            class: ErrorClass::RateLimited,
            retry_after_ms: Some(1),
        },
        None,
        None,
    );
    assert_eq!(
        sim.router.plan(&sim.request()),
        Err(RouteError::PoolExhausted {
            reason: noli_gateway::PoolExhaustionReason::BusyOrCooling,
            next_available_ms: Some(11_000)
        })
    );
    let mut request = sim.request();
    request.model = "sibling";
    assert!(sim.router.plan(&request).is_ok());
}
#[test]
fn concurrency_caps_are_atomic_and_survive_reconfiguration() {
    let sim = Simulation::new(ScheduleMode::Balanced, api_pair());
    sim.configure(|policy, models| {
        policy.accounts.insert(
            AccountId::new("a"),
            AccountRule {
                max_concurrent: Some(2),
                ..Default::default()
            },
        );
        models[0].max_concurrent = Some(1);
    });
    let a = sim.pick();
    let permit = sim.router.admit(&a).unwrap();
    assert!(sim.router.admit(&a).is_err());
    assert_eq!(sim.pick().account.as_str(), "b");
    sim.configure(|policy, _| {
        policy
            .accounts
            .get_mut(&AccountId::new("a"))
            .unwrap()
            .max_concurrent = Some(1);
    });
    assert!(sim.router.admit(&a).is_err());
    drop(permit);
    assert!(sim.router.admit(&a).is_ok());
    sim.configure(|policy, _| {
        policy
            .accounts
            .get_mut(&AccountId::new("a"))
            .unwrap()
            .enabled = false;
    });
    assert!(sim.router.admit(&a).is_err());
    assert_eq!(sim.pick().account.as_str(), "b");
}
#[test]
fn prefix_scope_capability_and_round_limits_never_substitute() {
    let mut pinned = model("a", Channel::ApiKey { workspace_id: None });
    pinned.selector = "work/model".into();
    pinned.prefix_pinned = true;
    let sim = Simulation::new(ScheduleMode::Balanced, vec![pinned]);
    assert_eq!(
        sim.router.plan(&sim.request()),
        Err(RouteError::ModelNotFound)
    );
    let mut request = sim.request();
    request.model = "work/model";
    assert_eq!(
        sim.router.plan(&request).unwrap()[0].reason,
        ReasonCode::PrefixPinned
    );
    request.round = 3;
    assert_eq!(
        sim.router.plan(&request),
        Err(RouteError::PoolExhausted {
            reason: noli_gateway::PoolExhaustionReason::BusyOrCooling,
            next_available_ms: None
        })
    );
    request.round = 0;
    let needs = CapabilityNeeds {
        audio_in: true,
        ..Default::default()
    };
    request.needs = &needs;
    assert!(matches!(
        sim.router.plan(&request),
        Err(RouteError::Capability { .. })
    ));
    let mut caller = sim.caller.clone();
    caller.scope.models = Some(["other".into()].into());
    request.caller = &caller;
    assert_eq!(sim.router.plan(&request), Err(RouteError::ModelNotFound));
}

#[test]
fn request_generation_stays_coherent_but_live_revocation_wins_admission() {
    let sim = Simulation::new(ScheduleMode::TakeTurns, api_pair());
    let request = sim.request();
    let config = sim.router.config();
    let router = Arc::new(
        PolicyRouter::new(
            (*config).clone(),
            sim.signals.clone(),
            sim.signals.clone(),
            Arc::new(Memory::default()),
            sim.clock.clone(),
            0,
        )
        .unwrap(),
    );
    let pinned = router.for_config(config.clone());
    let candidate = pinned.plan(&request).unwrap().remove(0);
    let mut replacement = (*config.policy).clone();
    replacement.accounts.insert(
        candidate.account.clone(),
        AccountRule {
            enabled: false,
            ..Default::default()
        },
    );
    router.replace_config(RouterConfig::compile(replacement, api_pair()));
    assert!(pinned.admit(&candidate).is_err());
    assert_eq!(pinned.plan(&request).unwrap().len(), 2);
    assert_eq!(router.plan(&request).unwrap().len(), 1);
}

#[test]
fn admission_rechecks_quota_and_exact_requested_alias_after_planning() {
    let sim = Simulation::new(ScheduleMode::Balanced, api_pair());
    let a = sim.pick();
    sim.window("a", 0.0, 1_000, 10_000);
    assert!(sim.router.admit(&a).is_err());
    sim.window("a", 0.8, 2_000, 10_000);
    assert!(sim.router.admit(&a).is_ok());
    sim.configure(|_, models| {
        for model in models {
            model.selector = "other".into();
        }
    });
    assert!(sim.router.admit(&a).is_err());
}

#[test]
fn unmeasured_quota_window_never_claims_under_pace() {
    let sim = Simulation::new(
        ScheduleMode::SaveForLater,
        vec![
            model("a", Channel::Subscription),
            model("c", Channel::Subscription),
        ],
    );
    sim.window("a", 0.9, 1_000, 101_000);
    sim.window("c", 0.9, 1_000, 101_000);
    sim.pick();
    sim.clock.0.store(11_000, Ordering::Relaxed);
    sim.window("a", 0.89, 11_000, 101_000);
    sim.window("c", 0.5, 11_000, 101_000);
    assert_eq!(sim.pick().account.as_str(), "a");
    sim.clock.0.store(21_000, Ordering::Relaxed);
    sim.window("c", 0.49, 21_000, 101_000);
    sim.signals.windows.lock().insert(AccountId::new("a"), vec![
        quota("window", Some(0.88), 21_000, 101_000),
        quota("weekly", Some(0.9), 11_000, 1_000_000),
    ]);
    assert_eq!(sim.pick().account.as_str(), "c");
}

#[test]
fn cold_request_preserves_all_overloaded_class_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let sim = Simulation::with(
        ScheduleMode::Balanced,
        api_pair(),
        Arc::new(SqliteRoutingState(store)),
    );
    for candidate in sim.router.plan(&sim.request()).unwrap() {
        sim.observe(
            &candidate,
            AttemptResult::Failed {
                class: ErrorClass::Overloaded,
                retry_after_ms: None,
            },
            None,
            None,
        );
    }
    assert_eq!(
        sim.router.plan(&sim.request()),
        Err(RouteError::AllOverloaded {
            next_available_ms: Some(61_000)
        })
    );
    drop(sim);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let sim = Simulation::with(
        ScheduleMode::Balanced,
        api_pair(),
        Arc::new(SqliteRoutingState(store)),
    );
    assert_eq!(
        sim.router.plan(&sim.request()),
        Err(RouteError::AllOverloaded {
            next_available_ms: Some(61_000)
        })
    );
    sim.window("a", 0.0, 1_000, 100_000);
    assert_eq!(
        sim.router.plan(&sim.request()),
        Err(RouteError::PoolExhausted {
            reason: noli_gateway::PoolExhaustionReason::BusyOrCooling,
            next_available_ms: Some(61_000)
        })
    );
}

#[test]
fn pool_exhaustion_distinguishes_quota_busy_and_mixed_pressure() {
    use noli_gateway::PoolExhaustionReason::{BusyOrCooling, QuotaExhausted};
    let sim = Simulation::new(ScheduleMode::Balanced, api_pair());
    sim.configure(|_, models| {
        for model in models { model.max_concurrent = Some(1); }
    });
    let candidates = sim.router.plan(&sim.request()).unwrap();
    let permits: Vec<_> = candidates.iter().map(|candidate| sim.router.admit(candidate).unwrap()).collect();
    assert!(matches!(sim.router.plan(&sim.request()), Err(RouteError::PoolExhausted { reason: BusyOrCooling, .. })));
    sim.window("a", 0.0, 1_000, 20_000);
    assert!(matches!(sim.router.plan(&sim.request()), Err(RouteError::PoolExhausted { reason: BusyOrCooling, .. })));
    sim.window("b", 0.0, 1_000, 30_000);
    assert!(matches!(sim.router.plan(&sim.request()), Err(RouteError::PoolExhausted { reason: QuotaExhausted, .. })));
    drop(permits);
    assert!(matches!(sim.router.plan(&sim.request()), Err(RouteError::PoolExhausted { reason: QuotaExhausted, .. })));
}

#[test]
fn cloud_session_credit_cannot_bypass_exhausted_claude_subscription() {
    use noli_gateway::quota::{CreditBalance, QuotaReader, QuotaSource as ObservationSource, QuotaWindow};
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
    let id = AccountId::new("claude");
    store.upsert(AccountRecord { id:id.clone(), family:ProviderFamily::Anthropic, channel:Channel::Subscription,
        label:"Claude fixture".into(), plan:None, secret:noli_gateway::auth::SecretRef::for_account(&id),
        state:AccountState::Ready, origin:MachineId::new("machine"), sync:SecretSyncScope::ThisMachine,
        created_ms:0, updated_ms:0 }).unwrap();
    let reader = Arc::new(QuotaReader::new(store));
    let mut claude = model("claude", Channel::Subscription);
    claude.family = ProviderFamily::Anthropic;
    let sim = Simulation::new(ScheduleMode::Balanced, vec![claude.clone()]);
    let router = PolicyRouter::new(
        RouterConfig::compile(RoutingPolicy::default(), vec![claude]),
        reader.clone(), sim.signals.clone(), Arc::new(Memory::default()), sim.clock.clone(), 17,
    ).unwrap();
    reader.observe(&AccountId::new("claude"), QuotaObservation {
        windows: vec![QuotaWindow { window:"7d".into(), used_bp:Some(10000), resets_ms:Some(20000), limit_window_seconds:Some(604800) }],
        // Simulate historical misleading credit; no amount may override quota.
        credits:vec![CreditBalance { label:"Cloud session credits".into(), balance:Some(100.0), used:Some(0.0), limit:Some(100.0), unit:"USD".into(), unlimited:Some(false), enabled:Some(true) }],
        retry_after_ms:None, observed_ms:1000, source:ObservationSource::Probe,
        unified: None,
    }).unwrap();
    assert!(matches!(router.plan(&sim.request()), Err(RouteError::PoolExhausted {
        reason:noli_gateway::PoolExhaustionReason::QuotaExhausted, next_available_ms:Some(20000)
    })));
}

/// Native notifications and omitted getUsage fields are additive. Only an
/// explicit null from getUsage withdraws the 5-hour window, never a plan name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_five_hour_window_blocks_until_native_usage_explicitly_withdraws_it() {
    use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
    use noli_gateway::auth::{AccessGrant, AccessProvider, AuthError, AuthHeader};
    use noli_gateway::provider::{AccountCtx, ProviderError};
    use noli_gateway::quota::{QuotaReader, native, probe::{NativeQuotaClient, ProbeWorker}};
    use serde_json::{Value, json};
    struct NativeUsage(Mutex<Value>);
    #[async_trait::async_trait]
    impl AccessProvider for NativeUsage {
        async fn access(&self, _: &AccountId) -> Result<AccessGrant, AuthError> {
            Ok(AccessGrant { generation: Default::default(), scopes: Default::default(),
                header: AuthHeader::Bearer("synthetic-native-credential".to_owned().into()), expires_ms: None })
        }
        fn invalidate(&self, _: &AccountId) {}
    }
    #[async_trait::async_trait]
    impl NativeQuotaClient for NativeUsage {
        async fn quota(&self, account: &AccountCtx, cancel: &tokio_util::sync::CancellationToken) -> Result<Value, ProviderError> {
            assert_eq!(account.record.family, ProviderFamily::Anthropic);
            assert_eq!(account.record.channel, Channel::Subscription);
            if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
            Ok(self.0.lock().clone())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let id = AccountId::new("claude");
    let account = AccountRecord { id: id.clone(), family: ProviderFamily::Anthropic, channel: Channel::Subscription,
        label: "Claude fixture".into(), plan: Some("max".into()), secret: noli_gateway::auth::SecretRef::for_account(&id),
        state: AccountState::Ready, origin: MachineId::new("machine"), sync: SecretSyncScope::ThisMachine,
        created_ms: 0, updated_ms: 0 };
    store.upsert(account.clone()).unwrap();
    let mut policy = store.policy().unwrap();
    policy.policy.background_usage_polling = true;
    store.set_policy(policy.revision, policy.policy).unwrap();
    let reader = Arc::new(QuotaReader::new(store.clone()));
    let native_usage = Arc::new(NativeUsage(Mutex::new(json!({"rate_limits_available":true,"rate_limits":{
        "five_hour":{"utilization":6,"resets_at":"1970-01-01T05:00:00Z"},
        "seven_day":{"utilization":40,"resets_at":"1970-01-07T22:40:00Z"}}}))));
    let worker = ProbeWorker::new(store.clone(), native_usage.clone(),
        Arc::new(support::account_settings::Settings(store)), native_usage.clone()).unwrap();
    let mut claude = model("claude", Channel::Subscription);
    claude.family = ProviderFamily::Anthropic;
    let sim = Simulation::new(ScheduleMode::Balanced, vec![claude.clone()]);
    let router = PolicyRouter::new(
        RouterConfig::compile(RoutingPolicy::default(), vec![claude]),
        reader.clone(), sim.signals.clone(), Arc::new(Memory::default()), sim.clock.clone(), 17,
    ).unwrap();
    const SESSION_RESET: i64 = 18_000_000;
    // SDK status is admission authority, independent of the reported bucket's
    // utilization: `allowed` can admit extra usage even at 100% included usage.
    let notification = |status, kind, utilization, resets, at| native::parse(ProviderFamily::Anthropic,
        &json!({"status":status,"rateLimitType":kind,"utilization":utilization,"resetsAt":resets}), at).unwrap().observation;
    let plan = |now: i64| {
        sim.clock.0.store(now, Ordering::Relaxed);
        router.plan(&sim.request())
    };
    let blocked = |result: Result<Vec<RouteCandidate>, RouteError>| matches!(result, Err(RouteError::PoolExhausted {
        reason: noli_gateway::PoolExhaustionReason::QuotaExhausted, ..
    }));
    let reported = |now| reader.windows(&id, now).unwrap().into_iter().map(|window| window.window.window).collect::<Vec<_>>();

    // A rolling native status reports the 5-hour window spent and not admitted.
    worker.probe(&account, 1_000).await.unwrap();
    let candidate = plan(1_000).unwrap().remove(0);
    router.observe(&candidate, &AttemptObservation { result: AttemptResult::Succeeded, affinity: None, ttft_ms: None,
        latency_ms: None, quota: Some(notification("rejected", "five_hour", 1.0, SESSION_RESET / 1000, 2_000)), now_ms: 2_000 });
    assert!(blocked(plan(2_500)), "a reported spent 5-hour window blocks");

    // A weekly update retains rejected admission while 5h is spent; its own
    // headroom cannot withdraw the independent 5h bucket.
    reader.observe(&id, notification("rejected", "seven_day", 0.41, 600_000, 3_000)).unwrap();
    assert_eq!(reported(3_000), ["5h", "7d"]);
    assert!(blocked(plan(3_000)));
    assert!(router.admit(&candidate).is_err());
    let malformed_windows = [None, Some(json!("malformed")), Some(json!({})),
        Some(json!({"utilization":0})), Some(json!({"resets_at":"1970-01-01T05:00:00Z"})),
        Some(json!({"utilization":"0","resets_at":"1970-01-01T05:00:00Z"})),
        Some(json!({"utilization":-1,"resets_at":"1970-01-01T05:00:00Z"})),
        Some(json!({"utilization":{},"resets_at":null})),
        Some(json!({"utilization":null,"resets_at":"invalid"})),
        Some(json!({"utilization":0,"resets_at":"invalid"})),
        Some(json!({"utilization":0,"resets_at":0}))];
    for (index, five_hour) in malformed_windows.into_iter().enumerate() {
        let at = 3_100 + index as i64 * 10;
        let mut usage = json!({"rate_limits_available":true,"rate_limits":{
            "seven_day":{"utilization":41,"resets_at":"1970-01-07T22:40:00Z"}}});
        if let Some(five_hour) = five_hour { usage["rate_limits"]["five_hour"] = five_hour; }
        *native_usage.0.lock() = usage;
        worker.probe(&account, at).await.unwrap();
        assert_eq!(reported(at), ["5h", "7d"], "omitted or malformed metadata is not absence");
        let retained = reader.windows(&id, at).unwrap().into_iter().find(|window| window.window.window == "5h").unwrap();
        assert_eq!((retained.window.used_bp, retained.window.resets_ms, retained.observed_ms),
            (Some(10_000), Some(SESSION_RESET), 2_000), "malformed rows cannot replace spent-window evidence");
        assert!(blocked(plan(at)));
        assert!(router.admit(&candidate).is_err());
    }

    // A valid getUsage row can reopen the same window without inventing a native
    // allowed status from its utilization, even before the reset changes.
    native_usage.0.lock()["rate_limits"]["five_hour"] = json!({"utilization":42,"resets_at":"1970-01-01T05:00:00Z"});
    worker.probe(&account, 3_300).await.unwrap();
    assert_eq!(reported(3_300), ["5h", "7d"]);
    assert_eq!(reader.unified(&id, 3_300).unwrap().unwrap().state.status.as_deref(), Some("rejected"));
    assert_eq!(plan(3_300).unwrap()[0].account, id, "valid headroom reopens its own window");
    drop(router.admit(&candidate).expect("admission sees the valid native reopen"));
    reader.observe(&id, notification("rejected", "five_hour", 1.0, SESSION_RESET / 1000, 3_400)).unwrap();
    assert!(blocked(plan(3_400)));
    assert!(router.admit(&candidate).is_err());

    // Only a native getUsage null is affirmative withdrawal evidence.
    native_usage.0.lock()["rate_limits"]["five_hour"] = Value::Null;
    worker.probe(&account, 3_500).await.unwrap();
    assert_eq!(reported(3_500), ["7d"]);
    assert_eq!(plan(3_500).unwrap()[0].account, id, "an explicitly lifted 5-hour window never blocks");
    drop(router.admit(&candidate).expect("admission reads the same current windows"));

    // A genuinely newer native notification immediately restores its own bucket.
    reader.observe(&id, notification("rejected", "five_hour", 1.0, SESSION_RESET / 1000, 4_000)).unwrap();
    assert_eq!(reported(4_500), ["5h", "7d"]);
    assert!(blocked(plan(4_500)), "a reported 5-hour window blocks again");
    assert!(router.admit(&candidate).is_err());

    // An actual quota rejection remains blocked by retained 5h evidence. A new
    // explicit withdrawal plus weekly headroom can reconcile that rejection.
    router.observe(&candidate, &AttemptObservation {
        result: AttemptResult::Failed { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(SESSION_RESET) }, retry_after_ms: None },
        affinity: None, ttft_ms: None, latency_ms: None, quota: Some(notification("rejected", "five_hour", 1.0, SESSION_RESET / 1000, 5_000)), now_ms: 5_000,
    });
    assert!(blocked(plan(5_500)), "the rejection blocks while 5h is still reported");
    native_usage.0.lock()["rate_limits"]["seven_day"]["utilization"] = json!(43);
    worker.probe(&account, 6_000).await.unwrap();
    assert_eq!(plan(6_500).unwrap()[0].account, id, "renewed weekly headroom lifts the rejection once 5h is gone");
    drop(router.admit(&candidate).expect("admission follows the same renewal evidence"));
}

#[test]
fn full_codex_subscription_window_keeps_credit_funded_upstream_eligible() {
    use noli_gateway::quota::{CreditBalance, QuotaReader, QuotaSource as ObservationSource, QuotaWindow};
    use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
    for credits in [Vec::new(), vec![CreditBalance {
        label: "Credits".into(), balance: Some(51_688.1), used: None, limit: None,
        unit: "credits".into(), unlimited: Some(false), enabled: Some(true),
    }]] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let id = AccountId::new("codex");
        store.upsert(AccountRecord {
            id: id.clone(), family: ProviderFamily::OpenAi, channel: Channel::Subscription,
            label: "Codex fixture".into(), plan: None, secret: noli_gateway::auth::SecretRef::for_account(&id),
            state: AccountState::Ready, origin: MachineId::new("machine"), sync: SecretSyncScope::ThisMachine,
            created_ms: 0, updated_ms: 0,
        }).unwrap();
        let reader = Arc::new(QuotaReader::new(store));
        let codex = model("codex", Channel::Subscription);
        let sim = Simulation::new(ScheduleMode::Balanced, vec![codex.clone()]);
        let router = PolicyRouter::new(
            RouterConfig::compile(RoutingPolicy::default(), vec![codex]),
            reader.clone(), sim.signals.clone(), Arc::new(Memory::default()), sim.clock.clone(), 17,
        ).unwrap();
        reader.observe(&id, QuotaObservation {
            windows: vec![QuotaWindow { window: "primary".into(), used_bp: Some(10000), resets_ms: Some(20000), limit_window_seconds: Some(604800) }],
            credits, retry_after_ms: None, observed_ms: 1000, source: ObservationSource::Probe,
            unified: None,
        }).unwrap();
        let candidate = router.plan(&sim.request()).unwrap().remove(0);
        assert_eq!(candidate.account, id);
        let permit = router.admit(&candidate).expect("included allowance cannot veto paid Codex funding at admission");
        drop(permit);
        router.observe(&candidate, &AttemptObservation {
            result: AttemptResult::Failed { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(20000) }, retry_after_ms: None },
            affinity: None, ttft_ms: None, latency_ms: Some(1), quota: None, now_ms: 1000,
        });
        assert!(matches!(router.plan(&sim.request()), Err(RouteError::PoolExhausted {
            reason: noli_gateway::PoolExhaustionReason::QuotaExhausted, next_available_ms: Some(20000),
        })), "actual upstream rejection must still block credit-backed requests");
        assert!(router.admit(&candidate).is_err(), "actual upstream quota cooldown must also block admission");
    }
}

const WEEK: i64 = 604_800_000;
const FIVE_HOURS: i64 = 18_000_000;
fn quota(window: &str, remaining: Option<f64>, observed_ms: i64, resets_ms: i64) -> QuotaSignal {
    QuotaSignal { window: window.into(), remaining, resets_ms: Some(resets_ms), observed_ms, stale: false }
}

// Providers without Codex's independent funding pools can reconcile a
// provider-side allowance reset from fresh window evidence. Codex recovery
// requires the authoritative funding proof exercised in quota_recovery.rs.
#[test]
fn usage_limit_cooldown_yields_only_to_quota_renewed_after_the_rejection() {
    let reset = WEEK / 2;
    let sim = Simulation::new(ScheduleMode::Balanced, vec![claude("a", Channel::Subscription)]);
    let candidate = sim.pick();
    sim.clock.0.store(10_000, Ordering::Relaxed);
    sim.observe(&candidate, AttemptResult::Failed {
        class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(reset) },
        retry_after_ms: None,
    }, None, None);
    sim.clock.0.store(20_000, Ordering::Relaxed);
    let report = |windows: Vec<QuotaSignal>| {
        sim.signals.windows.lock().insert(AccountId::new("a"), windows);
    };
    let renewed = quota("weekly", Some(1.0), 15_000, 15_000 + WEEK);
    for (windows, why) in [
        (vec![quota("weekly", Some(1.0), 9_000, 9_000 + WEEK)], "evidence from before the rejection"),
        (vec![quota("weekly", Some(0.5), 9_000, reset + 1_000)], "same-window headroom from before the rejection"),
        (vec![quota("weekly", Some(0.5), 10_000, reset)], "same-window headroom concurrent with the rejection"),
        (vec![quota("weekly", None, 15_000, reset), renewed.clone()], "a matching window without usage cannot be bypassed by another renewed window"),
        (vec![quota("weekly", Some(0.5), 15_000, reset), quota("5h", Some(0.0), 15_000, FIVE_HOURS)], "same-window recovery cannot bypass another spent window"),
        (vec![quota("weekly", Some(0.5), 15_000, reset), quota("5h", None, 15_000, FIVE_HOURS)], "same-window recovery needs headroom in every fresh applicable window"),
        (vec![quota("weekly", Some(0.5), 15_000, reset), quota("5h", None, 15_000, FIVE_HOURS), renewed.clone()], "later-window headroom cannot bypass incomplete same-window recovery"),
        (vec![quota("weekly", Some(0.0), 15_000, 15_000 + WEEK)], "a renewed window that is spent again"),
        (vec![quota("weekly", None, 15_000, 15_000 + WEEK)], "a window that does not report its usage"),
        (vec![quota("5h", Some(0.0), 15_000, 15_000 + FIVE_HOURS), renewed.clone()], "another window is spent"),
        (vec![QuotaSignal { stale: true, ..renewed.clone() }], "stale evidence"),
    ] {
        report(windows);
        assert!(matches!(sim.router.plan(&sim.request()), Err(RouteError::PoolExhausted {
            reason: noli_gateway::PoolExhaustionReason::QuotaExhausted, ..
        })), "{why}");
        assert!(sim.router.admit(&candidate).is_err(), "{why}");
    }
    for windows in [
        vec![quota("weekly", Some(0.5), 15_000, reset + 1_000)],
        vec![quota("5h", Some(1.0), 15_000, 15_000 + FIVE_HOURS)],
    ] {
        report(windows);
        assert_eq!(sim.pick().account, candidate.account, "available allowance recovers regardless of reset date");
        drop(sim.router.admit(&candidate).expect("admission follows available usage, not reset dates"));
    }
    // The rejection's own passive reports of windows probes never refresh
    // (Anthropic `7d_oi`, `overage`) go stale while the account is blocked.
    report(vec![
        QuotaSignal { stale: true, ..quota("7d_oi", Some(0.0), 9_000, reset) },
        QuotaSignal { stale: true, resets_ms: None, ..quota("overage", Some(0.0), 9_000, 0) },
        renewed,
    ]);
    assert_eq!(sim.pick().account, candidate.account, "stale reports of windows no probe refreshes");
    drop(sim.router.admit(&candidate).expect("admission follows the same renewal evidence as planning"));
}

#[test]
fn anthropic_subscription_recovers_from_available_usage_independent_of_reset_dates() {
    for scope in [QuotaScope::Credential, QuotaScope::Model] {
        for rejected_reset in [None, Some(WEEK)] {
            for reported_reset in [None, Some(FIVE_HOURS), Some(WEEK), Some(2 * WEEK)] {
                let route = RouteModel { upstream_model: "claude-fable-5-2".into(), ..claude("a", Channel::Subscription) };
                let sim = Simulation::new(ScheduleMode::Balanced, vec![route]);
                let candidate = sim.pick();
                sim.clock.0.store(10_000, Ordering::Relaxed);
                sim.observe(&candidate, AttemptResult::Failed {
                    class: ErrorClass::QuotaExhausted { scope, resets_ms: rejected_reset },
                    // Keep resetless cooldowns live throughout the assertions.
                    retry_after_ms: Some(60_000),
                }, None, None);
                sim.clock.0.store(20_000, Ordering::Relaxed);
                let report = |remaining, observed_ms| sim.signals.windows.lock().insert(candidate.account.clone(), vec![QuotaSignal {
                    window: if scope == QuotaScope::Model { "weekly_scoped Fable" } else { "7d" }.into(),
                    remaining, resets_ms: reported_reset, observed_ms, stale: false,
                }]);
                for (remaining, observed_ms) in [(None, 15_000), (Some(0.0), 15_000), (Some(0.5), 9_000), (Some(0.5), 10_000)] {
                    report(remaining, observed_ms);
                    assert!(sim.router.plan(&sim.request()).is_err(), "unknown, spent or pre-rejection usage cannot recover {scope:?}");
                    assert!(sim.router.admit(&candidate).is_err());
                }
                report(Some(0.5), 15_000);
                assert_eq!(sim.pick().account, candidate.account,
                    "{scope:?}: positive availability recovers rejected reset {rejected_reset:?} with reported reset {reported_reset:?}");
                let permit = sim.router.admit(&candidate).expect("availability recovers before the cooldown expires");
                assert!(sim.router.dispatch_allowed(&candidate, &permit));
            }
        }
    }
}

#[test]
fn same_window_manual_reset_recovery_is_anthropic_subscription_only() {
    for (family, channel) in [
        (ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None }),
        (ProviderFamily::OpenAi, Channel::Subscription),
        (ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }),
        (ProviderFamily::Gemini, Channel::Subscription),
    ] {
        let route = RouteModel { family, ..model("a", channel.clone()) };
        let sim = Simulation::new(ScheduleMode::Balanced, vec![route]);
        let candidate = sim.pick();
        sim.clock.0.store(10_000, Ordering::Relaxed);
        sim.observe(&candidate, AttemptResult::Failed {
            class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(WEEK) },
            retry_after_ms: None,
        }, None, None);
        sim.window("a", 1.0, 15_000, WEEK);
        sim.clock.0.store(20_000, Ordering::Relaxed);
        assert!(sim.router.plan(&sim.request()).is_err(), "{family:?} {channel:?} cannot use Anthropic same-window recovery");
        assert!(sim.router.admit(&candidate).is_err());
    }
}

#[test]
fn claude_subscription_manual_reset_recovers_the_same_window_and_fences_newer_rejections() {
    use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
    use noli_gateway::quota::{FRESH_MS, QuotaReader, QuotaSource as ObservationSource, QuotaWindow};
    for scope in [QuotaScope::Credential, QuotaScope::Model] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let id = AccountId::new("claude");
        store.upsert(AccountRecord {
            id: id.clone(), family: ProviderFamily::Anthropic, channel: Channel::Subscription,
            label: "Claude fixture".into(), plan: None, secret: noli_gateway::auth::SecretRef::for_account(&id),
            state: AccountState::Ready, origin: MachineId::new("machine"), sync: SecretSyncScope::ThisMachine,
            created_ms: 0, updated_ms: 0,
        }).unwrap();
        let upstream = if scope == QuotaScope::Credential { "claude-opus-5-5" } else { "claude-fable-5-2" };
        let route = RouteModel { upstream_model: upstream.into(), ..claude("claude", Channel::Subscription) };
        let sim = Simulation::new(ScheduleMode::Balanced, vec![route.clone()]);
        let open_router = |store: Arc<GatewayStore>, reader: Arc<QuotaReader>| PolicyRouter::new(
            RouterConfig::compile(RoutingPolicy::default(), vec![route.clone()]), reader,
            sim.signals.clone(), Arc::new(SqliteRoutingState(store)), sim.clock.clone(), 17,
        ).unwrap();
        let reader = Arc::new(QuotaReader::new(store.clone()));
        let router = open_router(store.clone(), reader.clone());
        let candidate = router.plan(&sim.request()).unwrap().remove(0);
        let report = |reader: &QuotaReader, spent_used, other_used, observed_ms| reader.observe(&id, QuotaObservation {
            windows: vec![
                QuotaWindow { window: "7d".into(), used_bp: if scope == QuotaScope::Credential { spent_used } else { Some(other_used) }, resets_ms: Some(WEEK), limit_window_seconds: Some(604_800) },
                QuotaWindow { window: "5h".into(), used_bp: Some(other_used), resets_ms: Some(FIVE_HOURS), limit_window_seconds: Some(18_000) },
                // Fable exhaustion is irrelevant to Opus; Fable recovery must
                // instead prove headroom in its own model-specific allowance.
                QuotaWindow { window: "weekly_scoped Fable".into(), used_bp: if scope == QuotaScope::Model { spent_used } else { Some(10_000) }, resets_ms: Some(WEEK), limit_window_seconds: Some(604_800) },
                QuotaWindow { window: "weekly_scoped Sonnet".into(), used_bp: Some(10_000), resets_ms: Some(WEEK), limit_window_seconds: Some(604_800) },
            ],
            credits: Vec::new(), retry_after_ms: None, observed_ms, source: ObservationSource::Probe, unified: None,
        }).unwrap();
        let reject = |router: &PolicyRouter, now_ms| {
            sim.clock.0.store(now_ms, Ordering::Relaxed);
            router.observe(&candidate, &AttemptObservation {
                result: AttemptResult::Failed { class: ErrorClass::QuotaExhausted { scope, resets_ms: Some(WEEK) }, retry_after_ms: None },
                affinity: None, ttft_ms: None, latency_ms: Some(1), quota: None, now_ms,
            });
        };
        let blocked = |router: &PolicyRouter, why: &str| {
            assert!(matches!(router.plan(&sim.request()), Err(RouteError::PoolExhausted {
                reason: noli_gateway::PoolExhaustionReason::QuotaExhausted, ..
            })), "{scope:?}: {why}");
            assert!(router.admit(&candidate).is_err(), "{scope:?}: {why}");
        };
        report(&reader, Some(0), 4_000, 9_000);
        reject(&router, 10_000);
        blocked(&router, "pre-rejection positive usage is not recovery");
        report(&reader, None, 4_000, 11_000);
        sim.clock.0.store(11_000, Ordering::Relaxed);
        blocked(&router, "other headroom cannot replace missing usage in the rejected window");
        report(&reader, Some(0), 10_000, 12_000);
        sim.clock.0.store(12_000, Ordering::Relaxed);
        blocked(&router, "another applicable fresh window is spent");
        report(&reader, Some(0), 4_000, 15_000);
        sim.clock.0.store(15_000, Ordering::Relaxed);
        let recovered = router.plan(&sim.request()).expect("manual reset restores Anthropic capacity without changing the weekly reset").remove(0);
        let permit = router.admit(&recovered).expect("admission honors the same reset recovery");
        assert!(router.dispatch_allowed(&recovered, &permit));
        reject(&router, 20_000);
        blocked(&router, "a newer rejection fences the previous positive observation");
        assert!(!router.dispatch_allowed(&recovered, &permit), "a held permit cannot cross the newer rejection");
        drop(permit);
        report(&reader, Some(0), 4_000, 20_000);
        blocked(&router, "equal-time positive evidence does not defeat a rejection");
        // Changed available usage is durable; identical poll timestamps may
        // remain memory-only and must not be assumed to survive restart.
        report(&reader, Some(100), 4_000, 21_000);
        sim.clock.0.store(21_000, Ordering::Relaxed);
        assert_eq!(router.plan(&sim.request()).unwrap()[0].account, id);
        drop(router.admit(&candidate).unwrap());
        let revision = store.revision();
        for _ in 0..3 {
            let selected = router.plan(&sim.request()).unwrap().remove(0);
            drop(router.admit(&selected).unwrap());
        }
        assert_eq!(store.revision(), revision, "unchanged recovery planning and admission never write");
        drop(router);
        drop(reader);
        drop(store);

        // A restart must not make a persisted rejection newer than the fresh
        // positive reading that already recovered it before shutdown.
        sim.clock.0.store(30_000, Ordering::Relaxed);
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let reader = Arc::new(QuotaReader::new(store.clone()));
        let router = open_router(store.clone(), reader.clone());
        assert_eq!(router.plan(&sim.request()).expect("restart preserves fresh recovery evidence")[0].account, id);
        drop(router.admit(&candidate).expect("recovered account admits immediately after restart"));
        sim.clock.0.store(FRESH_MS + 30_000, Ordering::Relaxed);
        blocked(&router, "stale positive quota cannot recover a live rejection");
        report(&reader, Some(0), 4_000, FRESH_MS + 31_000);
        sim.clock.0.store(FRESH_MS + 31_000, Ordering::Relaxed);
        assert_eq!(router.plan(&sim.request()).unwrap()[0].account, id);
        drop(router.admit(&candidate).unwrap());
        sim.clock.0.store(FRESH_MS + 32_000, Ordering::Relaxed);
        router.observe(&candidate, &AttemptObservation { result: AttemptResult::Succeeded, affinity: None, ttft_ms: None,
            latency_ms: Some(500), quota: None, now_ms: FRESH_MS + 32_000 });
        drop(router);
        drop(reader);
        drop(store);

        // An actual post-recovery success durably retires either quota scope.
        sim.clock.0.store(2 * FRESH_MS + 40_000, Ordering::Relaxed);
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let reader = Arc::new(QuotaReader::new(store.clone()));
        let router = open_router(store, reader);
        assert_eq!(router.plan(&sim.request()).unwrap()[0].account, id);
        drop(router.admit(&candidate).unwrap());
    }
}

#[test]
fn usage_limit_cooldown_clears_on_later_success_and_keeps_its_reset_across_rejections() {
    let reset = WEEK / 2;
    let sim = Simulation::new(ScheduleMode::Balanced, vec![claude("a", Channel::Subscription)]);
    let candidate = sim.pick();
    let attempt = |result, latency_ms, now_ms| sim.router.observe(&candidate, &AttemptObservation {
        result, affinity: None, ttft_ms: None, latency_ms: Some(latency_ms), quota: None, now_ms,
    });
    let rejected = |resets_ms| AttemptResult::Failed {
        class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms },
        retry_after_ms: None,
    };
    let report = |observed_ms: i64, stale: bool| {
        sim.signals.windows.lock().insert(AccountId::new("a"), vec![QuotaSignal {
            stale, ..quota("weekly", Some(1.0), observed_ms, observed_ms + WEEK)
        }]);
    };
    let blocked = |now_ms: i64| {
        sim.clock.0.store(now_ms, Ordering::Relaxed);
        sim.router.plan(&sim.request()).is_err()
    };
    attempt(rejected(Some(reset)), 10, 10_000);
    report(15_000, false);
    assert!(!blocked(16_000));
    attempt(rejected(None), 10, 20_000);
    assert!(blocked(21_000), "evidence from before the follow-up rejection");
    report(25_000, false);
    assert!(!blocked(26_000), "a follow-up rejection without a reset keeps the one bounding the cooldown");
    // Started at 18 000, before the latest rejection: its success proves nothing.
    attempt(AttemptResult::Succeeded, 12_000, 30_000);
    report(25_000, true);
    assert!(blocked(31_000), "an attempt admitted before the rejection cannot clear it");
    report(25_000, false);
    attempt(AttemptResult::Succeeded, 1_000, 32_000);
    report(25_000, true);
    assert!(!blocked(33_000), "the upstream accepted an attempt started after the rejection");
}

#[test]
fn recovered_model_quota_stays_retired_after_evidence_expires_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let durable = Arc::new(SqliteRoutingState(store));
    let route = RouteModel { upstream_model: "claude-fable-5-2".into(), ..claude("a", Channel::Subscription) };
    let sim = Simulation::with(ScheduleMode::Balanced, vec![route.clone()], durable.clone());
    let candidate = sim.pick();
    let attempt = |result, latency_ms, now_ms| sim.router.observe(&candidate, &AttemptObservation {
        result, affinity: None, ttft_ms: None, latency_ms: Some(latency_ms), quota: None, now_ms,
    });
    let rejected = || AttemptResult::Failed {
        class: ErrorClass::QuotaExhausted { scope: QuotaScope::Model, resets_ms: Some(WEEK / 2) },
        retry_after_ms: None,
    };
    let report = |stale| {
        sim.signals.windows.lock().insert(candidate.account.clone(), vec![QuotaSignal {
            stale, ..quota("7d_oi", Some(1.0), 25_000, WEEK)
        }]);
    };
    attempt(rejected(), 10, 10_000);
    report(false);
    sim.clock.0.store(26_000, Ordering::Relaxed);
    assert_eq!(sim.pick().account, candidate.account);
    drop(sim.router.admit(&candidate).unwrap());
    // A success from an earlier request must not retire a concurrent rejection.
    attempt(rejected(), 10, 27_000);
    attempt(AttemptResult::Succeeded, 5_000, 30_000);
    report(true);
    sim.clock.0.store(31_000, Ordering::Relaxed);
    assert!(sim.router.plan(&sim.request()).is_err());
    report(false);
    sim.signals.windows.lock().get_mut(&candidate.account).unwrap()[0].observed_ms = 31_000;
    assert_eq!(sim.pick().account, candidate.account);
    attempt(AttemptResult::Succeeded, 1_000, 33_000);
    report(true);
    sim.clock.0.store(34_000, Ordering::Relaxed);
    assert_eq!(sim.pick().account, candidate.account, "successful renewal survives stale evidence");
    drop(sim.router.admit(&candidate).unwrap());
    drop(sim);
    let restarted = Simulation::with(ScheduleMode::Balanced, vec![route], durable);
    restarted.clock.0.store(35_000, Ordering::Relaxed);
    assert_eq!(restarted.pick().account, candidate.account, "successful renewal is durable without fresh quota observations");
    drop(restarted.router.admit(&candidate).unwrap());
}


// PERFORMANCE.md §3/§5/§11 (lock freedom): planning, admission and unchanged
// passive observations read quota windows from memory. They complete while
// the writer is busy and every pooled reader is taken.
#[test]
fn route_planning_never_waits_for_the_writer_or_reader_pool() {
    use noli_gateway::quota::{QuotaReader, QuotaSource as ObservationSource, QuotaWindow};
    use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
    use std::sync::mpsc;
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let id = AccountId::new("codex");
    store.upsert(AccountRecord {
        id: id.clone(), family: ProviderFamily::OpenAi, channel: Channel::Subscription,
        label: "Codex fixture".into(), plan: None, secret: noli_gateway::auth::SecretRef::for_account(&id),
        state: AccountState::Ready, origin: MachineId::new("machine"), sync: SecretSyncScope::ThisMachine,
        created_ms: 0, updated_ms: 0,
    }).unwrap();
    let reader = Arc::new(QuotaReader::new(store.clone()));
    let codex = model("codex", Channel::Subscription);
    let sim = Simulation::new(ScheduleMode::Balanced, vec![codex.clone()]);
    let router = Arc::new(PolicyRouter::new(
        RouterConfig::compile(RoutingPolicy::default(), vec![codex]),
        reader.clone(), sim.signals.clone(), Arc::new(SqliteRoutingState(store.clone())), sim.clock.clone(), 17,
    ).unwrap());
    let observation = QuotaObservation {
        windows: vec![QuotaWindow { window: "primary".into(), used_bp: Some(2500), resets_ms: Some(20_000), limit_window_seconds: Some(18_000) }],
        credits: Vec::new(), retry_after_ms: None, observed_ms: 1000, source: ObservationSource::Passive,
        unified: None,
    };
    reader.observe(&id, observation.clone()).unwrap();

    // Occupy the writer and all four pooled readers until released.
    let (release_writer, writer_gate) = mpsc::channel::<()>();
    let (writer_started, writer_running) = mpsc::channel();
    let busy = store.clone();
    let writer = std::thread::spawn(move || busy.write_blocking(move |_| { writer_started.send(()).unwrap(); writer_gate.recv().ok(); Ok(()) }));
    writer_running.recv().unwrap();
    let gate = Arc::new((Mutex::new(false), parking_lot::Condvar::new()));
    let (reader_started, readers_running) = mpsc::channel();
    let readers: Vec<_> = (0..4).map(|_| {
        let (store, gate, started) = (store.clone(), gate.clone(), reader_started.clone());
        std::thread::spawn(move || store.read_blocking(move |_| {
            started.send(()).unwrap();
            let (lock, wake) = &*gate;
            let mut released = lock.lock();
            wake.wait_while(&mut released, |released| !*released);
            Ok(())
        }))
    }).collect();
    for _ in 0..4 { readers_running.recv().unwrap(); }

    let observed = std::thread::scope(|scope| {
        let (done, finished) = mpsc::channel();
        let request = sim.request();
        let (router, reader, id) = (&router, &reader, &id);
        scope.spawn(move || {
            let candidate = router.plan(&request).unwrap().remove(0);
            let permit = router.admit(&candidate).unwrap();
            assert!(router.dispatch_allowed(&candidate, &permit), "dispatch revalidation also stays off the database");
            drop(permit);
            let mut refreshed = observation;
            refreshed.observed_ms = 1500;
            router.observe(&candidate, &AttemptObservation {
                result: AttemptResult::Succeeded, affinity: None, ttft_ms: Some(5), latency_ms: Some(10), quota: Some(refreshed), now_ms: 1500,
            });
            let windows = reader.windows(id, 1500).unwrap();
            done.send(windows[0].observed_ms).unwrap();
        });
        let observed = finished.recv_timeout(Duration::from_secs(2));
        release_writer.send(()).unwrap();
        { let (lock, wake) = &*gate; *lock.lock() = true; wake.notify_all(); }
        observed
    });
    writer.join().unwrap().unwrap();
    for reader in readers { reader.join().unwrap().unwrap(); }
    assert_eq!(observed.expect("routing waited for the store"), 1500, "the refreshed timestamp is served from memory");
}

struct CredentialRevision {
    current: Mutex<noli_gateway::auth::refresh::CredentialGeneration>,
    replace_after_writer_check: Mutex<Option<noli_gateway::auth::refresh::CredentialGeneration>>,
}
#[async_trait::async_trait]
impl noli_gateway::auth::AccessProvider for CredentialRevision {
    async fn access(&self, account: &AccountId) -> Result<noli_gateway::auth::AccessGrant, noli_gateway::auth::AuthError> {
        Err(noli_gateway::auth::AuthError::MissingCredential(account.clone()))
    }
    fn invalidate(&self, _: &AccountId) {}
    fn current_generation(&self, _: &AccountId) -> Option<noli_gateway::auth::refresh::CredentialGeneration> { Some(*self.current.lock()) }
    fn persistent_generation(&self, _: &AccountId) -> Option<noli_gateway::auth::refresh::CredentialGeneration> {
        let mut current = self.current.lock();
        let observed = *current;
        if let Some(replacement) = self.replace_after_writer_check.lock().take() { *current = replacement; }
        Some(observed)
    }
}

#[test]
fn credential_permission_cooldown_survives_restart_but_never_crosses_replacement() {
    use noli_gateway::auth::refresh::CredentialGeneration;
    use noli_gateway::router::cooldown::CooldownBinding;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let durable = Arc::new(SqliteRoutingState(store));
    let old = CredentialGeneration::default();
    let new = CredentialGeneration::default();
    let access = Arc::new(CredentialRevision { current: Mutex::new(old), replace_after_writer_check: Mutex::new(None) });
    let models = vec![model("a", Channel::Subscription)];
    let sim = Simulation::with(ScheduleMode::Balanced, models.clone(), durable.clone());
    sim.router.bind_credentials(access.clone());
    let candidate = sim.pick();
    sim.observe(&candidate, AttemptResult::CredentialFailed { class: ErrorClass::Forbidden, retry_after_ms: None, generation: old }, None, None);
    assert!(sim.router.plan(&sim.request()).is_err());
    assert_eq!(durable.load(0).unwrap()[0].binding, CooldownBinding::Credential(old));
    let restarted = Simulation::with(ScheduleMode::Balanced, models.clone(), durable.clone());
    restarted.router.bind_credentials(access.clone());
    assert!(restarted.router.plan(&restarted.request()).is_err(), "same durable material retains permission cooldown");
    *access.current.lock() = new;
    assert_eq!(restarted.pick().account, candidate.account, "replacement ignores old-bound evidence");
    // A late old observation cannot overwrite a newer credential's restriction.
    restarted.observe(&candidate, AttemptResult::CredentialFailed { class: ErrorClass::Forbidden, retry_after_ms: Some(2_000_000), generation: new }, None, None);
    let current = durable.load(0).unwrap().remove(0);
    restarted.observe(&candidate, AttemptResult::CredentialFailed { class: ErrorClass::Forbidden, retry_after_ms: Some(9_000_000), generation: old }, None, None);
    let after = durable.load(0).unwrap().remove(0);
    assert_eq!(after.binding, CooldownBinding::Credential(new));
    assert_eq!(after.until_ms, current.until_ms);
}

#[test]
fn replacement_after_writer_check_leaves_inert_evidence_without_extending_new_cooldown() {
    use noli_gateway::auth::refresh::CredentialGeneration;
    use noli_gateway::router::cooldown::CooldownBinding;
    let dir = tempfile::tempdir().unwrap();
    let durable = Arc::new(SqliteRoutingState(Arc::new(GatewayStore::open(dir.path()).unwrap())));
    let old = CredentialGeneration::default();
    let new = CredentialGeneration::default();
    let access = Arc::new(CredentialRevision { current: Mutex::new(old), replace_after_writer_check: Mutex::new(Some(new)) });
    let sim = Simulation::with(ScheduleMode::Balanced, vec![model("a", Channel::Subscription)], durable.clone());
    sim.router.bind_credentials(access.clone());
    let candidate = sim.pick();
    sim.observe(&candidate, AttemptResult::CredentialFailed { class: ErrorClass::Forbidden, retry_after_ms: Some(9_000_000), generation: old }, None, None);
    assert_eq!(sim.pick().account, candidate.account, "old row persisted after the check is not a replacement cooldown");
    sim.observe(&candidate, AttemptResult::CredentialFailed { class: ErrorClass::Forbidden, retry_after_ms: None, generation: new }, None, None);
    let entry = durable.load(0).unwrap().remove(0);
    assert_eq!(entry.binding, CooldownBinding::Credential(new));
    assert_eq!(entry.until_ms, 1_801_000, "never MAX the old generation's longer TTL");
    assert!(sim.router.plan(&sim.request()).is_err());
}

#[test]
fn explicit_administrative_forbidden_survives_restart_unlike_legacy_unbound_rows() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let durable = Arc::new(SqliteRoutingState(store.clone()));
    let models = vec![model("a", Channel::Subscription)];
    let sim = Simulation::with(ScheduleMode::Balanced, models.clone(), durable.clone());
    let candidate = sim.pick();
    sim.observe(&candidate, AttemptResult::Failed { class: ErrorClass::Forbidden, retry_after_ms: None }, None, None);
    let restarted = Simulation::with(ScheduleMode::Balanced, models.clone(), durable.clone());
    assert!(restarted.router.plan(&restarted.request()).is_err());
    // Legacy rows have no evidence tying a permission failure to current material.
    store.write_blocking(|db| {
        db.execute("UPDATE routing_cooldowns SET class_json=?1", [serde_json::to_string(&ErrorClass::Forbidden).unwrap()]).unwrap();
        Ok(())
    }).unwrap();
    let legacy = Simulation::with(ScheduleMode::Balanced, models, durable.clone());
    assert_eq!(legacy.pick().account, candidate.account);
    assert_eq!(durable.load(0).unwrap().len(), 1, "upgrade ignores unknown binding without purging evidence");
}

#[test]
fn old_observation_delayed_by_quota_cannot_replace_new_generation_live_cooldown() {
    use noli_gateway::auth::refresh::CredentialGeneration;
    use noli_gateway::router::cooldown::CooldownBinding;
    let dir = tempfile::tempdir().unwrap();
    let durable = Arc::new(SqliteRoutingState(Arc::new(GatewayStore::open(dir.path()).unwrap())));
    let old = CredentialGeneration::default();
    let new = CredentialGeneration::default();
    let access = Arc::new(CredentialRevision { current: Mutex::new(old), replace_after_writer_check: Mutex::new(None) });
    let sim = Simulation::with(ScheduleMode::Balanced, vec![model("a", Channel::Subscription)], durable.clone());
    sim.router.bind_credentials(access.clone());
    let candidate = sim.pick();
    let (entered, waiting) = std::sync::mpsc::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    *sim.signals.observe_barrier.lock() = Some((entered, blocked));
    std::thread::scope(|scope| {
        let delayed = scope.spawn(|| sim.router.observe(&candidate, &AttemptObservation {
            result: AttemptResult::CredentialFailed { class: ErrorClass::Forbidden, retry_after_ms: Some(9_000_000), generation: old },
            affinity: None, ttft_ms: None, latency_ms: None, now_ms: 1000,
            quota: Some(QuotaObservation { windows: Vec::new(), credits: Vec::new(), retry_after_ms: None, observed_ms: 1000, source: noli_gateway::quota::QuotaSource::Passive, unified: None }),
        }));
        waiting.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        *access.current.lock() = new;
        sim.observe(&candidate, AttemptResult::CredentialFailed { class: ErrorClass::Forbidden, retry_after_ms: None, generation: new }, None, None);
        let current = durable.load(0).unwrap().remove(0);
        assert_eq!(current.binding, CooldownBinding::Credential(new));
        assert!(sim.router.plan(&sim.request()).is_err());
        release.send(()).unwrap();
        delayed.join().unwrap();
        assert!(sim.router.plan(&sim.request()).is_err(), "stale observation must not erase the live replacement restriction");
        let after = durable.load(0).unwrap().remove(0);
        assert_eq!(after.binding, current.binding);
        assert_eq!(after.until_ms, current.until_ms);
        assert_eq!(after.failures, current.failures);
    });
}

#[test]
fn legacy_auth_cooldowns_do_not_bind_replacements_but_legacy_quota_still_does() {
    for class in [ErrorClass::AuthExpired, ErrorClass::AuthRevoked, ErrorClass::Forbidden,
        ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(9_000_000) }]
    {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let saved = serde_json::to_string(&class).unwrap();
        store.write_blocking(move |db| {
            db.execute("INSERT INTO routing_cooldowns(account_id,model,until_ms,failures,class_json) VALUES ('a','',9000000,1,?1)", [saved]).unwrap();
            Ok(())
        }).unwrap();
        let access = Arc::new(CredentialRevision { current: Mutex::new(Default::default()), replace_after_writer_check: Mutex::new(None) });
        let sim = Simulation::with(ScheduleMode::Balanced, vec![model("a", Channel::Subscription)], Arc::new(SqliteRoutingState(store)));
        sim.router.bind_credentials(access);
        if matches!(class, ErrorClass::QuotaExhausted { .. }) { assert!(sim.router.plan(&sim.request()).is_err()); }
        else {
            let candidate = sim.pick();
            assert!(sim.router.admit(&candidate).is_ok(), "admission must agree with planning about unproven legacy auth evidence");
        }
    }
}

#[test]
fn quota_and_administrative_restrictions_survive_permission_replacement_and_restart() {
    use noli_gateway::auth::refresh::CredentialGeneration;
    use noli_gateway::router::cooldown::CooldownBinding;
    for quota in [true, false] {
        for delay in [500_000_u64, 9_000_000] {
            for permission_first in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let durable = Arc::new(SqliteRoutingState(Arc::new(GatewayStore::open(dir.path()).unwrap())));
                let old = CredentialGeneration::default();
                let access = Arc::new(CredentialRevision { current: Mutex::new(old), replace_after_writer_check: Mutex::new(None) });
                let models = vec![model("a", Channel::Subscription)];
                let sim = Simulation::with(ScheduleMode::Balanced, models.clone(), durable.clone());
                sim.router.bind_credentials(access.clone());
                let candidate = sim.pick();
                let administrative = if quota {
                    AttemptResult::Failed { class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(1000 + delay as i64) }, retry_after_ms: None }
                } else {
                    AttemptResult::Failed { class: ErrorClass::Forbidden, retry_after_ms: Some(delay) }
                };
                let permission = AttemptResult::CredentialFailed { class: ErrorClass::Forbidden, retry_after_ms: None, generation: old };
                let observations = if permission_first { [permission, administrative] } else { [administrative, permission] };
                for observation in observations { sim.observe(&candidate, observation, None, None); }
                let entries = durable.load(0).unwrap();
                assert_eq!(entries.len(), 2, "independent causes must retain separate durable identities");
                let admin_until = 1000 + if quota { delay } else { delay.max(1_800_000) } as i64;
                assert_eq!(entries.iter().find(|entry| entry.binding == CooldownBinding::Administrative).unwrap().until_ms, admin_until);
                assert_eq!(entries.iter().find(|entry| entry.binding == CooldownBinding::Credential(old)).unwrap().until_ms, 1_801_000);
                assert!(sim.router.plan(&sim.request()).is_err());
                assert!(sim.router.admit(&candidate).is_err());
                *access.current.lock() = CredentialGeneration::default();
                assert!(sim.router.plan(&sim.request()).is_err(), "replacement must preserve quota/policy restriction");
                let restarted = Simulation::with(ScheduleMode::Balanced, models, durable.clone());
                restarted.router.bind_credentials(access.clone());
                assert!(restarted.router.plan(&restarted.request()).is_err());
                for current in [&sim, &restarted] {
                    current.clock.0.store(admin_until + 1, Ordering::Relaxed);
                    let eligible = current.pick();
                    assert!(current.router.admit(&eligible).is_ok(), "old permission TTL cannot extend the independent surviving cause");
                }
            }
        }
    }
}

fn claude(id: &str, channel: Channel) -> RouteModel {
    RouteModel { family: ProviderFamily::Anthropic, ..model(id, channel) }
}
fn usage_limit(sim: &Simulation, id: &str, reset: i64) -> RouteCandidate {
    let candidate = RouteCandidate {
        requested_model: "model".into(), account: AccountId::new(id), upstream_model: "upstream".into(),
        channel: Channel::Subscription, reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
    };
    sim.observe(&candidate, AttemptResult::Failed {
        class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(reset) },
        retry_after_ms: None,
    }, None, None);
    candidate
}

// A shared unified `allowed` reading from any fleet machine, observed after
// this machine's rejection, lifts the block (extra usage bought while the
// weekly window still reads 100% included); a newer rejection restores it.
#[test]
fn shared_unified_allowed_after_the_rejection_lifts_a_usage_limit_block() {
    let sim = Simulation::new(ScheduleMode::Balanced, vec![claude("a", Channel::Subscription)]);
    sim.clock.0.store(10_000, Ordering::Relaxed);
    let candidate = usage_limit(&sim, "a", WEEK);
    sim.clock.0.store(20_000, Ordering::Relaxed);
    let report = |allowed: bool, observed_ms: i64, stale: bool| {
        sim.signals.unified.lock().insert(AccountId::new("a"), UnifiedSignal { allowed, observed_ms, stale });
    };
    // Spent weekly window keeps the old windows rule blocked throughout.
    sim.signals.windows.lock().insert(AccountId::new("a"), vec![quota("7d", Some(0.0), 15_000, WEEK)]);
    for (allowed, at, stale, why) in [
        (true, 9_000, false, "allowed before the rejection"),
        (false, 15_000, false, "rejected after it"),
        (true, 15_000, true, "stale allowed"),
    ] {
        report(allowed, at, stale);
        assert!(sim.router.plan(&sim.request()).is_err(), "{why}");
        assert!(sim.router.admit(&candidate).is_err(), "{why}");
    }
    report(true, 15_000, false);
    assert_eq!(sim.pick().account, candidate.account);
    drop(sim.router.admit(&candidate).unwrap());
    assert!(sim.router.usage_limited(&candidate.account, 20_000), "the stored cooldown remains; renewal only lifts it");
    // A fresh rejection after the allowed reading blocks again.
    sim.clock.0.store(30_000, Ordering::Relaxed);
    usage_limit(&sim, "a", WEEK);
    assert!(sim.router.plan(&sim.request()).is_err());
}

// An armed (fleet-leased) recheck goes first on the next request that would
// otherwise skip the account, exactly once, only while another account can
// take the request after a rejection; nothing else passes the cooldown.
#[test]
fn leased_recheck_is_planned_once_first_and_only_with_a_failover() {
    let sim = Simulation::new(ScheduleMode::YourOrder, vec![claude("a", Channel::Subscription), claude("b", Channel::Subscription)]);
    sim.clock.0.store(10_000, Ordering::Relaxed);
    let blocked = usage_limit(&sim, "a", WEEK);
    let a = AccountId::new("a");
    assert!(sim.router.recheck_demand(10_000).is_empty());
    assert_eq!(sim.pick().account.as_str(), "b");
    assert_eq!(sim.router.recheck_demand(10_000), vec![a.clone()], "a skipped usage-limited account wants a recheck");
    assert!(sim.router.admit(&blocked).is_err(), "no admission without a planned recheck");
    sim.router.arm_recheck(&a, 10_000 + 1_800_000);
    assert!(sim.router.recheck_demand(10_000).is_empty(), "armed accounts need no lease");
    // A request bound to an account or already failing over never rechecks.
    let mut required = sim.request();
    let b = AccountId::new("b");
    required.required_account = Some(&b);
    assert!(sim.router.plan(&required).unwrap().iter().all(|candidate| candidate.account == b));
    let tried = [b.clone()];
    let mut retry = sim.request();
    retry.tried = &tried;
    assert!(sim.router.plan(&retry).is_err());
    // A prediction never consumes it.
    assert_eq!(sim.router.predict(&sim.request()).unwrap().account, b);
    let plan = sim.router.plan(&sim.request()).unwrap();
    assert_eq!(plan.iter().map(|candidate| (candidate.account.as_str(), candidate.reason.clone())).collect::<Vec<_>>(),
        vec![("a", ReasonCode::QuotaRecheck), ("b", ReasonCode::ColdPick(ScheduleMode::YourOrder))]);
    drop(sim.router.admit(&plan[0]).expect("the planned recheck passes its cooldown once"));
    assert!(sim.router.admit(&plan[0]).is_err(), "only once");
    assert!(sim.router.plan(&sim.request()).unwrap().iter().all(|candidate| candidate.reason != ReasonCode::QuotaRecheck));
    // A rejected recheck restores the block; the failover candidate remains.
    sim.clock.0.store(11_000, Ordering::Relaxed);
    sim.observe(&plan[0], AttemptResult::Failed {
        class: ErrorClass::QuotaExhausted { scope: QuotaScope::Credential, resets_ms: Some(WEEK) },
        retry_after_ms: None,
    }, None, None);
    let mut failover = sim.request();
    let tried = [a.clone()];
    failover.tried = &tried;
    assert_eq!(sim.router.plan(&failover).unwrap()[0].account, b);
    // A successful recheck lifts the block.
    sim.router.arm_recheck(&a, 11_000 + 1_800_000);
    let plan = sim.router.plan(&sim.request()).unwrap();
    assert_eq!(plan[0].reason, ReasonCode::QuotaRecheck);
    drop(sim.router.admit(&plan[0]).unwrap());
    sim.clock.0.store(12_000, Ordering::Relaxed);
    sim.router.observe(&plan[0], &AttemptObservation { result: AttemptResult::Succeeded, affinity: None, ttft_ms: Some(10),
        latency_ms: Some(500), quota: None, now_ms: 12_000 });
    assert!(!sim.router.usage_limited(&a, 12_000));
    assert!(sim.router.plan(&sim.request()).unwrap().iter().any(|candidate| candidate.account == a && candidate.reason != ReasonCode::QuotaRecheck));
}

#[test]
fn recheck_needs_a_failover_account_and_a_claude_subscription() {
    // Alone: a rejection would reach the caller, so no recheck is taken.
    let sim = Simulation::new(ScheduleMode::Balanced, vec![claude("a", Channel::Subscription)]);
    sim.clock.0.store(10_000, Ordering::Relaxed);
    usage_limit(&sim, "a", WEEK);
    sim.router.arm_recheck(&AccountId::new("a"), WEEK);
    assert!(sim.router.plan(&sim.request()).is_err());
    // One account per round cannot fail over within the round either.
    let sim = Simulation::new(ScheduleMode::YourOrder, vec![claude("a", Channel::Subscription), claude("b", Channel::Subscription)]);
    sim.configure(|policy, _| policy.patience.accounts_per_round = Some(1));
    sim.clock.0.store(10_000, Ordering::Relaxed);
    usage_limit(&sim, "a", WEEK);
    sim.router.arm_recheck(&AccountId::new("a"), WEEK);
    assert_eq!(sim.router.plan(&sim.request()).unwrap().iter().map(|candidate| candidate.account.as_str()).collect::<Vec<_>>(), vec!["b"]);
    // API keys (natively retried 429s) and other providers never recheck.
    for models in [vec![claude("a", Channel::ApiKey { workspace_id: None }), claude("b", Channel::ApiKey { workspace_id: None })], vec![model("a", Channel::Subscription), model("b", Channel::Subscription)]] {
        let sim = Simulation::new(ScheduleMode::YourOrder, models);
        sim.clock.0.store(10_000, Ordering::Relaxed);
        usage_limit(&sim, "a", WEEK);
        sim.router.arm_recheck(&AccountId::new("a"), WEEK);
        assert!(sim.router.plan(&sim.request()).unwrap().iter().all(|candidate| candidate.account.as_str() == "b"));
        assert!(sim.router.recheck_demand(10_000).is_empty());
    }
}

#[test]
fn model_quota_scope_keeps_available_opus_capacity_in_every_schedule() {
    for mode in ScheduleMode::ALL {
        let mut routes = Vec::new();
        for account in ["a", "b"] {
            for (selector, upstream) in [("model", "claude-opus-5-5"), ("fable", "claude-fable-5-2")] {
                let mut route = model(account, Channel::Subscription);
                route.family = ProviderFamily::Anthropic;
                route.selector = selector.into();
                route.upstream_model = upstream.into();
                routes.push(route);
            }
        }
        let sim = Simulation::new(mode, routes);
        sim.configure(|policy, _| { policy.accounts.entry(AccountId::new("b")).or_default().enabled = false; });
        let reading = |window: &str, remaining| QuotaSignal {
            window: window.into(), remaining: Some(remaining), resets_ms: Some(100_000), observed_ms: 1_000, stale: false,
        };
        let reported = vec![reading("5h", 1.0), reading("7d", 0.49), reading("weekly_scoped Fable", 0.0)];
        sim.signals.windows.lock().insert(AccountId::new("a"), reported.clone());
        let request = sim.request();
        let plan = sim.router.plan(&request).expect("Fable quota cannot close the Opus pool");
        assert_eq!(plan.iter().map(|candidate| candidate.account.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(sim.router.predict(&request).unwrap().account.as_str(), "a");
        assert_eq!(sim.router.blocked(&AccountId::new("a"), "claude-opus-5-5", &sim.needs, 1_000), None);
        let permit = sim.router.admit(&plan[0]).unwrap();
        assert!(sim.router.dispatch_allowed(&plan[0], &permit));
        drop(permit);
        let mut fable = sim.request();
        fable.model = "fable";
        assert!(matches!(sim.router.plan(&fable), Err(RouteError::PoolExhausted {
            reason: noli_gateway::canonical::PoolExhaustionReason::QuotaExhausted, ..
        })));
        sim.signals.unified.lock().insert(AccountId::new("a"), UnifiedSignal { allowed: true, observed_ms: 1_000, stale: false });
        assert!(sim.router.plan(&fable).is_err(), "a successful Opus response cannot reopen spent Fable capacity");
        assert_eq!(sim.router.plan(&request).unwrap()[0].account.as_str(), "a");
        sim.signals.unified.lock().clear();
        assert_eq!(sim.signals.windows.lock()[&AccountId::new("a")], reported, "routing must not rewrite metrics");
        sim.signals.windows.lock().get_mut(&AccountId::new("a")).unwrap()[0].remaining = Some(0.0);
        assert!(sim.router.plan(&request).is_err(), "shared quota still applies to Opus");
        assert!(sim.router.admit(&plan[0]).is_err(), "previous candidates must revalidate shared quota");
    }
}

#[test]
fn unrelated_model_windows_do_not_distort_expiry_or_balanced_weights() {
    for mode in [ScheduleMode::Balanced, ScheduleMode::ExpiringSoonest] {
        let routes = api_pair().into_iter().map(|mut route| {
            route.family = ProviderFamily::Anthropic;
            route.channel = Channel::Subscription;
            route.upstream_model = "claude-opus-5-5".into();
            route
        }).collect::<Vec<_>>();
        let baseline = Simulation::new(mode, routes.clone());
        let scoped = Simulation::new(mode, routes);
        for sim in [&baseline, &scoped] {
            sim.window("a", 0.8, 1_000, 80_000);
            sim.window("b", 0.2, 1_000, 90_000);
        }
        scoped.signals.windows.lock().get_mut(&AccountId::new("a")).unwrap().push(QuotaSignal {
            window: "7d_oi".into(), remaining: Some(0.0), resets_ms: Some(20_000), observed_ms: 1_000, stale: false,
        });
        assert_eq!(scoped.counts(100), baseline.counts(100), "{mode:?} must rank only applicable capacity");
    }
}

#[test]
fn held_permit_rechecks_live_policy_and_quota_without_counting_its_own_slot() {
    let sim = Simulation::new(ScheduleMode::YourOrder, api_pair());
    sim.configure(|policy, _| { policy.accounts.entry(AccountId::new("a")).or_default().max_concurrent = Some(1); });
    let selected = sim.pick();
    let permit = sim.router.admit(&selected).unwrap();
    assert!(sim.router.dispatch_allowed(&selected, &permit), "its own slot is not a competing request");
    sim.configure(|policy, _| { policy.accounts.get_mut(&AccountId::new("a")).unwrap().enabled = false; });
    assert!(!sim.router.dispatch_allowed(&selected, &permit));
    assert_eq!(sim.pick().account.as_str(), "b");
    sim.configure(|policy, _| { policy.accounts.get_mut(&AccountId::new("a")).unwrap().enabled = true; });
    sim.window("a", 0.0, 1_000, 100_000);
    assert!(!sim.router.dispatch_allowed(&selected, &permit), "new quota evidence fences the held candidate");
}

#[test]
fn passive_model_quota_and_published_quota_have_identical_admission_scope() {
    let mut route = model("a", Channel::Subscription);
    route.family = ProviderFamily::Anthropic;
    route.upstream_model = "claude-opus-5-5".into();
    let sim = Simulation::new(ScheduleMode::Balanced, vec![route]);
    let selected = sim.pick();
    sim.router.observe(&selected, &AttemptObservation {
        result: AttemptResult::Succeeded, affinity: None, ttft_ms: None, latency_ms: None, now_ms: 1_000,
        quota: Some(QuotaObservation {
            windows: vec![noli_gateway::quota::QuotaWindow { window: "7d_oi".into(), used_bp: Some(10_000),
                resets_ms: Some(100_000), limit_window_seconds: Some(604_800) }],
            credits: Vec::new(), retry_after_ms: None, observed_ms: 1_000, source: noli_gateway::quota::QuotaSource::Passive, unified: None,
        }),
    });
    assert_eq!(sim.pick().account.as_str(), "a");
    let permit = sim.router.admit(&selected).unwrap();
    assert!(sim.router.dispatch_allowed(&selected, &permit));
}

#[test]
fn fresh_model_reset_recovers_fable_without_treating_opus_success_as_proof() {
    let mut route = model("a", Channel::Subscription);
    route.family = ProviderFamily::Anthropic;
    route.upstream_model = "claude-fable-5-2".into();
    let sim = Simulation::new(ScheduleMode::Balanced, vec![route]);
    let selected = sim.pick();
    sim.clock.0.store(10_000, Ordering::Relaxed);
    sim.observe(&selected, AttemptResult::Failed {
        class: ErrorClass::QuotaExhausted { scope: QuotaScope::Model, resets_ms: Some(WEEK) }, retry_after_ms: None,
    }, None, None);
    sim.clock.0.store(20_000, Ordering::Relaxed);
    sim.signals.unified.lock().insert(AccountId::new("a"), UnifiedSignal { allowed: true, observed_ms: 15_000, stale: false });
    sim.signals.windows.lock().insert(AccountId::new("a"), vec![quota("7d", Some(1.0), 15_000, WEEK * 2)]);
    assert!(sim.router.plan(&sim.request()).is_err(), "Opus admission/shared allowance says nothing about Fable reset");
    for stale in [true, false] {
        sim.signals.windows.lock().get_mut(&AccountId::new("a")).unwrap().retain(|window| window.window != "weekly_scoped Fable");
        sim.signals.windows.lock().get_mut(&AccountId::new("a")).unwrap().push(QuotaSignal {
            stale, ..quota("weekly_scoped Fable", Some(1.0), 15_000, WEEK * 2)
        });
        if stale {
            assert!(sim.router.plan(&sim.request()).is_err(), "stale reset cannot retire current rejection");
        } else {
            assert_eq!(sim.pick().account, selected.account);
            let permit = sim.router.admit(&selected).unwrap();
            assert!(sim.router.dispatch_allowed(&selected, &permit));
        }
    }
}

#[test]
fn cached_fable_allowance_survives_opus_headers_then_recovers_from_named_reset() {
    use noli_gateway::accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope};
    use noli_gateway::quota::{QuotaReader, QuotaSource as ObservationSource, QuotaWindow};
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let id = AccountId::new("a");
    store.upsert(AccountRecord {
        id: id.clone(), family: ProviderFamily::Anthropic, channel: Channel::Subscription,
        label: "Claude fixture".into(), plan: None, secret: noli_gateway::auth::SecretRef::for_account(&id),
        state: AccountState::Ready, origin: MachineId::new("machine"), sync: SecretSyncScope::ThisMachine,
        created_ms: 0, updated_ms: 0,
    }).unwrap();
    let mut opus = claude("a", Channel::Subscription);
    opus.upstream_model = "claude-opus-5-5".into();
    let fable = RouteModel { selector: "fable".into(), upstream_model: "claude-fable-5-2".into(), ..opus.clone() };
    let routes = vec![opus, fable];
    let sim = Simulation::new(ScheduleMode::Balanced, routes.clone());
    let reader = Arc::new(QuotaReader::new(store.clone()));
    let router = PolicyRouter::new(RouterConfig::compile(RoutingPolicy::default(), routes), reader.clone(),
        sim.signals.clone(), Arc::new(SqliteRoutingState(store)), sim.clock.clone(), 17).unwrap();
    let mut headers = http::HeaderMap::new();
    for (name, value) in [
        ("anthropic-ratelimit-unified-7d_oi-utilization", "1"),
        ("anthropic-ratelimit-unified-7d_oi-reset", "600"),
    ] {
        headers.insert(http::HeaderName::from_static(name), value.parse().unwrap());
    }
    reader.observe(&id, noli_gateway::provider::anthropic::quota::observe(&headers, 1_000).unwrap()).unwrap();
    headers.clear();
    for (name, value) in [
        ("anthropic-ratelimit-unified-status", "allowed"),
        ("anthropic-ratelimit-unified-5h-utilization", "0.1"),
        ("anthropic-ratelimit-unified-5h-reset", "900"),
        ("anthropic-ratelimit-unified-7d-utilization", "0.5"),
        ("anthropic-ratelimit-unified-7d-reset", "900"),
    ] {
        headers.insert(http::HeaderName::from_static(name), value.parse().unwrap());
    }
    sim.clock.0.store(2_000, Ordering::Relaxed);
    reader.observe(&id, noli_gateway::provider::anthropic::quota::observe(&headers, 2_000).unwrap()).unwrap();
    let selected = router.plan(&sim.request()).unwrap().remove(0);
    let permit = router.admit(&selected).unwrap();
    assert!(router.dispatch_allowed(&selected, &permit));
    drop(permit);
    let mut request = sim.request();
    request.model = "fable";
    assert!(matches!(router.plan(&request), Err(RouteError::PoolExhausted {
        reason: noli_gateway::canonical::PoolExhaustionReason::QuotaExhausted, ..
    })));
    reader.observe(&id, QuotaObservation {
        windows: vec![QuotaWindow { window: "weekly_scoped Fable".into(), used_bp: Some(0), resets_ms: Some(900_000), limit_window_seconds: Some(604_800) }],
        credits: Vec::new(), retry_after_ms: None, observed_ms: 3_000, source: ObservationSource::Probe, unified: None,
    }).unwrap();
    sim.clock.0.store(3_000, Ordering::Relaxed);
    let selected = router.plan(&request).unwrap().remove(0);
    assert_eq!(selected.upstream_model, "claude-fable-5-2");
    let permit = router.admit(&selected).unwrap();
    assert!(router.dispatch_allowed(&selected, &permit), "the old header alias must not veto the named reset");
}
