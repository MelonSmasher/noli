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

    pub(super) fn name(self) -> &'static str {
        BUDGET_NAMES[self.index()]
    }
}

const BUDGET_NAMES: [&str; 3] = ["rest", "search", "graphql"];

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
    /// Agent reads and agent writes may spend the reserve. Writes are already
    /// serialized and spaced, so they cannot drain it; only background watchers
    /// are kept clear of it.
    fn foreground(self) -> bool {
        self.priority != Priority::Watcher.index()
    }

    fn reserve(self, config: &TransportConfig) -> u32 {
        if self.foreground() { 0 } else { config.interactive_reserve }
    }

    /// The observed provider value already includes every settled reply; only
    /// admitted requests still awaiting theirs are subtracted as estimates.
    fn remote_fits(self, state: &State, config: &TransportConfig, in_flight: u32) -> bool {
        state.remote[self.kind].is_none_or(|window| {
            let reserve = self.reserve(config).min((window.limit / 5).max(1));
            window.remaining >= in_flight.saturating_add(self.cost).saturating_add(reserve)
        })
    }

    fn remote_ready(self, state: &State, config: &TransportConfig) -> bool {
        self.remote_fits(state, config, state.in_flight[self.kind])
    }

    /// Blocked even with nothing in flight: only the provider reset helps.
    /// Otherwise a settling reply releases its estimate and wakes waiters.
    fn remote_exhausted(self, state: &State, config: &TransportConfig) -> bool {
        !self.remote_fits(state, config, 0)
    }

    /// One lane always stays free for agent reads, even while a write runs.
    fn lanes(self, config: &TransportConfig) -> usize {
        config.concurrent_requests - usize::from(self.priority != Priority::Interactive.index())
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
            && window.reset > now && self.remote_exhausted(state, config)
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
            && state.active < self.lanes(config)
            && self.mutation_ready(state, now)
    }
}

#[derive(Debug)]
struct State {
    local: Window,
    /// Requests admitted in the current local window, by priority, so status
    /// and errors can say whether agent or background work spent it.
    window_requests: [u32; 3],
    remote: [Option<Window>; 3],
    /// Estimated provider cost of admitted requests whose permit is still held.
    in_flight: [u32; 3],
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

    fn window_requests(&self, now: Instant) -> [u32; 3] {
        if self.local.reset > now { self.window_requests } else { [0; 3] }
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
                window_requests: [0; 3],
                remote: [None; 3],
                in_flight: [0; 3],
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
        windows.extend(BUDGET_NAMES.into_iter().enumerate().filter_map(|(index, budget)| {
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
        let [interactive, mutations, watchers] = state.window_requests(now);
        super::LocalPressure {
            active_requests: state.active,
            queued_requests: state.waiters.values().copied().sum(),
            mutation_active: state.mutation_active,
            interactive_reserve: self.config.interactive_reserve,
            backoff_in: state.blocked_until.saturating_duration_since(now),
            mutation_ready_in: state.next_mutation.saturating_duration_since(now),
            window_interactive: interactive,
            window_mutations: mutations,
            window_watchers: watchers,
        }
    }

    /// Names each budget or claim that kept this request out, so the caller can
    /// tell a spent provider budget from local pacing or background traffic.
    pub fn admission_deadline(&self, priority: Priority, mutation: bool, kind: BudgetKind, cost: u32) -> ForgeError {
        let now = Instant::now();
        let state = self.state.lock();
        let admission = Admission { priority: if mutation { Priority::Mutation.index() } else { priority.index() }, kind: kind.index(), cost, mutation };
        let mut blockers = Vec::new();
        if state.blocked_until > now {
            blockers.push(format!("provider backoff, {} ms left", retry_after_ms(state.blocked_until.saturating_duration_since(now))));
        }
        let reserve = admission.reserve(&self.config);
        if state.local.reset > now && state.local.remaining <= reserve {
            let [interactive, mutations, watchers] = state.window_requests;
            blockers.push(format!(
                "local request window, {} of {} left{}, resets in {} ms (spent by {interactive} agent reads, {mutations} writes, {watchers} background reads)",
                state.local.remaining, state.local.limit,
                if reserve > 0 { format!(" and {reserve} kept for agent requests") } else { String::new() },
                retry_after_ms(state.local.reset.saturating_duration_since(now)),
            ));
        }
        if let Some(window) = state.remote[admission.kind].filter(|window| window.reset > now)
            && !admission.remote_ready(&state, &self.config)
        {
            let wait = if admission.remote_exhausted(&state, &self.config) {
                format!("resets in {} ms", retry_after_ms(window.reset.saturating_duration_since(now)))
            } else {
                "waiting for in-flight replies".into()
            };
            blockers.push(format!(
                "provider {} budget, {} of {} left, {} in flight, needs {cost}, {wait}",
                BUDGET_NAMES[admission.kind], window.remaining, window.limit, state.in_flight[admission.kind],
            ));
        }
        if mutation && state.mutation_active {
            blockers.push("another write in progress".into());
        } else if mutation && state.next_mutation > now {
            blockers.push(format!("write spacing, {} ms left", retry_after_ms(state.next_mutation.saturating_duration_since(now))));
        }
        if state.active >= admission.lanes(&self.config) {
            blockers.push(format!("all {} request slots busy", admission.lanes(&self.config)));
        }
        if blockers.is_empty() {
            blockers.push("higher-priority requests queued first".into());
        }
        // These are actual blocking timers, not guesses about when occupied
        // slots or the serialized mutation claim will become available.
        let delay = admission.timer_delay(&state, &self.config, now);
        ForgeError::RateLimited {
            message: format!(
                "Forge request deadline expired waiting for actor admission. Blocked by: {}. Active={}, queued={}. Nothing was sent by this attempt.",
                blockers.join("; "), state.active, state.waiters.values().copied().sum::<usize>(),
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
                    state.window_requests = [0; 3];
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
                    state.window_requests[admission.priority] += 1;
                    // An estimate, held only until the reply settles: the
                    // provider's next remaining value already includes it.
                    state.in_flight[admission.kind] = state.in_flight[admission.kind].saturating_add(cost);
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
                        kind: admission.kind,
                        cost,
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
                // Also wake at the reset when in-flight estimates block: their
                // replies may outlast the window.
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
        let kind = observed_kind(kind, headers);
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

    /// Headers carry the same window on GitHub; the body value only fills in
    /// for responses without them. Neither adds to the in-flight estimate.
    pub fn observe_graphql(
        &self,
        cost: u32,
        remaining: Option<u32>,
        limit: Option<u32>,
        reset_at: Option<&str>,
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

/// The budget a provider reply's rate headers describe.
pub(super) fn observed_kind(kind: BudgetKind, headers: &HeaderMap) -> BudgetKind {
    match text(headers, "x-ratelimit-resource") {
        Some("graphql") => BudgetKind::Graphql,
        Some("search") => BudgetKind::Search,
        _ => kind,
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

/// Holds a lane and the request's in-flight cost estimate. Dropping it after
/// the reply has been observed releases the estimate; a reply without rate
/// headers is not charged further, and the provider's own limit response
/// still backs every actor off.
pub(super) struct Permit {
    scheduler: Arc<Scheduler>,
    mutation: bool,
    kind: usize,
    cost: u32,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.scheduler.state.lock();
        state.active -= 1;
        state.in_flight[self.kind] = state.in_flight[self.kind].saturating_sub(self.cost);
        if self.mutation {
            state.mutation_active = false;
            let jitter = Duration::from_millis(state.sequence.wrapping_mul(37) % 101);
            state.next_mutation = Instant::now() + self.scheduler.config.mutation_spacing + jitter;
        }
        drop(state);
        self.scheduler.changed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use futures::FutureExt;
    use reqwest::header::HeaderValue;

    use super::*;

    fn scheduler(requests_per_window: u32, interactive_reserve: u32) -> Arc<Scheduler> {
        Arc::new(Scheduler::new(Arc::new(TransportConfig {
            requests_per_window, interactive_reserve, mutation_spacing: Duration::ZERO,
            ..TransportConfig::default()
        }), 0))
    }

    fn graphql_headers(remaining: u32) -> HeaderMap {
        let reset = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 3600;
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-resource", HeaderValue::from_static("graphql"));
        headers.insert("x-ratelimit-remaining", HeaderValue::from(remaining));
        headers.insert("x-ratelimit-limit", HeaderValue::from_static("5000"));
        headers.insert("x-ratelimit-reset", HeaderValue::from(reset));
        headers
    }

    fn admit(scheduler: &Arc<Scheduler>, priority: Priority, mutation: bool, kind: BudgetKind, cost: u32) -> Option<Permit> {
        scheduler.acquire(priority, mutation, kind, cost, &CancellationToken::new()).now_or_never().map(Result::unwrap)
    }

    fn graphql_remaining(scheduler: &Scheduler) -> u32 {
        scheduler.headroom().into_iter().find(|window| window.budget == "graphql").unwrap().remaining
    }

    /// GitHub charged one point per review query while Noli's estimate was 100;
    /// the estimate used to stay deducted, so the budget read as spent (#154).
    #[tokio::test]
    async fn settled_replies_replace_cost_estimates() {
        let scheduler = scheduler(1000, 10);
        for spent in 1..=200 {
            let permit = admit(&scheduler, Priority::Watcher, false, BudgetKind::Graphql, 100)
                .unwrap_or_else(|| panic!("query {spent} was held back by estimates of settled replies"));
            scheduler.observe_headers(BudgetKind::Graphql, &graphql_headers(5000 - spent));
            drop(permit);
        }
        assert_eq!(graphql_remaining(&scheduler), 4800);
    }

    #[tokio::test]
    async fn in_flight_estimates_still_bound_concurrent_admission() {
        let scheduler = scheduler(1000, 10);
        scheduler.observe_headers(BudgetKind::Graphql, &graphql_headers(250));
        let first = admit(&scheduler, Priority::Interactive, false, BudgetKind::Graphql, 100).unwrap();
        let _second = admit(&scheduler, Priority::Interactive, false, BudgetKind::Graphql, 100).unwrap();
        let cancel = CancellationToken::new();
        let mut third = Box::pin(scheduler.acquire(Priority::Interactive, false, BudgetKind::Graphql, 100, &cancel));
        assert!((&mut third).now_or_never().is_none(), "two replies in flight leave no room for a third estimate");
        let error = scheduler.admission_deadline(Priority::Interactive, false, BudgetKind::Graphql, 100);
        let ForgeError::RateLimited { message, retry_after_ms } = error else { unreachable!() };
        assert!(message.contains("provider graphql budget, 250 of 5000 left, 200 in flight, needs 100, waiting for in-flight replies"), "{message}");
        // In-flight estimates clear when replies settle, not at the provider reset.
        assert_eq!(retry_after_ms, None, "{message}");
        drop(first);
        assert!(third.now_or_never().is_some());
    }

    #[tokio::test]
    async fn agent_writes_spend_the_interactive_reserve_while_watchers_wait() {
        let scheduler = scheduler(4, 1);
        for _ in 0..3 {
            drop(admit(&scheduler, Priority::Watcher, false, BudgetKind::Rest, 1).unwrap());
        }
        let cancel = CancellationToken::new();
        let mut watcher = Box::pin(scheduler.acquire(Priority::Watcher, false, BudgetKind::Rest, 1, &cancel));
        assert!((&mut watcher).now_or_never().is_none());
        let ForgeError::RateLimited { message, retry_after_ms } = scheduler.admission_deadline(Priority::Watcher, false, BudgetKind::Rest, 1) else { unreachable!() };
        assert!(message.contains("local request window, 1 of 4 left and 1 kept for agent requests"), "{message}");
        assert!(message.contains("spent by 0 agent reads, 0 writes, 3 background reads"), "{message}");
        assert!(retry_after_ms.is_some_and(|ms| ms > 0 && ms <= 60_000), "{message}");
        let write = admit(&scheduler, Priority::Interactive, true, BudgetKind::Graphql, 10);
        assert!(write.is_some(), "an agent write must not queue behind background reads at the reserve");
        let pressure = scheduler.pressure();
        assert_eq!((pressure.window_interactive, pressure.window_mutations, pressure.window_watchers, pressure.queued_requests), (0, 1, 3, 1));
    }

    #[tokio::test]
    async fn provider_budget_blocker_reports_its_own_reset() {
        let scheduler = scheduler(60, 10);
        scheduler.observe_headers(BudgetKind::Graphql, &graphql_headers(5));
        let ForgeError::RateLimited { message, retry_after_ms } = scheduler.admission_deadline(Priority::Mutation, true, BudgetKind::Graphql, 10) else { unreachable!() };
        assert!(message.contains("provider graphql budget, 5 of 5000 left, 0 in flight, needs 10"), "{message}");
        assert!(!message.contains("local request window"), "{message}");
        assert!(retry_after_ms.is_some_and(|ms| ms > 3_500_000 && ms <= 3_601_000), "{message}");
        // A REST write is not held by the GraphQL budget.
        assert!(admit(&scheduler, Priority::Mutation, true, BudgetKind::Rest, 1).is_some());
    }
}
