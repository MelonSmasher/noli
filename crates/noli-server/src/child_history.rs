//! Server-owned child observations. Capture never depends on a desktop reader.
use super::*;

/// The last successful observation of one child in the current process.
#[derive(Debug)]
pub(super) struct CapturedChild {
    /// Roster row the snapshot was taken for; `None` after a later read of
    /// the child was rejected, until a read succeeds again.
    row: Option<p::SubagentInfo>,
    /// Revision of the observed transcript; `None` when the adapter cannot
    /// identify it or the native session no longer knows the child.
    revision: Option<String>,
}

/// Paging of a child that a budgeted pass paused at a page boundary. Only a
/// bridge that reports revisions can be paused: a later pass of the same
/// process and binding resumes at `offset` only while the transcript still
/// has `revision` (the resumed page carries it). A child that is still
/// active resumes whatever its row now says: its row changes with every
/// update, and the frozen pages are a consistent transcript it will be read
/// again after. A resting child resumes only with the same `row` it was
/// paused at; one that became resting or changed since may have produced
/// output after the frozen transcript, so it starts over from its newest page.
#[derive(Debug)]
pub(super) struct PartialCapture {
    row: p::SubagentInfo,
    generation: i64,
    binding: BindingId,
    revision: String,
    /// Newest first, as read.
    pages: Vec<p::AgentOutput>,
    offset: u64,
    seen: HashSet<u64>,
}

/// Drops paused pagings and retry pacing of children no longer in the
/// roster, so retained state stays bounded by the current roster. Called on
/// every roster update.
pub(super) fn retain_child_partials(sup: &Supervisor, agents: &[p::SubagentInfo]) {
    let ids: HashSet<&str> = agents.iter().map(|agent| agent.id.as_str()).collect();
    sup.child_partial.lock().retain(|id, _| ids.contains(id.as_str()));
    sup.child_rejections.lock().retain_invalidated(&ids);
}

/// Whether a roster row can still be producing transcript output.
pub(super) fn child_active(child: &p::SubagentInfo) -> bool {
    child.streaming || child.state == p::ChildState::Running || matches!(child.status.as_str(), "running" | "pending")
}

/// What one native progress event changed in the live roster.
#[derive(Debug, Default, PartialEq)]
pub(super) struct RosterChange {
    /// Rows to send as `subagents_changed`, in progress order.
    pub(super) agents: Vec<p::SubagentInfo>,
    pub(super) removed: Vec<String>,
    /// A child joined or left, so per-child capture state must be retained.
    pub(super) membership: bool,
}

/// Applies one native progress event to the live roster and returns only
/// what it changed. With the bridge's roster (`agent_controls`) progress
/// updates the counters of the rows it lists and other ids are ignored;
/// without it the progress list is the roster. The native event repeats every
/// child it has seen, so unchanged rows are neither cloned nor sent.
pub(super) fn observe_progress(live: &mut ui::LiveState, progress: Vec<p::SubagentInfo>) -> RosterChange {
    let mut change = RosterChange::default();
    if let Some(controls) = &live.agent_controls {
        let index: HashMap<&str, usize> = controls.agents.iter().enumerate().map(|(at, row)| (row.id.as_str(), at)).collect();
        for update in progress {
            let Some(&at) = index.get(update.id.as_str()) else { continue };
            let row = &controls.agents[at];
            if row.task == update.task && row.current_tool == update.current_tool && row.last_intent == update.last_intent
                && row.tool_count == update.tool_count && row.tokens == update.tokens && row.cost == update.cost
                && row.duration_ms == update.duration_ms && row.status == update.status
            {
                continue;
            }
            let mut row = row.clone();
            row.task = update.task;
            row.current_tool = update.current_tool;
            row.last_intent = update.last_intent;
            row.tool_count = update.tool_count;
            row.tokens = update.tokens;
            row.cost = update.cost;
            row.duration_ms = update.duration_ms;
            row.status = update.status;
            change.agents.push(row);
        }
    } else {
        let index: HashMap<&str, &p::SubagentInfo> = live.subagents.iter().map(|row| (row.id.as_str(), row)).collect();
        let current: HashSet<&str> = progress.iter().map(|row| row.id.as_str()).collect();
        change.removed = live.subagents.iter().filter(|row| !current.contains(row.id.as_str())).map(|row| row.id.clone()).collect();
        change.membership = !change.removed.is_empty() || progress.iter().any(|row| !index.contains_key(row.id.as_str()));
        change.agents = progress.into_iter().filter(|row| index.get(row.id.as_str()).is_none_or(|known| *known != row)).collect();
    }
    live.apply_subagents_changed(&change.agents, &change.removed);
    change
}

/// Installs the bridge's roster and returns the event that brings clients to
/// it, if anything changed. While the same children are listed in the same
/// order with the same controls, only the changed rows are sent (and cloned);
/// otherwise the whole roster, which also replaces clients' controls.
pub(super) fn observe_controls(live: &mut ui::LiveState, controls: &p::AgentsListResult) -> Option<ui::LiveEvent> {
    let same_ids = |rows: &[p::SubagentInfo]| rows.len() == controls.agents.len() && rows.iter().zip(&controls.agents).all(|(row, new)| row.id == new.id);
    let shape = live.agent_controls.as_ref().filter(|old| {
        old.capabilities == controls.capabilities && old.definitions == controls.definitions && old.discovery == controls.discovery
            && same_ids(&old.agents) && same_ids(&live.subagents)
    });
    let Some(old) = shape else {
        live.subagents = controls.agents.clone();
        live.agent_controls = Some(controls.clone());
        return Some(ui::LiveEvent::AgentControls { controls: controls.clone() });
    };
    let agents: Vec<p::SubagentInfo> = controls.agents.iter().zip(&old.agents).filter(|(new, row)| new != row).map(|(new, _)| new.clone()).collect();
    if agents.is_empty() {
        return None;
    }
    live.apply_subagents_changed(&agents, &[]);
    Some(ui::LiveEvent::SubagentsChanged { agents, removed: Vec::new() })
}

/// Keeps background capture preempted while Stop owns the final child read and
/// the process exit; the token is renewed when this is dropped, and the worker
/// is woken to replan any deadline that passed meanwhile.
pub(super) struct StopCapture<'a>(&'a Supervisor);

impl<'a> StopCapture<'a> {
    pub(super) fn preempt(sup: &'a Supervisor) -> Self {
        sup.capture_preempt.lock().cancel();
        Self(sup)
    }
}

impl Drop for StopCapture<'_> {
    fn drop(&mut self) {
        {
            let mut current = self.0.capture_preempt.lock();
            if current.is_cancelled() { *current = tokio_util::sync::CancellationToken::new(); }
        }
        self.0.child_wake_changed.notify_one();
    }
}

/// A capture pass's hold on `Supervisor::child_capture`, shared with every
/// Core job the pass starts. A job outlives a pass that is dropped meanwhile
/// (Stop preempting it), so the hold is released only once the pass and all
/// its jobs are gone: a later pass never reads, let alone saves, before an
/// earlier pass's save commits, and an older snapshot never overwrites it.
pub(super) type CaptureGuard = Arc<tokio::sync::OwnedMutexGuard<()>>;

/// Holds the next child history save before it commits.
#[cfg(test)]
pub(super) struct SaveHold {
    pub(super) entered: tokio::sync::Notify,
    pub(super) release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

/// First retry delay after a child read is rejected or times out, doubling up
/// to the maximum.
const REJECTION_RETRY_MIN: Duration = Duration::from_secs(2);
const REJECTION_RETRY_MAX: Duration = Duration::from_secs(300);
/// Rejected or timed-out children tracked individually per process. Tracked
/// children are never evicted; further failures share one overflow cooldown.
pub(super) const REJECTIONS_LIMIT: usize = 1024;
/// Lines per native page.
const PAGE_LINES: u32 = 500;
/// Bounds one native page read. A read past it, or one the transport failed
/// (OMP busy, the bridge reconnecting), counts against that child's own
/// backoff; the rest of the pass continues.
pub(super) const CHILD_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Consecutive timed-out or transport-failed reads of one child before it is
/// reported.
pub(super) const TIMEOUTS_REPORTED_AFTER: u32 = 3;
/// Source of the worker's transient-failure notice: a later one replaces it,
/// and a pass that leaves no child deferred retracts it.
pub(super) const NOTICE_SOURCE: &str = "child_history";
/// Active children are polled at this interval.
const ACTIVE_POLL: Duration = Duration::from_secs(2);
/// Once this has elapsed, a background pass reads no further page of a
/// resting child (after at least one resting read): a child it was paging is
/// resumed from its cursor by the next pass, which starts at once. A backlog
/// such as the first pass after an OMP restart therefore drains over bounded
/// passes while active children keep their cadence.
pub(super) const PASS_BUDGET: Duration = ACTIVE_POLL;

#[derive(Debug, Clone, Copy)]
struct Backoff {
    delay: Duration,
    retry_at: tokio::time::Instant,
}

impl Backoff {
    fn new(now: tokio::time::Instant) -> Self {
        Self { delay: REJECTION_RETRY_MIN, retry_at: now + REJECTION_RETRY_MIN }
    }
    fn again(&mut self, now: tokio::time::Instant) {
        self.delay = (self.delay * 2).min(REJECTION_RETRY_MAX);
        self.retry_at = now + self.delay;
    }
}

/// Children whose reads were rejected with `unknown_agent`, timed out or
/// failed in transport. Up to `REJECTIONS_LIMIT` are tracked with their own
/// backoff; a rejection is reported once, a timeout or transport failure once
/// the child keeps failing. Failures beyond
/// that share a single overflow backoff: while it cools, no untracked child
/// without a successful read in this process is read, and its episode is
/// reported once. `wake` is the earliest deadline at which a deferred roster
/// child becomes readable, so the capture worker sleeps exactly until then
/// instead of polling.
#[derive(Debug, Default)]
pub(super) struct ChildRejections {
    children: HashMap<String, Rejection>,
    overflow: Option<Backoff>,
    /// Children whose last capture was invalidated by a transcript that kept
    /// changing between page reads, and when they may be read again. This
    /// paces retries to the active-child cadence instead of the immediate
    /// passes that continue a backlog. Pruned with the roster.
    invalidated: HashMap<String, tokio::time::Instant>,
    wake: Option<tokio::time::Instant>,
    wake_moved: bool,
}

#[derive(Debug)]
struct Rejection {
    /// Row of the failed attempt; a changed row retries a rejection at once.
    row: p::SubagentInfo,
    backoff: Backoff,
    /// Consecutive timed-out or transport-failed reads; zero while rejected
    /// with `unknown_agent`.
    timeouts: u32,
}

/// How a failed read was recorded.
enum Rejected {
    /// First rejection of a tracked child, or its `TIMEOUTS_REPORTED_AFTER`th
    /// consecutive timeout: report it.
    First,
    /// Already reported, or a timeout not yet reported.
    Repeat,
    /// The first overflow failure of a new episode: report it.
    OverflowStarted,
    /// A later overflow failure of the current episode.
    OverflowRepeat,
}

impl ChildRejections {
    /// Whether overflowed children may be read in a pass starting `now`.
    fn overflow_open(&self, now: tokio::time::Instant) -> bool {
        self.overflow.is_none_or(|backoff| now >= backoff.retry_at)
    }

    /// When the child may be read, if not now. A tracked child waits for its
    /// own backoff; a rejected child's row change retries at once, a timed-out
    /// child's does not (a busier child is not faster to read). An untracked
    /// child that has no successful read here waits while the overflow
    /// cooldown runs.
    fn deferred_until(&self, child: &p::SubagentInfo, now: tokio::time::Instant, overflow_open: bool, observed: bool) -> Option<tokio::time::Instant> {
        if let Some(retry_at) = self.invalidated.get(&child.id).filter(|retry_at| now < **retry_at) {
            return Some(*retry_at);
        }
        match self.children.get(&child.id) {
            Some(rejection) => (now < rejection.backoff.retry_at && (rejection.timeouts > 0 || rejection.row == *child)).then_some(rejection.backoff.retry_at),
            None if !overflow_open && !observed => self.overflow.map(|backoff| backoff.retry_at),
            None => None,
        }
    }

    /// Records a capture invalidated at `now` by a changing transcript: the
    /// child is read again no sooner than one active-poll interval later.
    fn invalidate(&mut self, id: &str, now: tokio::time::Instant) {
        let retry_at = now + ACTIVE_POLL;
        self.invalidated.insert(id.to_owned(), retry_at);
        self.defer(retry_at);
    }

    /// Forgets pacing state of children no longer in the roster.
    fn retain_invalidated(&mut self, ids: &HashSet<&str>) {
        self.invalidated.retain(|id, _| ids.contains(id.as_str()));
    }

    /// Records a rejected read attempted at `now` and schedules the next one.
    /// The overflow cooldown is committed immediately, so an interrupted pass
    /// cannot erase it; `extend` is false once this pass already extended it.
    fn reject(&mut self, child: &p::SubagentInfo, now: tokio::time::Instant, extend: bool) -> Rejected {
        let (recorded, deadline) = if let Some(rejection) = self.children.get_mut(&child.id) {
            // A rejection after timeouts is a new failure: restart and report it.
            let recorded = if rejection.timeouts > 0 {
                rejection.timeouts = 0;
                rejection.backoff = Backoff::new(now);
                Rejected::First
            } else {
                if rejection.row == *child { rejection.backoff.again(now); } else { rejection.backoff = Backoff::new(now); }
                Rejected::Repeat
            };
            rejection.row = child.clone();
            (recorded, rejection.backoff.retry_at)
        } else if self.children.len() < REJECTIONS_LIMIT {
            let backoff = Backoff::new(now);
            self.children.insert(child.id.clone(), Rejection { row: child.clone(), backoff, timeouts: 0 });
            (Rejected::First, backoff.retry_at)
        } else {
            self.overflowed(now, extend)
        };
        self.defer(deadline);
        recorded
    }

    /// Records a read that timed out or failed in transport at `now`. Only
    /// this child backs off, on every row; it is reported at its
    /// `TIMEOUTS_REPORTED_AFTER`th consecutive failure, and again only after a
    /// successful read. Beyond
    /// `REJECTIONS_LIMIT` tracked children no per-child count is kept (that is
    /// what bounds the memory), so an overflowed timeout joins the shared
    /// overflow episode, which is reported at its first failure like an
    /// overflowed rejection: once per episode, never per child.
    fn time_out(&mut self, child: &p::SubagentInfo, now: tokio::time::Instant, extend: bool) -> Rejected {
        let (recorded, deadline) = if let Some(rejection) = self.children.get_mut(&child.id) {
            if rejection.timeouts == 0 { rejection.backoff = Backoff::new(now); } else { rejection.backoff.again(now); }
            rejection.timeouts += 1;
            rejection.row = child.clone();
            let recorded = if rejection.timeouts == TIMEOUTS_REPORTED_AFTER { Rejected::First } else { Rejected::Repeat };
            (recorded, rejection.backoff.retry_at)
        } else if self.children.len() < REJECTIONS_LIMIT {
            let backoff = Backoff::new(now);
            self.children.insert(child.id.clone(), Rejection { row: child.clone(), backoff, timeouts: 1 });
            (Rejected::Repeat, backoff.retry_at)
        } else {
            self.overflowed(now, extend)
        };
        self.defer(deadline);
        recorded
    }

    /// Starts or extends the shared overflow cooldown.
    fn overflowed(&mut self, now: tokio::time::Instant, extend: bool) -> (Rejected, tokio::time::Instant) {
        match &mut self.overflow {
            Some(backoff) => {
                if extend { backoff.again(now); }
                (Rejected::OverflowRepeat, backoff.retry_at)
            }
            None => {
                let backoff = Backoff::new(now);
                self.overflow = Some(backoff);
                (Rejected::OverflowStarted, backoff.retry_at)
            }
        }
    }

    /// Ends a pass that was open to overflowed children: one without any
    /// overflow rejection ends the episode.
    fn finish_pass(&mut self, overflowed: bool, opened: bool) {
        if opened && !overflowed { self.overflow = None; }
    }

    /// A successful read clears the backoff and re-arms reporting.
    fn accept(&mut self, id: &str) {
        self.children.remove(id);
        self.invalidated.remove(id);
    }

    /// Whether a listed child still has an unresolved failed read, or the
    /// overflow cooldown runs. Transcript-rewrite pacing is not a failure.
    fn failing<'a>(&self, mut ids: impl Iterator<Item = &'a str>) -> bool {
        self.overflow.is_some() || ids.any(|id| self.children.contains_key(id))
    }

    /// Replaces the wake with the deferrals planned at the start of a pass.
    /// Returns whether the worker must re-arm for an earlier deadline.
    fn plan_wake(&mut self, wake: Option<tokio::time::Instant>) -> bool {
        let earlier = wake.is_some_and(|wake| self.wake.is_none_or(|current| wake < current));
        self.wake = wake;
        earlier
    }

    /// Adds a deferred child's deadline to the worker's next wake.
    fn defer(&mut self, deadline: tokio::time::Instant) {
        if self.wake.is_none_or(|current| deadline < current) {
            self.wake = Some(deadline);
            self.wake_moved = true;
        }
    }

    /// Whether `defer` moved the wake earlier since the last call.
    fn take_wake_moved(&mut self) -> bool {
        std::mem::take(&mut self.wake_moved)
    }

    /// The earliest deadline at which a deferred child becomes readable.
    pub(super) fn wake(&self) -> Option<tokio::time::Instant> {
        self.wake
    }

    /// Forgets a wake that has fired; a later deadline set meanwhile stays.
    pub(super) fn woke(&mut self, now: tokio::time::Instant) {
        if self.wake.is_some_and(|wake| wake <= now) { self.wake = None; }
    }

    pub(super) fn clear(&mut self) {
        self.children.clear();
        self.overflow = None;
        self.invalidated.clear();
        self.wake = None;
        self.wake_moved = false;
    }

    #[cfg(test)]
    pub(super) fn contains(&self, id: &str) -> bool {
        self.children.contains_key(id)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.children.len()
    }

    #[cfg(test)]
    pub(super) fn timeouts(&self, id: &str) -> u32 {
        self.children.get(id).map_or(0, |rejection| rejection.timeouts)
    }
}

impl Runtime {
    /// One unbudgeted pass over every child that can have changed. Stop,
    /// shutdown and the read fallback bound it with their own deadline; each
    /// child it finishes stays committed if that deadline cuts it short.
    pub(super) async fn capture_children(&self, thread: &str, sup: &Supervisor) -> Result<()> {
        self.capture_pass(thread, sup, None, &mut false).await
    }

    /// Runs Core work on the blocking pool (PERFORMANCE.md §4): snapshots can
    /// be megabytes of JSON. The job completes even if the pass is dropped,
    /// and keeps the pass's capture hold until it does.
    async fn child_store<T: Send + 'static>(&self, capture: &CaptureGuard, job: impl FnOnce(&Core) -> std::result::Result<T, CoreError> + Send + 'static) -> Result<T> {
        let (core, capture) = (self.core.clone(), capture.clone());
        Ok(tokio::task::spawn_blocking(move || {
            let _capture = capture;
            job(&core)
        }).await
            .map_err(|error| Failure::internal("child_history.task", error.to_string()))??)
    }

    /// Captures children one native read at a time: the bridge serves every
    /// read of this parent from one OMP process, and finished children are
    /// read by reloading their session files, so parallel reads would only
    /// contend there. Every native read has its own deadline that counts
    /// against that child alone, and each child commits as soon as its
    /// snapshot is read, so no pass is all-or-nothing. With `budget`, active
    /// children are read first and, once the budget has elapsed, no further
    /// page of a resting child is read (after at least one resting read): a
    /// child being paged keeps its pages and cursor for the next pass, and
    /// `more` reports the work left.
    pub(super) async fn capture_pass(&self, thread: &str, sup: &Supervisor, budget: Option<Duration>, more: &mut bool) -> Result<()> {
        let capture: CaptureGuard = Arc::new(sup.child_capture.clone().lock_owned().await);
        let (binding, generation, roster) = {
            let state = sup.state.lock();
            if state.live.process != ui::ProcessState::Live { return Ok(()); }
            let Some(binding) = state.binding.clone() else { return Ok(()); };
            let roster = state.live.agent_controls.clone().unwrap_or_else(|| p::AgentsListResult {
                agents: state.live.subagents.clone(), capabilities: BTreeMap::new(),
                discovery: p::DiscoveryReport { status: p::DiscoveryStatus::NotRequested, reason: None, detail: String::new(), restored: Vec::new(), pending: Vec::new() },
                definitions: Vec::new(),
            });
            (binding, state.generation, Arc::new(roster))
        };
        retain_child_partials(sup, &roster.agents);
        if roster.agents.is_empty() { return Ok(()); }
        let id = ThreadId::new(thread);
        {
            let (id, binding, roster) = (id.clone(), binding.clone(), roster.clone());
            self.child_store(&capture, move |core| core.save_child_roster(&id, &binding, &roster)).await?;
        }
        let mut failure = None;
        let start = tokio::time::Instant::now();
        let resting = |child: &p::SubagentInfo| !child_active(child) && sup.child_latest.lock().get(&child.id).is_some_and(|seen| seen.row.as_ref() == Some(child));
        let observed_row = |child: &p::SubagentInfo| sup.child_latest.lock().get(&child.id).is_some_and(|seen| seen.row.is_some());
        let mut children: Vec<_> = roster.agents.iter().filter(|child| child.kind == p::ChildKind::Sub && !resting(child)).collect();
        // Stable: roster order within active and resting children.
        children.sort_by_key(|child| !child_active(child));
        // Overflowed children get one attempt cycle per cooldown window,
        // decided once for the whole pass. The worker's wake is planned
        // before any read, so an interrupted pass still leaves it set.
        let overflow_open = {
            let mut rejections = sup.child_rejections.lock();
            let overflow_open = rejections.overflow_open(start);
            let wake = children.iter().filter_map(|child| rejections.deferred_until(child, start, overflow_open, observed_row(child))).min();
            if rejections.plan_wake(wake) { sup.child_wake_changed.notify_one(); }
            overflow_open
        };
        let mut overflowed = false;
        let mut resting_read = false;
        let mut truncated = false;
        for child in children {
            // A failed read waits out its backoff; other children's roster
            // events must not re-dispatch it. A resting child whose row is
            // unchanged since its last successful snapshot was skipped above:
            // it has produced nothing new.
            let deferred = sup.child_rejections.lock().deferred_until(child, tokio::time::Instant::now(), overflow_open, observed_row(child));
            if deferred.is_some() { continue; }
            let active = child_active(child);
            // A resting child paused: the pass ends. An active child paused:
            // the pass continues with the next active child.
            let mut paused = false;
            let mut deferred_pages = false;
            let result: Result<()> = async {
            let current = || {
                let state = sup.state.lock();
                state.generation == generation && state.binding.as_ref() == Some(&binding) && state.live.process == ui::ProcessState::Live
            };
            if !current() { return Ok(()); }
            // A successful observation clears the backoff and re-arms reporting.
            let observed = |revision| {
                sup.child_rejections.lock().accept(&child.id);
                sup.child_latest.lock().insert(child.id.clone(), CapturedChild { row: Some(child.clone()), revision });
            };
            // Every page of a snapshot must come from one native transcript.
            // A stale read, an older page that does not end at the requested
            // cursor, or a different transcript revision
            // restarts the whole snapshot from its newest page; pages from
            // different transcripts are never combined. Pages a budgeted pass
            // paused at are resumed only in the same process and binding,
            // only while the transcript keeps its revision, and only for a
            // child still active or resting at the very row it was paused at.
            let mut retries = 2;
            let mut resume = sup.child_partial.lock().remove(&child.id)
                .filter(|partial| partial.generation == generation && partial.binding == binding && (active || partial.row == *child));
            // Pages of this child read in this pass, across restarts.
            let mut pages_read = 0_usize;
            'snapshot: loop {
            let mut resuming = resume.is_some();
            let (mut pages, mut offset, mut seen, mut revision) = match resume.take() {
                Some(partial) => (partial.pages, Some(partial.offset), partial.seen, Some(partial.revision)),
                None => (Vec::new(), None, HashSet::new(), None),
            };
            loop {
                let budget_spent = budget.is_some_and(|budget| start.elapsed() >= budget);
                if active {
                    // Every active child reads at least one page per pass; a
                    // long one then pauses at a page boundary so the other
                    // active children keep their cadence. Adapters without
                    // transcript revisions are read whole.
                    if budget_spent && pages_read > 0 && let (Some(offset), Some(revision)) = (offset, revision.clone()) {
                        sup.child_partial.lock().insert(child.id.clone(), PartialCapture { row: child.clone(), generation, binding: binding.clone(), revision, pages, offset, seen });
                        deferred_pages = true;
                        return Ok(());
                    }
                } else {
                    // Pause only where paging can resume safely: before the
                    // first page, or with a revision to verify the rest against.
                    // Adapters without transcript revisions are read whole.
                    if resting_read && budget_spent && (offset.is_none() || revision.is_some()) {
                        if let (Some(offset), Some(revision)) = (offset, revision) {
                            sup.child_partial.lock().insert(child.id.clone(), PartialCapture { row: child.clone(), generation, binding: binding.clone(), revision, pages, offset, seen });
                        }
                        paused = true;
                        return Ok(());
                    }
                    resting_read = true;
                }
                // Older pages are read from the newest page's transcript, so
                // the bridge serves them frozen even while the child
                // keeps streaming.
                let read = sup.agent.execute(Operation::AgentsOutput { agent_id: child.id.clone(), offset, limit: Some(PAGE_LINES), revision: offset.and(revision.clone()) });
                // A transport failure is transient like a timeout (#167): OMP
                // too busy to answer, or a dropped bridge connection.
                let reply = match tokio::time::timeout(CHILD_READ_TIMEOUT, read).await {
                    Ok(Err(p::AgentError::Transport { message })) => Err(Some(message)),
                    Ok(reply) => Ok(reply),
                    Err(_) => Err(None),
                };
                let reply = match reply {
                    Ok(reply) => reply,
                    Err(transport) => {
                        if !current() { return Ok(()); }
                        // Only this child waits; its pages so far are discarded.
                        let recorded = {
                            let mut rejections = sup.child_rejections.lock();
                            let recorded = rejections.time_out(child, tokio::time::Instant::now(), !overflowed);
                            if rejections.take_wake_moved() { sup.child_wake_changed.notify_one(); }
                            recorded
                        };
                        let failed = |repeatedly: bool| match &transport {
                            None => Failure::conflict("child_history.child_timeout",
                                format!("Reading child \"{}\" {}", child.id, if repeatedly { "keeps timing out" } else { "timed out" })),
                            Some(message) => Failure::conflict("child_history.child_transport",
                                format!("Reading child \"{}\" {}: {message}", child.id, if repeatedly { "keeps failing" } else { "failed" })),
                        };
                        match recorded {
                            Rejected::First => return Err(failed(true)),
                            Rejected::OverflowStarted => { overflowed = true; return Err(failed(false)); }
                            Rejected::OverflowRepeat => overflowed = true,
                            Rejected::Repeat => {}
                        }
                        tracing::debug!(thread_id = %thread, agent_id = %child.id, error = ?transport, "child read timed out or failed; retrying after its backoff");
                        return Ok(());
                    }
                };
                if !current() { return Ok(()); }
                // An older page must end exactly at the requested cursor and
                // carry the snapshot's revision. Otherwise the native transcript
                // was rewritten (a retried or rewound stream, a truncation)
                // since the newer pages were read, or a bridge that keeps no
                // snapshot of it answered from a newer transcript.
                let rewritten = match (&reply, offset) {
                    (Ok(OperationResult::AgentsOutput { output, revision: page_revision }), Some(upper)) => {
                        output.next_offset.unwrap_or(0) + output.text.split('\n').count() as u64 != upper || *page_revision != revision
                    }
                    // The bridge no longer retains the newest page's transcript.
                    (Err(p::AgentError::Child { code, .. }), Some(_)) => code == "snapshot_expired",
                    _ => false,
                };
                // The transcript changed while this child's paging was paused:
                // start over from its newest page. That is not a failed attempt.
                if rewritten && resuming { continue 'snapshot; }
                resuming = false;
                let restart = rewritten || matches!(&reply, Err(p::AgentError::Child { code, .. }) if code == "stale_session");
                if restart && retries > 0 {
                    retries -= 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    if !current() { return Ok(()); }
                    continue 'snapshot;
                }
                if rewritten {
                    // The attempt is invalidated: the child is read again no
                    // sooner than the active-poll interval, even while
                    // budgeted passes continue a backlog at once.
                    {
                        let mut rejections = sup.child_rejections.lock();
                        rejections.invalidate(&child.id, tokio::time::Instant::now());
                        if rejections.take_wake_moved() { sup.child_wake_changed.notify_one(); }
                    }
                    // An active child's transcript changes while it streams;
                    // its previous snapshot stays and the next poll retries.
                    if active {
                        tracing::debug!(thread_id = %thread, agent_id = %child.id, "active child transcript changed during every capture attempt; retrying next poll");
                        return Ok(());
                    }
                    return Err(Failure::conflict("child_history.rewritten", "Child transcript changed during every capture attempt."));
                }
                let reply = match reply {
                    // omp-noli 0.9.2+ reports a child OMP released from its
                    // registry (finished one-shot children) as `agent_absent`;
                    // roster updates never remove such rows. The child is gone,
                    // not failing: its saved snapshot stays authoritative.
                    Err(p::AgentError::Child { ref code, .. }) if code == "agent_absent" => {
                        tracing::debug!(thread_id = %thread, agent_id = %child.id, "child left the native session; keeping its saved history");
                        observed(None);
                        return Ok(());
                    }
                    // `unknown_agent` covers ownership and transcript-location
                    // rejections, and before 0.9.2 also released children, so
                    // it is never a departure. The child no longer counts as
                    // observed at any row and is retried with backoff: reported once
                    // per tracked child, once per overflow episode otherwise.
                    Err(p::AgentError::Child { code, message }) if code == "unknown_agent" => {
                        if let Some(seen) = sup.child_latest.lock().get_mut(&child.id) { seen.row = None; }
                        let error = p::AgentError::Child { code, message };
                        // Deadlines run from this attempt, not the pass start.
                        let recorded = {
                            let mut rejections = sup.child_rejections.lock();
                            let recorded = rejections.reject(child, tokio::time::Instant::now(), !overflowed);
                            if rejections.take_wake_moved() { sup.child_wake_changed.notify_one(); }
                            recorded
                        };
                        match recorded {
                            Rejected::First => return Err(error.into()),
                            Rejected::OverflowStarted => { overflowed = true; return Err(error.into()); }
                            Rejected::OverflowRepeat => overflowed = true,
                            Rejected::Repeat => {}
                        }
                        tracing::debug!(thread_id = %thread, agent_id = %child.id, "child read still rejected; already reported");
                        return Ok(());
                    }
                    reply => reply?,
                };
                let OperationResult::AgentsOutput { output, revision: page_revision } = reply else { return Err(Failure::internal("child_history.reply", "Expected child transcript output.")); };
                if output.agent_id != child.id { return Err(Failure::internal("child_history.identity", "Child transcript identity does not match.")); }
                if pages.is_empty() {
                    revision = page_revision;
                    // An unchanged revision is an unchanged transcript: nothing
                    // to read or save. Without an adapter revision no
                    // page can vouch for the others, so the child is read whole.
                    if let Some(newest) = revision.clone() {
                        let observed_revision = sup.child_latest.lock().get(&child.id).and_then(|seen| seen.revision.clone());
                        let unchanged = match observed_revision {
                            Some(observed_revision) => observed_revision == newest,
                            // This process has no revision for the child yet,
                            // as after an OMP restart: compare the stored snapshot's.
                            None => {
                                let (id, binding, agent) = (id.clone(), binding.clone(), child.id.clone());
                                self.child_store(&capture, move |core| core.child_revision(&id, &binding, &agent)).await?.as_deref() == Some(newest.as_str())
                            }
                        };
                        if !current() { return Ok(()); }
                        if unchanged {
                            observed(Some(newest));
                            return Ok(());
                        }
                    }
                }
                let next = output.next_offset;
                pages.push(output);
                pages_read += 1;
                let Some(next) = next else { break; };
                if !seen.insert(next) || offset.is_some_and(|upper| next >= upper) {
                    return Err(Failure::internal("child_history.cursor", "Child transcript pagination did not advance."));
                }
                offset = Some(next);
            }
            pages.reverse();
            // Save and signal in one job: a pass dropped meanwhile still
            // announces the change it committed.
            let (id, binding, agent, live, thread, saved) = (id.clone(), binding.clone(), child.id.clone(), self.live_sink.clone(), thread.to_owned(), revision.clone());
            #[cfg(test)]
            let hold = sup.child_save_hold.lock().take();
            self.child_store(&capture, move |core| {
                #[cfg(test)]
                if let Some(hold) = hold {
                    hold.entered.notify_one();
                    let _ = hold.release.lock().map(|release| release.recv());
                }
                if core.save_child_history(&id, &binding, &agent, &pages, saved.as_deref())? {
                    live(&thread, ui::LiveEvent::ChildHistoryChanged { binding_id: binding.to_string(), agent_id: agent });
                }
                Ok(())
            }).await?;
            // The save is fenced by binding in Core; observations are fenced by
            // ownership here, so a launch or binding switch meanwhile never
            // receives this capture's cache entries.
            if !current() { return Ok(()); }
            observed(revision);
            return Ok(());
            }
            }.await;
            if let Err(error) = result {
                // A later storage failure must not be hidden by an earlier read failure.
                if failure.is_none() || matches!(error, Failure::Core(_)) {
                    failure = Some(error);
                }
            }
            if paused {
                truncated = true;
                break;
            }
            truncated |= deferred_pages;
        }
        *more = truncated;
        // A truncated pass never reached the children it left, overflowed or not.
        sup.child_rejections.lock().finish_pass(overflowed, overflow_open && !truncated);
        failure.map_or(Ok(()), Err)
    }

    pub(super) fn spawn_child_capture(self: &Arc<Self>, thread: &str, supervisor: &Arc<Supervisor>) {
        let runtime = Arc::downgrade(self);
        let changed = supervisor.children_changed.clone();
        let rearm = supervisor.child_wake_changed.clone();
        let cancel = supervisor.child_cancel.clone();
        let supervisor = Arc::downgrade(supervisor);
        let thread = thread.to_owned();
        tokio::spawn(async move {
            let warning = format!("child_history:{thread}");
            // The last failure reported from a timer tick; repeats stay quiet.
            let mut last_failure: Option<String> = None;
            // Whether this worker's transient-failure warning is showing.
            let mut warned = false;
            // A budgeted pass left resting children for the next one.
            let mut backlog = false;
            loop {
                let Some(sup) = supervisor.upgrade() else { break; };
                #[cfg(test)]
                sup.child_worker_iterations.fetch_add(1, Ordering::Relaxed);
                let preempt = sup.capture_preempt.lock().clone();
                if preempt.is_cancelled() {
                    // Stop owns the final read and the exit. Keep any pending
                    // wake and sleep until `StopCapture` resumes capture,
                    // rather than spinning on an already expired deadline.
                    drop(sup);
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        () = rearm.notified() => continue,
                    }
                }
                let active = {
                    let state = sup.state.lock();
                    state.live.process == ui::ProcessState::Live && state.live.subagents.iter().any(|child| child.kind == p::ChildKind::Sub && child_active(child))
                };
                // A child deferred by a rejection backoff or the overflow
                // cooldown becomes readable at this deadline, even with no
                // later event; with nothing deferred the worker stays idle.
                let wake = sup.child_rejections.lock().wake();
                drop(sup);
                // Child output has no change event, so running children are
                // polled every 2 s; a roster
                // change captures immediately.
                let changed_event = tokio::select! {
                    () = cancel.cancelled() => break,
                    () = changed.notified() => true,
                    // A pass outside this worker (a read fallback or Stop)
                    // planned an earlier deadline, or capture resumed.
                    () = rearm.notified() => continue,
                    // Stop began: wait for it as above, consuming nothing.
                    () = preempt.cancelled() => continue,
                    // Continue a backlog at once; the pass lock was released in between.
                    () = std::future::ready(()), if backlog => false,
                    () = tokio::time::sleep(ACTIVE_POLL), if active => false,
                    () = tokio::time::sleep_until(wake.unwrap_or_else(tokio::time::Instant::now)), if wake.is_some() => false,
                };
                let Some(sup) = supervisor.upgrade() else { break; };
                let Some(runtime) = runtime.upgrade() else { break; };
                // `select!` picks among ready branches at random, so a wake or a
                // roster change can win over a cancellation that came with it.
                // A cancelled worker never starts another pass.
                if cancel.is_cancelled() { break; }
                // Stop owns the final read and the exit; never compete with it.
                if preempt.is_cancelled() { continue; }
                // A fired wake is consumed here; the pass plans the next one.
                sup.child_rejections.lock().woke(tokio::time::Instant::now());
                // No activation lease: every page and the save are fenced by the
                // generation/binding check in `capture_pass`, so launches and
                // session switches never wait behind child paging. There is no
                // pass deadline: each native read has its own, charged to that
                // child, and the budget bounds how many resting children a pass starts.
                let mut more = false;
                let result = tokio::select! {
                    // Never poll the pass again once cancellation or Stop arrived.
                    biased;
                    () = cancel.cancelled() => break,
                    () = preempt.cancelled() => continue,
                    result = runtime.capture_pass(&thread, &sup, Some(PASS_BUDGET), &mut more) => result,
                };
                backlog = more;
                let error = match result {
                    Ok(()) => {
                        last_failure = None;
                        runtime.warnings.clear(&warning);
                        // Retract the warning once a whole pass leaves no
                        // listed child with an unresolved failed read, so a
                        // child still backing off keeps it showing.
                        if warned && !more {
                            let ids: Vec<String> = {
                                let state = sup.state.lock();
                                state.live.agent_controls.as_ref().map_or(&state.live.subagents, |controls| &controls.agents)
                                    .iter().map(|child| child.id.clone()).collect()
                            };
                            if !sup.child_rejections.lock().failing(ids.iter().map(String::as_str)) {
                                warned = false;
                                runtime.emit_live(&thread, ui::LiveEvent::Notice { level: ui::NoticeLevel::Warning, message: String::new(), source: Some(NOTICE_SOURCE.into()) });
                            }
                        }
                        continue;
                    }
                    Err(error) => error,
                };
                let text = error.to_string();
                if runtime.warnings.allow(&warning, &text) {
                    tracing::warn!(thread_id = %thread, error = %error, "child history could not be captured");
                }
                // Live notices are not replayed to new subscribers, so a refresh
                // caused by a roster change always reports its failure. Timer
                // ticks report only a new failure, not the same one every 2 s.
                let repeated = !changed_event && last_failure.as_deref() == Some(text.as_str());
                let reason = text.trim_end_matches('.').to_owned();
                last_failure = Some(text);
                if repeated { continue; }
                // A storage failure stays reported until dismissed; a transient
                // one replaces the previous warning and is retracted on recovery.
                let (level, message, source) = if matches!(error, Failure::Core(_)) {
                    (ui::NoticeLevel::Error, format!("Child conversation history could not be saved to storage ({reason}). Previously saved messages are retained."), None)
                } else {
                    warned = true;
                    (ui::NoticeLevel::Warning, format!("Child conversation history is temporarily unavailable ({reason}). This does not mean the child agent failed; previously saved messages are retained."), Some(NOTICE_SOURCE.to_owned()))
                };
                runtime.emit_live(&thread, ui::LiveEvent::Notice { level, message, source });
            }
        });
    }
}
