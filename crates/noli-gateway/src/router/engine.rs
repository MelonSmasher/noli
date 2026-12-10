//! Account selection with one immutable configuration per decision.
use super::{
    AffinityKey, AttemptObservation, AttemptResult, Busy, ConcurrencyPermit, ReasonCode,
    RouteCandidate, RouteError, RouteRequest, Router,
};
use super::{
    concurrency::Concurrency,
    cooldown::{self, Cooldown, CooldownScope, RoutingState},
    modes::{Choice, Latency, Scheduler},
    signals::{self, PriceSource, QuotaSignal, QuotaSource},
};
use crate::{
    canonical::CapabilityNeeds,
    ids::AccountId,
    policy::project_router::{RouteModel, RouterConfig},
    provider::Channel,
    store::StoreError,
};
use arc_swap::ArcSwap;
use parking_lot::Mutex;
use std::{collections::BTreeMap, sync::Arc};

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}
#[derive(Debug)]
pub struct SystemClock;
impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| {
                i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
            })
    }
}

struct Binding {
    account: AccountId,
    until_ms: i64,
}
#[derive(Clone)]
struct Sample {
    remaining: f64,
    resets_ms: Option<i64>,
    observed_ms: i64,
    rate: Option<f64>,
}
struct State {
    cooldowns: BTreeMap<(AccountId, String, CooldownScope), Cooldown>,
    affinity: BTreeMap<(AffinityKey, String), Binding>,
    latency: BTreeMap<(AccountId, String), Latency>,
    samples: BTreeMap<(AccountId, String), Sample>,
    passive: BTreeMap<AccountId, crate::quota::QuotaObservation>,
    scheduler: Scheduler,
    persistence_failed: bool,
    next_quota_write: u64,
    /// Fleet-leased usage-limit rechecks: one real request each, until then.
    rechecks: BTreeMap<AccountId, i64>,
    /// A planned recheck's single admission past its usage-limit cooldown.
    trials: BTreeMap<AccountId, i64>,
    /// Usage-limited Claude accounts a committed plan skipped, and when.
    demand: BTreeMap<AccountId, i64>,
}
/// A planned recheck must be admitted promptly or its ticket lapses.
const TRIAL_ADMIT_MS: i64 = 60_000;
/// Claude's fresh unified `allowed` status, observed no earlier than every
/// fresh spent window, means the provider admits requests (for example on
/// extra usage while the weekly window reads 100%): the spent window does not
/// block. A spent window reported after it still does.
fn provider_admits(model: &RouteModel, unified: Option<signals::UnifiedSignal>, windows: &[QuotaSignal]) -> bool {
    unified.is_some_and(|unified| unified.allowed && !unified.stale
        && windows.iter().all(|window| window.stale || window.remaining.is_none_or(|remaining| remaining > 0.0)
            || !crate::quota::model_specific(model.family, &window.window) && window.observed_ms <= unified.observed_ms))
}
fn usage_limit(entry: &Cooldown) -> bool {
    matches!(entry.class, crate::canonical::ErrorClass::QuotaExhausted { scope: crate::canonical::QuotaScope::Credential, .. })
}
pub struct PolicyRouter {
    config: ArcSwap<RouterConfig>,
    state: Mutex<State>,
    concurrency: Concurrency,
    quota: Arc<dyn QuotaSource>,
    prices: Arc<dyn PriceSource>,
    durable: Arc<dyn RoutingState>,
    clock: Arc<dyn Clock>,
    access: parking_lot::RwLock<Option<Arc<dyn crate::auth::AccessProvider>>>,
    recheck_wanted: tokio::sync::Notify,
}
impl std::fmt::Debug for PolicyRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PolicyRouter")
            .field("mode", &self.config.load().mode)
            .finish_non_exhaustive()
    }
}
impl PolicyRouter {
    pub fn new(
        config: RouterConfig,
        quota: Arc<dyn QuotaSource>,
        prices: Arc<dyn PriceSource>,
        durable: Arc<dyn RoutingState>,
        clock: Arc<dyn Clock>,
        seed: u64,
    ) -> Result<Self, StoreError> {
        let mut cooldowns = BTreeMap::new();
        for mut entry in durable.load(clock.now_ms())? {
            // Legacy quota rows have neither rejection time nor funding scope.
            // Establish a durable conservative baseline once; an observation
            // already present at startup cannot retroactively clear them.
            if entry.quota.is_none() && matches!(entry.class, crate::canonical::ErrorClass::QuotaExhausted {
                scope: crate::canonical::QuotaScope::Credential, ..
            }) {
                let retired = quota.recovery_retirements(&entry.account);
                entry.quota = Some(cooldown::QuotaFailure {
                    failed_ms: clock.now_ms().max(retired.all_before_ms).max(retired.paid_before_ms),
                    funding: crate::quota::QuotaFunding::Unknown,
                    pending_write: 0,
                });
                if let Some(committed) = durable.save_ordered(&entry, None)()? { entry = committed; }
            }
            cooldowns.insert((entry.account.clone(), entry.model.clone(), entry.binding.scope()), entry);
        }
        Ok(Self {
            config: ArcSwap::from_pointee(config),
            state: Mutex::new(State {
                cooldowns,
                next_quota_write: 0,
                affinity: BTreeMap::new(),
                latency: BTreeMap::new(),
                samples: BTreeMap::new(),
                passive: BTreeMap::new(),
                scheduler: Scheduler::seeded(seed),
                persistence_failed: false,
                rechecks: BTreeMap::new(),
                trials: BTreeMap::new(),
                demand: BTreeMap::new(),
            }),
            concurrency: Concurrency::default(),
            quota,
            prices,
            durable,
            clock,
            access: parking_lot::RwLock::new(None),
            recheck_wanted: tokio::sync::Notify::new(),
        })
    }
    pub fn config(&self) -> Arc<RouterConfig> {
        self.config.load_full()
    }
    /// Freeze routing policy for one request while retaining shared admission and observations.
    pub fn for_config(self: &Arc<Self>, config: Arc<RouterConfig>) -> Arc<dyn Router> {
        Arc::new(PinnedRouter {
            router: self.clone(),
            config,
        })
    }
    pub fn replace_config(&self, config: RouterConfig) {
        let mut state = self.state.lock();
        let previous = self.config.load();
        if previous.mode != config.mode || previous.policy.accounts != config.policy.accounts {
            state.scheduler = Scheduler::seeded(0);
        }
        if !config.affinity.enabled {
            state.affinity.clear();
        }
        self.config.store(Arc::new(config));
    }
    /// Usage-limited Claude accounts that requests skipped and that hold no
    /// armed recheck. The server leases each at most one fleet-wide recheck
    /// per interval and then [`Self::arm_recheck`]s it here.
    pub fn recheck_demand(&self, now_ms: i64) -> Vec<AccountId> {
        let mut state = self.state.lock();
        let State { cooldowns, demand, rechecks, trials, .. } = &mut *state;
        rechecks.retain(|_, until| *until > now_ms);
        trials.retain(|_, until| *until > now_ms);
        demand.retain(|account, _| [CooldownScope::Administrative, CooldownScope::Credential].into_iter()
            .filter_map(|scope| cooldowns.get(&(account.clone(), String::new(), scope)))
            .any(|entry| entry.until_ms > now_ms && usage_limit(entry)));
        demand.keys().filter(|account| !rechecks.contains_key(*account)).cloned().collect()
    }
    /// Whether `account` is blocked by a live credential usage-limit cooldown.
    pub fn usage_limited(&self, account: &AccountId, now_ms: i64) -> bool {
        let state = self.state.lock();
        [CooldownScope::Administrative, CooldownScope::Credential].into_iter()
            .filter_map(|scope| state.cooldowns.get(&(account.clone(), String::new(), scope)))
            .any(|entry| entry.until_ms > now_ms && self.binding_current(entry) && usage_limit(entry))
    }
    /// Lets the next request that would skip `account` try it first, once,
    /// until `until_ms` (the server's fleet recheck lease).
    pub fn arm_recheck(&self, account: &AccountId, until_ms: i64) {
        self.state.lock().rechecks.insert(account.clone(), until_ms);
    }
    /// Withdraws an unused armed recheck; false when it was already planned.
    pub fn disarm_recheck(&self, account: &AccountId) -> bool {
        self.state.lock().rechecks.remove(account).is_some()
    }
    /// "Check now": records demand for `account` and wakes the server.
    pub fn request_recheck(&self, account: &AccountId, now_ms: i64) {
        self.state.lock().demand.insert(account.clone(), now_ms);
        self.recheck_wanted.notify_one();
    }
    /// Resolves when a request newly skipped a usage-limited Claude account.
    pub async fn recheck_wanted(&self) {
        self.recheck_wanted.notified().await;
    }
    fn binding_current(&self, entry: &Cooldown) -> bool {
        match entry.binding {
            cooldown::CooldownBinding::Administrative => true,
            cooldown::CooldownBinding::Legacy => !matches!(entry.class,
                crate::canonical::ErrorClass::Forbidden | crate::canonical::ErrorClass::AuthExpired
                | crate::canonical::ErrorClass::AuthRevoked),
            cooldown::CooldownBinding::Credential(generation) => self.access.read().as_ref()
                .is_some_and(|access| access.current_generation(&entry.account) == Some(generation)),
        }
    }
    fn allowed(model: &RouteModel, needs: &CapabilityNeeds) -> Result<(), &'static str> {
        let caps = &model.capabilities;
        for (needed, supported, feature) in [
            (needs.tools, caps.tools, "tools"),
            (needs.parallel_tools, caps.parallel_tools, "parallel tools"),
            (needs.reasoning, caps.reasoning, "reasoning"),
            (needs.image_in, caps.image_in, "image input"),
            (needs.file_in, caps.file_in, "file input"),
            (needs.audio_in, caps.audio_in, "audio input"),
            (needs.image_out, caps.image_out, "image output"),
            (
                needs.structured_output,
                caps.structured_output,
                "structured output",
            ),
            (needs.prompt_cache, caps.prompt_cache, "prompt caching"),
        ] {
            if needed && !supported {
                return Err(feature);
            }
        }
        if needs.min_context > 0
            && caps
                .context_window
                .is_none_or(|tokens| tokens < needs.min_context)
        {
            return Err("context window");
        }
        if needs.reasoning_replay.as_ref().is_some_and(|origin| {
            origin.family != model.family
                || origin.account != model.account
                || origin.upstream_model != model.upstream_model
        }) {
            return Err("reasoning replay origin");
        }
        Ok(())
    }
}
fn exhausted() -> RouteError {
    RouteError::PoolExhausted {
        reason: crate::canonical::PoolExhaustionReason::BusyOrCooling,
        next_available_ms: None,
    }
}
fn subscription(channel: &Channel) -> bool {
    matches!(
        channel,
        Channel::Subscription | Channel::GeminiCli | Channel::Antigravity
    )
}

/// A measured recent rate is compared with remaining allowance / time to reset,
/// independently for every active window. Unknown rates are not called under-pace.
fn quota_metrics(
    state: &mut State,
    account: &AccountId,
    windows: &[QuotaSignal],
    now: i64,
    rank_expiry: bool,
) -> (f64, bool, Option<Option<i64>>, Option<i64>) {
    let mut headroom = 1.0_f64;
    let mut over = false;
    let mut known = !windows.is_empty();
    let mut limited = false;
    let mut unknown_reset = false;
    let mut reset = now;
    let mut expires_ms = None;
    for window in windows {
        if window.stale || window.resets_ms.is_some_and(|at| at <= now) {
            known = false;
            continue;
        }
        if rank_expiry && window.remaining.is_none_or(|value| value.is_finite() && value > 0.0 && value <= 1.0) {
            if let Some(reset) = window.resets_ms {
                expires_ms = Some(expires_ms.map_or(reset, |old: i64| old.min(reset)));
            }
        }
        let Some(remaining) = window
            .remaining
            .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
        else {
            known = false;
            continue;
        };
        headroom = headroom.min(remaining);
        if remaining == 0.0 {
            limited = true;
            if let Some(at) = window.resets_ms {
                reset = reset.max(at);
            } else {
                unknown_reset = true;
            }
        }
        let key = (account.clone(), window.window.clone());
        let prior = state.samples.get(&key);
        let rate = prior.and_then(|prior| {
            if prior.resets_ms != window.resets_ms || remaining > prior.remaining {
                None
            } else if window.observed_ms > prior.observed_ms {
                Some(
                    (prior.remaining - remaining) / (window.observed_ms - prior.observed_ms) as f64,
                )
            } else {
                prior.rate
            }
        });
        if prior.is_none_or(|prior| window.observed_ms > prior.observed_ms) {
            state.samples.insert(
                key,
                Sample {
                    remaining,
                    resets_ms: window.resets_ms,
                    observed_ms: window.observed_ms,
                    rate,
                },
            );
        }
        if let (Some(rate), Some(reset)) = (rate, window.resets_ms) {
            over |= rate > remaining / reset.saturating_sub(now).max(1) as f64;
        } else {
            known = false;
        }
    }
    (
        headroom,
        over || !known,
        limited.then_some((!unknown_reset).then_some(reset)),
        expires_ms,
    )
}
impl PolicyRouter {
    /// `commit: false` plans on a copy of the scheduler, so a prediction never
    /// consumes the turn the next real plan would take.
    fn plan_config(
        &self,
        config: &RouterConfig,
        request: &RouteRequest<'_>,
        commit: bool,
    ) -> Result<Vec<RouteCandidate>, RouteError> {
        if request.caller.scope.expires_ms <= request.now_ms
            || request
                .caller
                .scope
                .models
                .as_ref()
                .is_some_and(|models| !models.contains(request.model))
        {
            return Err(RouteError::ModelNotFound);
        }
        let models = config
            .models
            .get(request.model)
            .ok_or(RouteError::ModelNotFound)?;
        if request.round >= config.rounds {
            return Err(exhausted());
        }
        // Do not hold the scheduling lock while a reader waits on the database.
        let signals = models
            .iter()
            .enumerate()
            .filter(|(_, model)| request.required_account.is_none_or(|account| account == &model.account))
            .map(|(index, model)| {
                let windows = self
                    .quota
                    .windows(&model.account, request.now_ms)
                    .map_err(|_| exhausted())?;
                let price = if config.mode == crate::policy::ScheduleMode::LowestCost {
                    self.prices
                        .price(model.family, &model.upstream_model, request.now_ms)
                        .map_err(|_| exhausted())?
                } else {
                    None
                };
                let retired = self.quota.recovery_retirements(&model.account);
                let unified = self.quota.unified(&model.account, request.now_ms);
                Ok((index, (windows, price, retired, unified)))
            })
            .collect::<Result<Vec<_>, RouteError>>()?;
        let mut state = self.state.lock();
        if state.persistence_failed {
            return Err(exhausted());
        }
        state
            .affinity
            .retain(|_, binding| binding.until_ms > request.now_ms);
        let mean = if state.latency.is_empty() {
            1_000.0
        } else {
            state.latency.values().map(|value| value.value).sum::<f64>()
                / state.latency.len() as f64
        };
        let mut choices = Vec::with_capacity(signals.len());
        let mut next = None::<i64>;
        let mut unknown = false;
        let mut capability = None;
        let mut supported = false;
        let mut all_overloaded = true;
        let mut all_quota_exhausted = true;
        let mut blocked = false;
        let mut trial = None;
        let mut wanted = false;
        // Off, API keys never serve a model one of its enabled subscriptions
        // could serve: the subscriptions' own limit or cooldown is the answer.
        let metered_withheld = !config.policy.api_key_fallback
            && models.iter().any(|model| {
                let rule = config.account_rule(&model.account);
                subscription(&model.channel) && rule.enabled && rule.weight > 0
                    && Self::allowed(model, request.needs).is_ok()
            });
        for (index, (mut windows, price, retired, unified)) in signals {
            let model = &models[index];
            Self::apply_retirements(&mut state, &model.account, retired);
            if let Err(feature) = Self::allowed(model, request.needs) {
                capability = Some(feature);
                continue;
            }
            supported = true;
            if metered_withheld && !subscription(&model.channel) {
                continue;
            }
            if request.tried.contains(&model.account) {
                continue;
            }
            let rule = config.account_rule(&model.account);
            if !rule.enabled || rule.weight == 0 {
                continue;
            }
            Self::merge_passive(&state, model, &mut windows, request.now_ms);
            windows.retain(|window| crate::quota::applies_to_model(model.family, &model.upstream_model, &window.window));
            let (headroom, over_pace, limited, expires_ms) = quota_metrics(
                &mut state, &model.account, &windows, request.now_ms,
                config.mode == crate::policy::ScheduleMode::ExpiringSoonest && subscription(&model.channel),
            );
            // Codex subscription windows describe included allowance, not paid
            // credit eligibility. Keep them for pacing/ranking; only an actual
            // upstream rejection can block this account (including no credits).
            let limited = if model.family == crate::provider::ProviderFamily::OpenAi
                && model.channel == Channel::Subscription
                || provider_admits(model, unified, &windows)
            {
                None
            } else {
                limited
            };
            let cooldown_keys = [("", CooldownScope::Administrative), ("", CooldownScope::Credential),
                (model.upstream_model.as_str(), CooldownScope::Administrative), (model.upstream_model.as_str(), CooldownScope::Credential)];
            let cooldowns = cooldown_keys
                .iter()
                .filter_map(|(key, scope)| state.cooldowns.get(&(model.account.clone(), (*key).into(), *scope)))
                .filter(|entry| entry.until_ms > request.now_ms && self.binding_current(entry) && !entry.renewed(model, &windows, unified));
            let usage_limited = cooldowns.clone().all(usage_limit);
            let only_overload = cooldowns
                .clone()
                .all(|entry| matches!(entry.class, crate::canonical::ErrorClass::Overloaded));
            let quota_cooling = cooldowns.clone().any(|entry| matches!(entry.class, crate::canonical::ErrorClass::QuotaExhausted { .. }));
            let cooling = cooldowns.map(|entry| entry.until_ms).max();
            let busy = !self.concurrency.available(
                &model.account,
                &model.upstream_model,
                rule.max_concurrent,
                model.max_concurrent,
            );
            // A usage-limited Claude account this request skips: the server
            // leases it one fleet-wide recheck, which the next such request
            // takes first while another account remains to fail over to.
            // Subscriptions only: native Claude never retries a unified usage
            // limit for subscribers, so the recheck is exactly one request.
            if commit && cooling.is_some() && usage_limited && !busy
                && model.family == crate::provider::ProviderFamily::Anthropic
                && model.channel == Channel::Subscription
            {
                wanted |= state.demand.insert(model.account.clone(), request.now_ms).is_none();
                if trial.is_none() && request.required_account.is_none() && request.tried.is_empty()
                    && request.round == 0
                    && state.rechecks.get(&model.account).is_some_and(|until| *until > request.now_ms)
                {
                    trial = Some(index);
                }
            }
            if cooling.is_some() || limited.is_some() || busy {
                blocked = true;
                all_overloaded &= cooling.is_some() && only_overload && limited.is_none() && !busy;
                all_quota_exhausted &= limited.is_some() || quota_cooling;
                if busy || limited == Some(None) {
                    unknown = true;
                } else if let Some(until) = cooling.into_iter().chain(limited.flatten()).max() {
                    next = Some(next.map_or(until, |old| old.min(until)));
                }
                continue;
            }
            choices.push(Choice {
                index,
                account: model.account.clone(),
                group: format!("{:?}/{}", model.family, model.upstream_model),
                order: rule.order,
                weight: f64::from(rule.weight),
                headroom: if subscription(&model.channel) {
                    headroom
                } else {
                    1.0
                },
                subscription: subscription(&model.channel),
                expires_ms,
                over_pace,
                price: price.filter(|value| value.is_finite() && *value >= 0.0),
                ttft: state
                    .latency
                    .get(&(model.account.clone(), model.upstream_model.clone()))
                    .map_or(mean, |value| value.decayed(request.now_ms, mean)),
            });
        }
        if wanted {
            self.recheck_wanted.notify_one();
        }
        if choices.is_empty() {
            if !supported {
                return Err(RouteError::Capability {
                    feature: capability.unwrap_or("model capability").into(),
                });
            }
            if !blocked {
                return Err(RouteError::AllTried);
            }
            if blocked && all_overloaded {
                return Err(RouteError::AllOverloaded {
                    next_available_ms: next,
                });
            }
            return Err(RouteError::PoolExhausted {
                reason: if blocked && all_quota_exhausted {
                    crate::canonical::PoolExhaustionReason::QuotaExhausted
                } else {
                    crate::canonical::PoolExhaustionReason::BusyOrCooling
                },
                next_available_ms: if unknown { None } else { next },
            });
        }
        // Subscriptions lead; API keys follow as failover (stable, so the
        // affinity path keeps account order within each tier).
        choices.sort_by_key(|choice| !choice.subscription);
        let affinity = if config.affinity.enabled {
            request
                .affinity
                .as_ref()
                .and_then(|key| state.affinity.get(&(key.clone(), request.model.into())))
                .and_then(|binding| {
                    // A conversation bound to an API key returns to a
                    // subscription as soon as one can serve again.
                    choices
                        .iter()
                        .find(|choice| choice.account == binding.account
                            && choice.subscription == choices[0].subscription)
                        .map(|choice| (choice.index, ReasonCode::AffinityBound))
                })
        } else {
            None
        };
        if let Some((selected, _)) = &affinity {
            if let Some(at) = choices.iter().position(|choice| choice.index == *selected) {
                choices[..=at].rotate_right(1);
            }
        } else if commit {
            state
                .scheduler
                .choose(config.mode, request.model, &mut choices);
        } else {
            state
                .scheduler
                .clone()
                .choose(config.mode, request.model, &mut choices);
        }
        let failure = request.tried.last().and_then(|account| {
            state
                .cooldowns
                .values()
                .filter(|entry| &entry.account == account)
                .max_by_key(|entry| entry.until_ms)
                .map(|entry| ReasonCode::Failover {
                    from: account.clone(),
                    class: entry.class,
                })
        });
        let limit = config
            .policy
            .patience
            .accounts_per_round
            .map_or(usize::MAX, |count| count as usize);
        // The recheck goes first only when this round can still try another
        // eligible account after it: a usage-limit rejection then fails over
        // before anything reaches the caller, exactly as routing does.
        let trial = trial.filter(|_| limit >= 2).map(|index| {
            let model = &models[index];
            state.rechecks.remove(&model.account);
            state.demand.remove(&model.account);
            state.trials.insert(model.account.clone(), request.now_ms.saturating_add(TRIAL_ADMIT_MS));
            RouteCandidate {
                requested_model: request.model.into(),
                account: model.account.clone(),
                upstream_model: model.upstream_model.clone(),
                channel: model.channel.clone(),
                reason: ReasonCode::QuotaRecheck,
            }
        });
        Ok(trial.into_iter().chain(choices
            .into_iter()
            .take(limit)
            .enumerate()
            .map(|(position, choice)| {
                let model = &models[choice.index];
                RouteCandidate {
                    requested_model: request.model.into(),
                    account: model.account.clone(),
                    upstream_model: model.upstream_model.clone(),
                    channel: model.channel.clone(),
                    reason: if position == 0 {
                        affinity
                            .as_ref()
                            .map(|(_, reason)| reason.clone())
                            .or_else(|| failure.clone())
                            .unwrap_or({
                                if model.prefix_pinned {
                                    ReasonCode::PrefixPinned
                                } else {
                                    ReasonCode::ColdPick(config.mode)
                                }
                            })
                    } else if model.prefix_pinned {
                        ReasonCode::PrefixPinned
                    } else {
                        ReasonCode::ColdPick(config.mode)
                    },
                }
            }))
            .collect())
    }
    fn admit_config(
        &self,
        pinned: &RouterConfig,
        candidate: &RouteCandidate,
    ) -> Result<ConcurrencyPermit, Busy> {
        let now = self.clock.now_ms();
        let mut windows = self
            .quota
            .windows(&candidate.account, now)
            .map_err(|_| Busy)?;
        let retired = self.quota.recovery_retirements(&candidate.account);
        let unified = self.quota.unified(&candidate.account, now);
        let mut state = self.state.lock();
        Self::apply_retirements(&mut state, &candidate.account, retired);
        let config = self.config.load();
        let matches = |model: &&RouteModel| {
            model.account == candidate.account
                && model.upstream_model == candidate.upstream_model
                && model.channel == candidate.channel
        };
        let Some(original) = pinned
            .models
            .get(&candidate.requested_model)
            .and_then(|models| models.iter().find(matches))
        else {
            return Err(Busy);
        };
        let Some(model) = config
            .models
            .get(&candidate.requested_model)
            .and_then(|models| models.iter().find(matches))
        else {
            return Err(Busy);
        };
        let rule = config.account_rule(&candidate.account);
        if !rule.enabled || rule.weight == 0 || model.capabilities != original.capabilities {
            return Err(Busy);
        }
        Self::merge_passive(&state, model, &mut windows, now);
        windows.retain(|window| crate::quota::applies_to_model(model.family, &model.upstream_model, &window.window));
        let mut blocking = [("", CooldownScope::Administrative), ("", CooldownScope::Credential),
            (candidate.upstream_model.as_str(), CooldownScope::Administrative), (candidate.upstream_model.as_str(), CooldownScope::Credential)]
            .into_iter()
            .filter_map(|(model, scope)| state.cooldowns.get(&(candidate.account.clone(), model.into(), scope)))
            .filter(|entry| entry.until_ms > now && self.binding_current(entry) && !entry.renewed(model, &windows, unified))
            .peekable();
        // Only a planned recheck passes a usage-limit cooldown, exactly once.
        let cooling = blocking.peek().is_some();
        let trial = cooling && blocking.all(usage_limit)
            && candidate.reason == ReasonCode::QuotaRecheck
            && state.trials.get(&candidate.account).is_some_and(|until| *until > now);
        if state.persistence_failed || (cooling && !trial) {
            return Err(Busy);
        }
        if trial {
            state.trials.remove(&candidate.account);
        }
        let limited = quota_metrics(&mut state, &candidate.account, &windows, now, false).2;
        // Included Codex allowance is not the paid-credit funding limit. Apply
        // the same eligibility rule as planning; upstream cooldowns above win.
        if !trial && limited.is_some() && !provider_admits(model, unified, &windows)
            && !(model.family == crate::provider::ProviderFamily::OpenAi
                && model.channel == Channel::Subscription)
        {
            return Err(Busy);
        }
        fn tightest(a: Option<u32>, b: Option<u32>) -> Option<u32> {
            match (a, b) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        }
        let mut permit = self.concurrency.admit(
            &candidate.account,
            &candidate.upstream_model,
            tightest(
                rule.max_concurrent,
                pinned.account_rule(&candidate.account).max_concurrent,
            ),
            tightest(model.max_concurrent, original.max_concurrent),
        )?;
        permit.quota_recheck = trial;
        Ok(permit)
    }
    fn dispatch_config(&self, pinned: &RouterConfig, candidate: &RouteCandidate, permit: &super::DispatchPermit) -> bool {
        if permit.account != candidate.account { return false; }
        let now = self.clock.now_ms();
        let Ok(mut windows) = self.quota.windows(&candidate.account, now) else { return false };
        let unified = self.quota.unified(&candidate.account, now);
        let retired = self.quota.recovery_retirements(&candidate.account);
        let mut state = self.state.lock();
        if state.persistence_failed { return false; }
        let config = self.config.load();
        let rule = config.account_rule(&candidate.account);
        if !rule.enabled || rule.weight == 0 { return false; }
        let matches = |model: &&RouteModel| model.account == candidate.account
            && model.upstream_model == candidate.upstream_model && model.channel == candidate.channel;
        let Some(model) = config.models.get(&candidate.requested_model).and_then(|models| models.iter().find(matches)) else { return false };
        let Some(original) = pinned.models.get(&candidate.requested_model).and_then(|models| models.iter().find(matches)) else { return false };
        if model.capabilities != original.capabilities { return false; }
        Self::apply_retirements(&mut state, &candidate.account, retired);
        Self::merge_passive(&state, model, &mut windows, now);
        windows.retain(|window| crate::quota::applies_to_model(model.family, &model.upstream_model, &window.window));
        for (key, scope) in [("", CooldownScope::Administrative), ("", CooldownScope::Credential),
            (candidate.upstream_model.as_str(), CooldownScope::Administrative), (candidate.upstream_model.as_str(), CooldownScope::Credential)] {
            let Some(entry) = state.cooldowns.get(&(candidate.account.clone(), key.into(), scope)) else { continue };
            if entry.until_ms <= now || !self.binding_current(entry) || entry.renewed(model, &windows, unified) { continue; }
            use crate::canonical::ErrorClass;
            match entry.class {
                ErrorClass::QuotaExhausted { .. } if !permit.quota_recheck => return false,
                ErrorClass::AuthExpired | ErrorClass::AuthRevoked | ErrorClass::Forbidden => return false,
                ErrorClass::Transient if matches!(entry.binding, cooldown::CooldownBinding::Credential(_)) => return false,
                // Native retry owns transient/rate/overload spacing within this
                // admitted attempt. Do not count its own cooldown or slot twice.
                _ => {}
            }
        }
        permit.quota_recheck
            || model.family == crate::provider::ProviderFamily::OpenAi && model.channel == Channel::Subscription
            || provider_admits(model, unified, &windows)
            || quota_metrics(&mut state, &candidate.account, &windows, now, false).2.is_none()
    }
    fn observe_config(
        &self,
        config: &RouterConfig,
        candidate: &RouteCandidate,
        observation: &AttemptObservation,
    ) {
        if let AttemptResult::CredentialFailed { generation, .. } = &observation.result
            && !self.access.read().as_ref().is_some_and(|access| access.current_generation(&candidate.account) == Some(*generation))
        {
            return;
        }
        // Persist the quota observation before taking the scheduling lock: an
        // unchanged observation is memory-only, and a changed one waits for
        // the writer, which must never block plan/admit (PERFORMANCE.md §3).
        let quota_failed = observation.quota.as_ref().is_some_and(|quota| {
            self.quota.observe(&candidate.account, quota.clone()).is_err()
        });
        // Cooldown writes are enqueued under the lock, so their writer order
        // matches the memory order, and awaited after it is released.
        let retired = self.quota.recovery_retirements(&candidate.account);
        let mut durable: Vec<cooldown::Pending> = Vec::new();
        let mut durable_save: Option<cooldown::PendingSave> = None;
        let mut state = self.state.lock();
        // Quota persistence may have waited while a replacement's observation
        // published its own cooldown. Do not let stale evidence overwrite that
        // live entry with an inert old binding, even if its DB write is fenced.
        if let AttemptResult::CredentialFailed { generation, .. } = &observation.result
            && !self.access.read().as_ref().is_some_and(|access| access.current_generation(&candidate.account) == Some(*generation))
        {
            return;
        }
        Self::apply_retirements(&mut state, &candidate.account, retired);
        let key = (candidate.account.clone(), candidate.upstream_model.clone());
        if quota_failed {
            state.persistence_failed = true;
        }
        if let Some(quota) = &observation.quota {
            if state
                .passive
                .get(&candidate.account)
                .is_none_or(|old| old.observed_ms <= quota.observed_ms)
            {
                state
                    .passive
                    .insert(candidate.account.clone(), quota.clone());
            }
            quota_metrics(
                &mut state,
                &candidate.account,
                &signals::passive(quota, observation.now_ms),
                observation.now_ms,
                false,
            );
        }
        match &observation.result {
            AttemptResult::Succeeded => {
                let started_ms = observation.latency_ms.map(|latency| {
                    observation.now_ms.saturating_sub(i64::try_from(latency).unwrap_or(i64::MAX))
                });
                // Success retires renewed model quota only when this attempt
                // started after the rejection; a newer concurrent failure wins.
                let mut cooldown_key = (key.0.clone(), key.1.clone(), CooldownScope::Administrative);
                for scope in [CooldownScope::Administrative, CooldownScope::Credential] {
                    cooldown_key.2 = scope;
                    if state.cooldowns.get(&cooldown_key).is_some_and(|entry| {
                        (scope == CooldownScope::Administrative && entry.until_ms <= observation.now_ms)
                            || (matches!(entry.class, crate::canonical::ErrorClass::QuotaExhausted {
                                scope: crate::canonical::QuotaScope::Model, ..
                            }) && started_ms.is_some_and(|started| entry.observed_ms < started))
                    }) {
                        durable.push(self.durable.clear_ordered(&candidate.account, &candidate.upstream_model, scope));
                        state.cooldowns.remove(&cooldown_key);
                    }
                }
                // Likewise, a confirmed renewed credential allowance must not
                // become blocked again when the admission evidence goes stale.
                for scope in [CooldownScope::Administrative, CooldownScope::Credential] {
                    let credential = (candidate.account.clone(), String::new(), scope);
                    if state.cooldowns.get(&credential).is_some_and(|entry| {
                        matches!(entry.class, crate::canonical::ErrorClass::QuotaExhausted {
                            scope: crate::canonical::QuotaScope::Credential,
                            ..
                        }) && started_ms.is_some_and(|started| entry.observed_ms < started)
                    }) {
                        durable.push(self.durable.clear_ordered(&candidate.account, "", scope));
                        state.cooldowns.remove(&credential);
                    }
                }
                if config.affinity.enabled
                    && let Some(affinity) = &observation.affinity
                {
                    for (selector, models) in &config.models {
                        if models.iter().any(|model| {
                            model.account == candidate.account
                                && model.upstream_model == candidate.upstream_model
                        }) {
                            state.affinity.insert(
                                (affinity.clone(), selector.clone()),
                                Binding {
                                    account: candidate.account.clone(),
                                    until_ms: observation
                                        .now_ms
                                        .saturating_add(config.affinity.ttl_ms),
                                },
                            );
                        }
                    }
                }
            }
            AttemptResult::Failed { class, retry_after_ms }
            | AttemptResult::QuotaFailed { class, retry_after_ms, .. }
            | AttemptResult::CredentialFailed { class, retry_after_ms, .. } => {
                let binding = match &observation.result {
                    AttemptResult::CredentialFailed { generation, .. } => cooldown::CooldownBinding::Credential(*generation),
                    _ => cooldown::CooldownBinding::Administrative,
                };
                let credential = matches!(
                    class,
                    crate::canonical::ErrorClass::QuotaExhausted {
                        scope: crate::canonical::QuotaScope::Credential,
                        ..
                    } | crate::canonical::ErrorClass::AuthExpired
                        | crate::canonical::ErrorClass::AuthRevoked
                        | crate::canonical::ErrorClass::Forbidden
                );
                let key = (
                    candidate.account.clone(),
                    if credential {
                        String::new()
                    } else {
                        candidate.upstream_model.clone()
                    },
                    binding.scope(),
                );
                let pending_write = if matches!(class, crate::canonical::ErrorClass::QuotaExhausted { .. }) {
                    let Some(next) = state.next_quota_write.checked_add(1) else {
                        state.persistence_failed = true;
                        return;
                    };
                    state.next_quota_write = next;
                    next
                } else { 0 };
                let previous = state.cooldowns.get(&key).filter(|entry| entry.binding == binding);
                let failures = previous.map_or(0, |entry| entry.failures);
                if let Some((_, until_ms)) =
                    cooldown::deadline(class, *retry_after_ms, failures, observation.now_ms)
                {
                    let until_ms = previous.map_or(until_ms, |entry| entry.until_ms.max(until_ms));
                    // A follow-up rejection without a reported reset keeps the
                    // reset that still bounds this cooldown, so evidence that
                    // the allowance renewed can still lift it.
                    let class = match (*class, previous.map(|entry| (entry.until_ms, entry.class))) {
                        (
                            crate::canonical::ErrorClass::QuotaExhausted { scope, resets_ms: None },
                            Some((previous_until, crate::canonical::ErrorClass::QuotaExhausted { resets_ms: Some(reset), .. })),
                        ) if previous_until == until_ms => {
                            crate::canonical::ErrorClass::QuotaExhausted { scope, resets_ms: Some(reset) }
                        }
                        (class, _) => class,
                    };
                    let entry = Cooldown {
                        account: candidate.account.clone(),
                        model: key.1.clone(),
                        until_ms,
                        failures: failures.saturating_add(1),
                        class,
                        binding,
                        quota: matches!(class, crate::canonical::ErrorClass::QuotaExhausted { .. }).then(|| {
                            cooldown::QuotaFailure {
                                pending_write,
                                // Included renewal retires an ambiguous row, so a
                                // known paid cause, new or live, must survive a merge.
                                funding: if matches!(&observation.result, AttemptResult::QuotaFailed {
                                    funding: crate::quota::QuotaFunding::PaidCredits, .. })
                                    || previous.filter(|entry| entry.until_ms > observation.now_ms).and_then(|entry| entry.quota)
                                        .is_some_and(|quota| quota.funding == crate::quota::QuotaFunding::PaidCredits)
                                { crate::quota::QuotaFunding::PaidCredits } else { crate::quota::QuotaFunding::Unknown },
                                // Receipt time also fences delayed older failures and clock rollback.
                                failed_ms: self.clock.now_ms().max(observation.now_ms)
                                    .max(retired.all_before_ms)
                                    .max(retired.paid_before_ms)
                                    .max(previous.and_then(|entry| entry.quota).map_or(0, |quota| quota.failed_ms)),
                            }
                        }),
                        observed_ms: observation.now_ms,
                    };
                    durable_save = Some(self.durable.save_ordered(&entry, self.access.read().clone()));
                    state.cooldowns.insert(key, entry);
                }
            }
            AttemptResult::Cancelled => {}
        }
        if let Some(ttft) = observation.ttft_ms {
            let mean = if state.latency.is_empty() {
                ttft as f64
            } else {
                state.latency.values().map(|entry| entry.value).sum::<f64>()
                    / state.latency.len() as f64
            };
            state
                .latency
                .entry(key)
                .and_modify(|entry| entry.observe(ttft, observation.now_ms, mean))
                .or_insert(Latency {
                    value: ttft as f64,
                    observed_ms: observation.now_ms,
                });
        }
        drop(state);
        if let Some(wait) = durable_save {
            match wait() {
                Ok(Some(committed)) => {
                    if let Some(mut quota) = committed.quota {
                        let key = (committed.account, committed.model, committed.binding.scope());
                        let mut state = self.state.lock();
                        if let Some(live) = state.cooldowns.get_mut(&key)
                            && live.quota.is_some_and(|live| live.pending_write == quota.pending_write)
                        {
                            // Only this exact write may replace its pending
                            // receipt; a newer concurrent failure owns its own
                            // ticket and cannot be overwritten by an old ack.
                            quota.pending_write = 0;
                            live.quota = Some(quota);
                        }
                    }
                }
                Ok(None) => {}
                Err(_) => self.state.lock().persistence_failed = true,
            }
        }
        // Await every ordered write; a dropped wait may let the writer skip it.
        let mut failed = false;
        for wait in durable {
            failed |= wait().is_err();
        }
        if failed {
            self.state.lock().persistence_failed = true;
        }
    }
}

impl PolicyRouter {
    fn apply_retirements(state: &mut State, account: &AccountId, retired: crate::quota::RecoveryRetirements) {
        // Exactly two account-wide keys; no broad cooldown scan on hot paths.
        for scope in [CooldownScope::Administrative, CooldownScope::Credential] {
            let key = (account.clone(), String::new(), scope);
            if state.cooldowns.get(&key).is_some_and(|entry| entry.retired(retired)) {
                state.cooldowns.remove(&key);
            }
        }
    }
    /// Merges this account's passive response windows into its published ones.
    fn merge_passive(state: &State, model: &RouteModel, windows: &mut Vec<QuotaSignal>, now: i64) {
        let Some(observation) = state.passive.get(&model.account) else { return };
        // Published Claude windows already apply the newest-reading
        // rule: a window this older response reported but a newer one
        // (from any fleet machine) does not is gone, not missing.
        let superseded = model.family == crate::provider::ProviderFamily::Anthropic
            && windows.iter().any(|window| window.observed_ms > observation.observed_ms);
        for signal in signals::passive(observation, now) {
            if let Some(existing) = windows
                .iter_mut()
                .find(|value| crate::quota::window_key(model.family, &value.window) == crate::quota::window_key(model.family, &signal.window))
            {
                if signal.observed_ms >= existing.observed_ms {
                    *existing = signal;
                }
            } else if !superseded {
                windows.push(signal);
            }
        }
    }
    /// The planning checks for one account, read back for an error message.
    fn blocked_config(&self, config: &RouterConfig, account: &AccountId, upstream_model: &str, needs: &CapabilityNeeds, now: i64)
        -> Option<crate::canonical::AccountBlockCause>
    {
        use crate::canonical::{AccountBlockCause, ErrorClass};
        let rule = config.account_rule(account);
        if !rule.enabled {
            return Some(AccountBlockCause::TurnedOff);
        }
        if rule.weight == 0 {
            return Some(AccountBlockCause::Unavailable { reason: "its routing weight is 0".into() });
        }
        let model = config.models.values().flatten()
            .find(|model| &model.account == account && model.upstream_model == upstream_model)?;
        if let Err(feature) = Self::allowed(model, needs) {
            return Some(AccountBlockCause::Unsupported { feature: feature.into() });
        }
        let mut windows = self.quota.windows(account, now).ok()?;
        let unified = self.quota.unified(account, now);
        let retired = self.quota.recovery_retirements(account);
        let mut state = self.state.lock();
        Self::apply_retirements(&mut state, account, retired);
        Self::merge_passive(&state, model, &mut windows, now);
        windows.retain(|window| crate::quota::applies_to_model(model.family, &model.upstream_model, &window.window));
        let live: Vec<Cooldown> = [("", CooldownScope::Administrative), ("", CooldownScope::Credential),
            (upstream_model, CooldownScope::Administrative), (upstream_model, CooldownScope::Credential)]
            .into_iter()
            .filter_map(|(key, scope)| state.cooldowns.get(&(account.clone(), key.into(), scope)))
            .filter(|entry| entry.until_ms > now && self.binding_current(entry) && !entry.renewed(model, &windows, unified))
            .cloned()
            .collect();
        if let Some(entry) = live.iter().filter(|entry| matches!(entry.class, ErrorClass::QuotaExhausted { .. })).max_by_key(|entry| entry.until_ms) {
            return Some(AccountBlockCause::UsageLimit { resets_ms: Some(entry.until_ms) });
        }
        if live.iter().any(|entry| matches!(entry.class, ErrorClass::AuthExpired | ErrorClass::AuthRevoked | ErrorClass::Forbidden)) {
            return Some(AccountBlockCause::Credential);
        }
        // Only the executor's refresh pause binds a transient failure to a
        // credential generation (AwaitingRefresh preflight).
        if live.iter().any(|entry| entry.class == ErrorClass::Transient && matches!(entry.binding, cooldown::CooldownBinding::Credential(_))) {
            return Some(AccountBlockCause::AwaitingRefresh);
        }
        if let Some(until_ms) = live.iter().map(|entry| entry.until_ms).max() {
            return Some(AccountBlockCause::Cooling { until_ms });
        }
        let limited = quota_metrics(&mut state, account, &windows, now, false).2;
        if !(model.family == crate::provider::ProviderFamily::OpenAi && model.channel == Channel::Subscription)
            && !provider_admits(model, unified, &windows)
            && let Some(resets_ms) = limited
        {
            return Some(AccountBlockCause::UsageLimit { resets_ms });
        }
        drop(state);
        (!self.concurrency.available(account, upstream_model, rule.max_concurrent, model.max_concurrent))
            .then_some(AccountBlockCause::Busy)
    }
}

impl Router for PolicyRouter {
    fn bind_credentials(&self, access: Arc<dyn crate::auth::AccessProvider>) {
        *self.access.write() = Some(access);
    }
    fn plan(&self, request: &RouteRequest<'_>) -> Result<Vec<RouteCandidate>, RouteError> {
        self.plan_config(&self.config.load(), request, true)
    }
    fn predict(&self, request: &RouteRequest<'_>) -> Option<RouteCandidate> {
        self.plan_config(&self.config.load(), request, false).ok()?.into_iter().next()
    }
    fn admit(&self, candidate: &RouteCandidate) -> Result<ConcurrencyPermit, Busy> {
        self.admit_config(&self.config.load(), candidate)
    }
    fn dispatch_allowed(&self, candidate: &RouteCandidate, permit: &ConcurrencyPermit) -> bool {
        self.dispatch_config(&self.config.load(), candidate, &permit.dispatch_view())
    }
    fn dispatch_check(self: Arc<Self>, candidate: RouteCandidate, permit: &ConcurrencyPermit) -> crate::auth::RejectionCheck {
        let permit = permit.dispatch_view();
        Arc::new(move || self.dispatch_config(&self.config.load(), &candidate, &permit))
    }
    fn observe(&self, candidate: &RouteCandidate, observation: &AttemptObservation) {
        self.observe_config(&self.config.load(), candidate, observation)
    }
    fn blocked(&self, account: &AccountId, upstream_model: &str, needs: &CapabilityNeeds, now_ms: i64) -> Option<crate::canonical::AccountBlockCause> {
        self.blocked_config(&self.config.load(), account, upstream_model, needs, now_ms)
    }
}
struct PinnedRouter {
    router: Arc<PolicyRouter>,
    config: Arc<RouterConfig>,
}
impl Router for PinnedRouter {
    fn bind_credentials(&self, access: Arc<dyn crate::auth::AccessProvider>) {
        self.router.bind_credentials(access);
    }
    fn plan(&self, request: &RouteRequest<'_>) -> Result<Vec<RouteCandidate>, RouteError> {
        self.router.plan_config(&self.config, request, true)
    }
    fn predict(&self, request: &RouteRequest<'_>) -> Option<RouteCandidate> {
        self.router.plan_config(&self.config, request, false).ok()?.into_iter().next()
    }
    fn admit(&self, candidate: &RouteCandidate) -> Result<ConcurrencyPermit, Busy> {
        self.router.admit_config(&self.config, candidate)
    }
    fn dispatch_allowed(&self, candidate: &RouteCandidate, permit: &ConcurrencyPermit) -> bool {
        self.router.dispatch_config(&self.config, candidate, &permit.dispatch_view())
    }
    fn dispatch_check(self: Arc<Self>, candidate: RouteCandidate, permit: &ConcurrencyPermit) -> crate::auth::RejectionCheck {
        let permit = permit.dispatch_view();
        Arc::new(move || self.router.dispatch_config(&self.config, &candidate, &permit))
    }
    fn observe(&self, candidate: &RouteCandidate, observation: &AttemptObservation) {
        self.router
            .observe_config(&self.config, candidate, observation)
    }
    fn blocked(&self, account: &AccountId, upstream_model: &str, needs: &CapabilityNeeds, now_ms: i64) -> Option<crate::canonical::AccountBlockCause> {
        self.router.blocked_config(&self.config, account, upstream_model, needs, now_ms)
    }
}
