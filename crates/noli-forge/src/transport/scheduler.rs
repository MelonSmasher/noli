use std::collections::{BTreeMap, btree_map::Entry};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use reqwest::header::HeaderMap;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{Priority, TransportConfig, cancelled};
use crate::ForgeError;

#[derive(Debug, Clone, Copy)]
pub(super) enum BudgetKind {
    Rest,
    Search,
    Graphql,
}

impl BudgetKind {
    fn index(self) -> usize {
        match self {
            Self::Rest => 0,
            Self::Search => 1,
            Self::Graphql => 2,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Window {
    remaining: u32,
    limit: u32,
    reset: Instant,
}

/// Identical queued requests share one counter. Cost participates in the key so
/// a cheap admissible query is not hidden behind an expensive blocked query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Admission {
    priority: usize,
    kind: usize,
    cost: u32,
    mutation: bool,
}

impl Admission {
    fn reserve(self, config: &TransportConfig) -> u32 {
        if self.priority == Priority::Interactive.index() {
            0
        } else {
            config.interactive_reserve
        }
    }

    fn remote_ready(self, state: &State, config: &TransportConfig) -> bool {
        state.remote[self.kind].is_none_or(|window| {
            let reserve = self.reserve(config).min((window.limit / 5).max(1));
            window.remaining >= self.cost.saturating_add(reserve)
        })
    }

    fn mutation_ready(self, state: &State, now: Instant) -> bool {
        !self.mutation || (!state.mutation_active && now >= state.next_mutation)
    }

    /// Timed blockers only: occupied slots/claims have no predicted release.
    fn timer_delay(self, state: &State, config: &TransportConfig, now: Instant) -> Duration {
        let mut delay = state.blocked_until.saturating_duration_since(now);
        if state.local.reset > now && state.local.remaining <= self.reserve(config) {
            delay = delay.max(state.local.reset.saturating_duration_since(now));
        }
        if let Some(window) = state.remote[self.kind]
            && window.reset > now && !self.remote_ready(state, config)
        {
            delay = delay.max(window.reset.saturating_duration_since(now));
        }
        if self.mutation && !state.mutation_active {
            delay = delay.max(state.next_mutation.saturating_duration_since(now));
        }
        delay
    }

    fn admissible(self, state: &State, config: &TransportConfig, now: Instant) -> bool {
        now >= state.blocked_until
            && state.local.remaining > self.reserve(config)
            && self.remote_ready(state, config)
            && state.active
                < config.concurrent_requests
                    - usize::from(self.priority != Priority::Interactive.index())
            && self.mutation_ready(state, now)
    }
}

#[derive(Debug)]
struct State {
    local: Window,
    remote: [Option<Window>; 3],
    blocked_until: Instant,
    next_mutation: Instant,
    active: usize,
    mutation_active: bool,
    waiters: BTreeMap<Admission, usize>,
    sequence: u64,
}

impl State {
    fn remove_waiter(&mut self, admission: Admission) {
        if let Entry::Occupied(mut entry) = self.waiters.entry(admission) {
            if *entry.get() == 1 {
                entry.remove();
            } else {
                *entry.get_mut() -= 1;
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct Scheduler {
    config: Arc<TransportConfig>,
    state: Mutex<State>,
    changed: Notify,
}

impl Scheduler {
    pub fn new(config: Arc<TransportConfig>, jitter_seed: u64) -> Self {
        let now = Instant::now();
        Self {
            state: Mutex::new(State {
                local: Window {
                    remaining: config.requests_per_window,
                    limit: config.requests_per_window,
                    reset: now + config.budget_window,
                },
                remote: [None; 3],
                blocked_until: now,
                next_mutation: now,
                active: 0,
                mutation_active: false,
                waiters: BTreeMap::new(),
                sequence: jitter_seed,
            }),
            config,
            changed: Notify::new(),
        }
    }

    /// Local headroom is available even when providers send no rate headers.
    pub fn headroom(&self) -> Vec<super::RateHeadroom> {
        let now = Instant::now();
        let state = self.state.lock();
        let local = if state.local.reset > now { state.local } else {
            Window {
                remaining: self.config.requests_per_window,
                limit: self.config.requests_per_window,
                // Admission starts the next window; diagnostics do not move it.
                reset: state.local.reset,
            }
        };
        let mut windows = Vec::with_capacity(4);
        windows.push(super::RateHeadroom {
            budget: "local", remaining: local.remaining, limit: local.limit,
            reset_in: local.reset.saturating_duration_since(now),
        });
        windows.extend([("rest", 0), ("search", 1), ("graphql", 2)].into_iter().filter_map(|(budget, index)| {
            state.remote[index].filter(|window| window.reset > now).map(|window| super::RateHeadroom {
                budget, remaining: window.remaining, limit: window.limit,
                reset_in: window.reset.saturating_duration_since(now),
            })
        }));
        windows
    }

    pub fn pressure(&self) -> super::LocalPressure {
        let now = Instant::now();
        let state = self.state.lock();
        super::LocalPressure {
            active_requests: state.active,
            queued_requests: state.waiters.values().copied().sum(),
            mutation_active: state.mutation_active,
            interactive_reserve: self.config.interactive_reserve,
            backoff_in: state.blocked_until.saturating_duration_since(now),
            mutation_ready_in: state.next_mutation.saturating_duration_since(now),
        }
    }

    pub fn admission_deadline(&self, priority: Priority, mutation: bool, kind: BudgetKind, cost: u32) -> ForgeError {
        let now = Instant::now();
        let state = self.state.lock();
        let admission = Admission { priority: if mutation { Priority::Mutation.index() } else { priority.index() }, kind: kind.index(), cost, mutation };
        let remaining = if state.local.reset > now { state.local.remaining } else { self.config.requests_per_window };
        let reset = state.local.reset.saturating_duration_since(now);
        let provider_reset = state.remote[kind.index()].filter(|window| window.reset > now)
            .map(|window| window.reset.saturating_duration_since(now)).unwrap_or_default();
        // These are actual blocking timers, not guesses about when occupied
        // slots or the serialized mutation claim will become available.
        let delay = admission.timer_delay(&state, &self.config, now);
        ForgeError::RateLimited {
            message: format!(
                "Forge request deadline expired waiting for actor admission; local remaining={remaining}, reserve={}, local reset in {} ms, provider reset within {} ms, backoff remaining {} ms, active={}, queued={}. Nothing was sent by this attempt.",
                self.config.interactive_reserve, retry_after_ms(reset), retry_after_ms(provider_reset),
                retry_after_ms(state.blocked_until.saturating_duration_since(now)), state.active,
                state.waiters.values().copied().sum::<usize>(),
            ),
            retry_after_ms: (!delay.is_zero()).then(|| retry_after_ms(delay)),
        }
    }

    pub fn retry_delay(&self, priority: Priority, mutation: bool, kind: BudgetKind, cost: u32) -> Duration {
        let now = Instant::now();
        let state = self.state.lock();
        Admission { priority: if mutation { Priority::Mutation.index() } else { priority.index() }, kind: kind.index(), cost, mutation }
            .timer_delay(&state, &self.config, now)
    }

    pub async fn acquire(
        self: &Arc<Self>,
        priority: Priority,
        mutation: bool,
        kind: BudgetKind,
        cost: u32,
        cancel: &CancellationToken,
    ) -> Result<Permit, ForgeError> {
        let admission = Admission {
            priority: if mutation {
                Priority::Mutation.index()
            } else {
                priority.index()
            },
            kind: kind.index(),
            cost,
            mutation,
        };
        // The uncontended path allocates no waiter entry.
        let mut waiting = Waiting {
            scheduler: self.clone(),
            admission,
            registered: false,
        };
        loop {
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let wake = {
                let now = Instant::now();
                let mut state = self.state.lock();
                if now >= state.local.reset {
                    state.local = Window {
                        remaining: self.config.requests_per_window,
                        limit: self.config.requests_per_window,
                        reset: now + self.config.budget_window,
                    };
                }
                for remote in &mut state.remote {
                    if remote.as_ref().is_some_and(|window| now >= window.reset) {
                        // Only the provider knows the next fixed-window boundary.
                        *remote = None;
                    }
                }
                let higher_ready = state
                    .waiters
                    .keys()
                    .take_while(|queued| queued.priority < admission.priority)
                    .any(|queued| queued.admissible(&state, &self.config, now));
                if admission.admissible(&state, &self.config, now) && !higher_ready {
                    state.local.remaining -= 1;
                    if let Some(window) = &mut state.remote[admission.kind] {
                        window.remaining = window.remaining.saturating_sub(cost);
                    }
                    state.active += 1;
                    state.mutation_active |= mutation;
                    let removed_waiter = waiting.registered;
                    if removed_waiter {
                        state.remove_waiter(admission);
                    }
                    state.sequence = state.sequence.wrapping_add(1);
                    waiting.registered = false;
                    drop(state);
                    // Removing an admitted high-priority waiter can make a
                    // lower-priority request eligible on another free lane.
                    if removed_waiter {
                        self.changed.notify_waiters();
                    }
                    return Ok(Permit {
                        scheduler: self.clone(),
                        mutation,
                    });
                }
                if !waiting.registered {
                    *state.waiters.entry(admission).or_default() += 1;
                    waiting.registered = true;
                }
                let mut wake = None;
                let mut consider = |deadline: Instant| {
                    if deadline > now {
                        wake = Some(wake.map_or(deadline, |old: Instant| old.min(deadline)));
                    }
                };
                consider(state.blocked_until);
                if state.local.remaining <= admission.reserve(&self.config) {
                    consider(state.local.reset);
                }
                if !admission.remote_ready(&state, &self.config)
                    && let Some(window) = state.remote[admission.kind]
                {
                    consider(window.reset);
                }
                if mutation && !state.mutation_active {
                    consider(state.next_mutation);
                }
                wake
            };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = notified => {},
                _ = async {
                    if let Some(wake) = wake { tokio::time::sleep_until(wake).await; }
                    else { std::future::pending::<()>().await; }
                } => {},
            }
        }
    }

    /// Provider headers update the shared actor budget, including 304 responses.
    pub fn observe_headers(&self, kind: BudgetKind, headers: &HeaderMap) {
        let kind = match text(headers, "x-ratelimit-resource") {
            Some("graphql") => BudgetKind::Graphql,
            Some("search") => BudgetKind::Search,
            _ => kind,
        };
        let number = |first, second| {
            text(headers, first)
                .or_else(|| text(headers, second))
                .and_then(|v| v.parse::<u32>().ok())
        };
        let remaining = number("x-ratelimit-remaining", "ratelimit-remaining");
        let limit = number("x-ratelimit-limit", "ratelimit-limit");
        let reset = text(headers, "x-ratelimit-reset")
            .or_else(|| text(headers, "ratelimit-reset"))
            .and_then(|v| v.parse::<u64>().ok())
            .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
            .map(wall_deadline);
        if let Some(remaining) = remaining {
            self.observe(
                kind,
                remaining,
                limit.unwrap_or(remaining.max(1)),
                reset.unwrap_or_else(|| Instant::now() + self.config.budget_window),
            );
        }
    }

    pub fn observe_graphql(
        &self,
        cost: u32,
        remaining: Option<u32>,
        limit: Option<u32>,
        reset_at: Option<&str>,
        estimated: u32,
    ) {
        let reset = reset_at
            .and_then(|v| v.parse::<jiff::Timestamp>().ok())
            .and_then(|v| u64::try_from(v.as_second()).ok())
            .and_then(|v| UNIX_EPOCH.checked_add(Duration::from_secs(v)))
            .map(wall_deadline);
        if let Some(remaining) = remaining {
            self.observe(
                BudgetKind::Graphql,
                remaining,
                limit.unwrap_or(remaining.max(cost)),
                reset.unwrap_or_else(|| Instant::now() + self.config.budget_window),
            );
        } else if cost > estimated {
            let mut state = self.state.lock();
            if let Some(window) = &mut state.remote[BudgetKind::Graphql.index()] {
                window.remaining = window.remaining.saturating_sub(cost - estimated);
            }
        }
    }

    fn observe(&self, kind: BudgetKind, remaining: u32, limit: u32, reset: Instant) {
        let mut state = self.state.lock();
        let old = state.remote[kind.index()];
        // Concurrent replies can arrive out of order. A larger remaining value
        // never restores permits within the same provider window.
        let remaining = old
            .filter(|old| old.reset > Instant::now())
            .map_or(remaining, |old| old.remaining.min(remaining));
        state.remote[kind.index()] = Some(Window {
            remaining,
            limit,
            reset,
        });
        drop(state);
        self.changed.notify_waiters();
    }

    pub fn backoff(&self, headers: &HeaderMap, attempt: usize, secondary: bool) -> Duration {
        let now = Instant::now();
        let retry = retry_after(headers);
        let reset = text(headers, "x-ratelimit-reset")
            .or_else(|| text(headers, "ratelimit-reset"))
            .and_then(|value| value.parse::<u64>().ok())
            .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
            .map(|time| wall_deadline(time).saturating_duration_since(now));
        let base = if secondary {
            self.config.secondary_backoff
        } else {
            Duration::from_secs(1)
        };
        let mut state = self.state.lock();
        // Per-scope bounded jitter avoids synchronized actors and RNG work on
        // each request. One seed is drawn when the registry creates a scope.
        let jitter = Duration::from_millis(
            state
                .sequence
                .wrapping_mul(37)
                .wrapping_add(attempt as u64 * 17)
                % 101,
        );
        let delay = retry
            .or(if secondary { None } else { reset })
            .unwrap_or_else(|| base.saturating_mul(1 << attempt.min(5)))
            .saturating_add(jitter);
        let delay = delay.min(Duration::from_secs(86400));
        state.blocked_until = state.blocked_until.max(now + delay);
        let delay = state.blocked_until.saturating_duration_since(now);
        drop(state);
        self.changed.notify_waiters();
        delay
    }
}

pub(super) fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = text(headers, "retry-after")?;
    value
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
        .or_else(|| {
            httpdate::parse_http_date(value)
                .ok()
                .map(|time| time.duration_since(SystemTime::now()).unwrap_or_default())
        })
}

fn wall_deadline(time: SystemTime) -> Instant {
    Instant::now()
        + time
            .duration_since(SystemTime::now())
            .unwrap_or_default()
            .clamp(Duration::from_millis(1), Duration::from_secs(86400))
}

/// Round up so retry guidance never points before the observed boundary.
pub(super) fn retry_after_ms(delay: Duration) -> u64 {
    u64::try_from(delay.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX)
}

struct Waiting {
    scheduler: Arc<Scheduler>,
    admission: Admission,
    registered: bool,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.registered {
            self.scheduler.state.lock().remove_waiter(self.admission);
            self.scheduler.changed.notify_waiters();
        }
    }
}

pub(super) struct Permit {
    scheduler: Arc<Scheduler>,
    mutation: bool,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.scheduler.state.lock();
        state.active -= 1;
        if self.mutation {
            state.mutation_active = false;
            let jitter = Duration::from_millis(state.sequence.wrapping_mul(37) % 101);
            state.next_mutation = Instant::now() + self.scheduler.config.mutation_spacing + jitter;
        }
        drop(state);
        self.scheduler.changed.notify_waiters();
    }
}
