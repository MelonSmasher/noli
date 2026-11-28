//! Fan-out of what changes on the server to the connections watching it.
//!
//! Durable changes are core journal entries. The core calls the journal
//! hook after each commit, in position order, with its connection lock
//! held; the hub keeps the most recent entries in a ring and announces the
//! new head. Live (ephemeral) agent events are announced the same way, so a
//! stream sees a thread's durable and live changes in the order they
//! happened.
//!
//! Announcements are routed only to the streams they concern: the shell
//! channel gets commits with shell entries, a thread's channel gets commits
//! with that thread's entries and its live events. Every send happens under
//! one routing lock, so each channel carries exactly the global announcement
//! order restricted to what it concerns. A commit's [`HubEvent::Head`]
//! carries the head before it: nothing between that and the subscriber's
//! previous announcement concerned it, so a caught-up stream may skip
//! ahead without reading those positions.
//!
//! Streams pull durable entries (from the ring, or from SQLite when they
//! need older ones), so a stream that misses an announcement still misses
//! no change. A stream that lags behind its channel resends the thread's
//! whole live state instead of the live events it lost.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use noli_core::{Core, CoreError, Cursor, JournalEntry, JournalFilter, ThreadId};
use noli_ui_api::LiveEvent;
use parking_lot::Mutex;
use tokio::sync::{broadcast, watch};

/// How many recent journal entries are kept in memory.
pub const RING_ENTRIES: usize = 20_000;
/// Slots per channel, allocated up front (24-byte events). Each channel
/// carries one thread's (or the shell's) traffic, where the former single
/// channel carried everything in 8192 slots of 208 bytes. Only a stream task
/// that isn't scheduled falls this far behind; it then resends live state,
/// so this bounds memory, not correctness.
const CHANNEL_CAPACITY: usize = 4_096;

/// One announcement.
#[derive(Debug, Clone)]
pub enum HubEvent {
    /// A commit took the journal from `before` to `head`.
    Head { before: Cursor, head: Cursor },
    /// Shared by the thread's receivers; each takes its own copy only if
    /// another still holds it.
    Live(Arc<LiveEvent>),
}

#[derive(Debug)]
pub struct Hub {
    ring: Mutex<Ring>,
    head: watch::Sender<Cursor>,
    settings: watch::Sender<Cursor>,
    routes: Arc<Mutex<Routes>>,
    #[cfg(test)]
    pub(crate) probe: Probe,
}

/// Issue #43 measurement counters (tests only).
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct Probe {
    pub ring_calls: std::sync::atomic::AtomicU64,
    /// Ring entries compared by [`Hub::entries_after`] (seek and scan).
    pub ring_scanned: std::sync::atomic::AtomicU64,
    /// Hub events received, by stream kind: shell, thread, workspace.
    pub wakeups: [std::sync::atomic::AtomicU64; 3],
    /// Opt-in observation of actual workspace-stream consumption, not publication.
    pub workspace_events: Mutex<Option<tokio::sync::mpsc::Sender<HubEvent>>>,
    pub workspace_ready: tokio::sync::Notify,
}

#[derive(Debug)]
struct Ring {
    /// In position order (the hook's order); a commit's entries may share
    /// a position.
    entries: VecDeque<JournalEntry>,
    /// The ring holds every entry with a position above this.
    covers_after: Cursor,
}

#[derive(Debug)]
struct Routes {
    shell: broadcast::Sender<HubEvent>,
    /// Only threads someone watches; the last subscription drops its channel.
    threads: HashMap<Arc<str>, broadcast::Sender<HubEvent>>,
}

impl Routes {
    fn thread(&mut self, thread: &str) -> (Arc<str>, broadcast::Receiver<HubEvent>) {
        if let Some((key, channel)) = self.threads.get_key_value(thread) {
            return (key.clone(), channel.subscribe());
        }
        let key: Arc<str> = Arc::from(thread);
        let (channel, receiver) = broadcast::channel(CHANNEL_CAPACITY);
        self.threads.insert(key.clone(), channel);
        (key, receiver)
    }

    fn send_thread(&mut self, thread: &str, event: HubEvent) {
        if let Some(channel) = self.threads.get(thread)
            && channel.send(event).is_err()
        {
            self.threads.remove(thread);
        }
    }
}

/// A receiver whose lifetime owns its route. Receivers cannot escape this guard.
#[derive(Debug)]
pub struct Subscription {
    receiver: Option<broadcast::Receiver<HubEvent>>,
    route: Option<(Arc<Mutex<Routes>>, Arc<str>)>,
}

impl Subscription {
    pub async fn recv(&mut self) -> Result<HubEvent, broadcast::error::RecvError> {
        match &mut self.receiver {
            Some(receiver) => receiver.recv().await,
            None => Err(broadcast::error::RecvError::Closed),
        }
    }

    #[cfg(test)]
    pub fn try_recv(&mut self) -> Result<HubEvent, broadcast::error::TryRecvError> {
        match &mut self.receiver {
            Some(receiver) => receiver.try_recv(),
            None => Err(broadcast::error::TryRecvError::Closed),
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some((routes, thread)) = &self.route {
            // Subscribe and final-receiver removal share a lock: a concurrent
            // subscriber either keeps this channel alive or creates a new one.
            let mut routes = routes.lock();
            drop(self.receiver.take());
            if routes.threads.get(thread.as_ref()).is_some_and(|channel| channel.receiver_count() == 0) {
                routes.threads.remove(thread.as_ref());
            }
        }
    }
}

impl Hub {
    /// Installs the journal hook. Must run before anything writes to
    /// `core`, so the ring covers every entry after `core.head()`.
    pub fn install(core: &Core) -> Result<Arc<Hub>, CoreError> {
        let head = core.head()?;
        let hub = Arc::new(Hub {
            ring: Mutex::new(Ring {
                entries: VecDeque::new(),
                covers_after: head,
            }),
            head: watch::channel(head).0,
            settings: watch::channel(core.settings()?.1).0,
            routes: Arc::new(Mutex::new(Routes {
                shell: broadcast::channel(CHANNEL_CAPACITY).0,
                threads: HashMap::new(),
            })),
            #[cfg(test)]
            probe: Probe::default(),
        });
        let weak = Arc::downgrade(&hub);
        core.set_journal_hook(Arc::new(move |entries: &[JournalEntry]| {
            if let Some(hub) = weak.upgrade() {
                hub.append(entries);
            }
        }));
        Ok(hub)
    }

    /// Runs inside the core's commit: memory only, no I/O.
    fn append(&self, entries: &[JournalEntry]) {
        let Some(last) = entries.last().map(JournalEntry::position) else {
            return;
        };
        {
            let mut ring = self.ring.lock();
            ring.entries.extend(entries.iter().cloned());
            while ring.entries.len() > RING_ENTRIES {
                if let Some(old) = ring.entries.pop_front() {
                    ring.covers_after = old.position();
                }
            }
        }
        if let Some(settings) = entries
            .iter()
            .rev()
            .find(|e| matches!(e, JournalEntry::Settings { .. }))
        {
            self.settings.send_replace(settings.position());
        }
        let mut routes = self.routes.lock();
        let before = self.head.send_replace(last);
        let event = HubEvent::Head { before, head: last };
        if entries.iter().any(|e| selects(JournalFilter::Shell, e)) {
            // No receivers is fine: nobody is watching.
            let _ = routes.shell.send(event.clone());
        }
        if routes.threads.is_empty() {
            return;
        }
        // A commit names few threads; announce once to each.
        let mut announced: Vec<&ThreadId> = Vec::new();
        for thread in entries.iter().filter_map(JournalEntry::thread_id) {
            if !announced.contains(&thread) {
                announced.push(thread);
                routes.send_thread(thread.as_str(), event.clone());
            }
        }
    }

    /// Commits with shell entries (projects, thread summaries, clones).
    pub fn subscribe_shell(&self) -> Subscription {
        Subscription { receiver: Some(self.routes.lock().shell.subscribe()), route: None }
    }

    /// Commits with `thread`'s summary or timeline entries, and its live
    /// events, in the order they happened.
    pub fn subscribe_thread(&self, thread: &str) -> Subscription {
        let mut routes = self.routes.lock();
        let (key, receiver) = routes.thread(thread);
        Subscription { receiver: Some(receiver), route: Some((self.routes.clone(), key)) }
    }

    pub fn current_head(&self) -> Cursor {
        *self.head.borrow()
    }

    /// The settings revision, changing with every settings change.
    pub fn settings(&self) -> watch::Receiver<Cursor> {
        self.settings.subscribe()
    }

    pub fn publish_live(&self, thread: &str, event: LiveEvent) {
        let mut routes = self.routes.lock();
        if routes.threads.contains_key(thread) {
            routes.send_thread(thread, HubEvent::Live(Arc::new(event)));
        }
    }

    /// Up to `limit` entries after `after` that match `filter`, oldest first:
    /// from memory while the ring still covers `after`, else from SQLite.
    pub fn entries_after(
        &self,
        core: &Core,
        after: Cursor,
        filter: JournalFilter<'_>,
        limit: usize,
    ) -> Result<Vec<JournalEntry>, CoreError> {
        {
            let ring = self.ring.lock();
            if after >= ring.covers_after {
                #[cfg(test)]
                self.probe.ring_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // Positions only grow along the ring: seek past `after`,
                // keeping every entry of a position above it.
                let start = ring.entries.partition_point(|e| {
                    #[cfg(test)]
                    self.probe.ring_scanned.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    e.position() <= after
                });
                let entries = ring.entries.range(start..);
                #[cfg(test)]
                let entries = entries.inspect(|_| {
                    self.probe.ring_scanned.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                });
                return Ok(entries
                    .filter(|e| selects(filter, e))
                    .take(limit)
                    .cloned()
                    .collect());
            }
        }
        core.journal_after(after, filter, limit)
    }

    /// Announcements not yet taken by some receiver (tests only).
    #[cfg(test)]
    pub(crate) fn pending(&self) -> usize {
        let routes = self.routes.lock();
        routes.shell.len() + routes.threads.values().map(broadcast::Sender::len).sum::<usize>()
    }

    /// Receivers on all channels, and thread channels kept (tests only).
    #[cfg(test)]
    pub(crate) fn subscribers(&self) -> (usize, usize) {
        let routes = self.routes.lock();
        let threads: usize = routes.threads.values().map(broadcast::Sender::receiver_count).sum();
        (routes.shell.receiver_count() + threads, routes.threads.len())
    }
}

/// The ring's version of the core's [`JournalFilter`].
fn selects(filter: JournalFilter<'_>, entry: &JournalEntry) -> bool {
    match filter {
        JournalFilter::All => true,
        JournalFilter::Shell => matches!(
            entry,
            JournalEntry::Project { .. }
                | JournalEntry::ProjectRemoved { .. }
                | JournalEntry::Thread { .. }
                | JournalEntry::CloneFinished { .. }
        ),
        JournalFilter::Thread(id) => match entry {
            JournalEntry::Thread { thread_id, .. } | JournalEntry::Timeline { thread_id, .. } | JournalEntry::Queued { thread_id, .. } => {
                thread_id == id
            }
            _ => false,
        },
        JournalFilter::Settings => matches!(entry, JournalEntry::Settings { .. }),
    }
}

/// An owned [`JournalFilter`], for stream tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    Shell,
    Thread(ThreadId),
}

impl Selection {
    pub fn filter(&self) -> JournalFilter<'_> {
        match self {
            Selection::Shell => JournalFilter::Shell,
            Selection::Thread(id) => JournalFilter::Thread(id),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use noli_core::{CommandId, DecidedEvent, ProjectId};
    use noli_ui_api::{ApprovalMode, ThreadSettings, Workspace, WorkspaceKind};

    fn create(core: &Core, thread: &ThreadId, project: &str) {
        let project = ProjectId::new(project);
        core.apply(Some(thread), &CommandId::generate(), vec![
            DecidedEvent::ProjectAdded {
                project_id: project.clone(), name: "p".into(), path: format!("/tmp/{}", project.as_str()),
                is_git: false, default_branch: None,
            },
            DecidedEvent::ThreadCreated {
                project_id: Some(project), title: "t".into(),
                workspace: Workspace { kind: WorkspaceKind::Checkout, path: "/tmp".into(), branch: None, base: None },
                settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None },
            },
        ], vec![]).unwrap();
    }

    fn rename(core: &Core, thread: &ThreadId, title: &str) {
        core.apply(Some(thread), &CommandId::generate(), vec![DecidedEvent::ThreadRenamed { title: title.into() }], vec![]).unwrap();
    }

    /// The previous front walk, as the reference result.
    fn scanned(hub: &Hub, after: Cursor, filter: JournalFilter<'_>, limit: usize) -> Vec<JournalEntry> {
        hub.ring.lock().entries.iter()
            .filter(|e| e.position() > after && selects(filter, e))
            .take(limit).cloned().collect()
    }

    fn timeline(position: u64, thread: &str, item: &str) -> JournalEntry {
        JournalEntry::Timeline { position: Cursor(position), thread_id: ThreadId::new(thread), item_id: item.into() }
    }

    #[test]
    fn seek_matches_the_front_walk_for_every_cursor_filter_and_limit() {
        let core = Core::open_in_memory().unwrap();
        let hub = Hub::install(&core).unwrap();
        let (a, b) = (ThreadId::new("a"), ThreadId::new("b"));
        create(&core, &a, "pa");
        create(&core, &b, "pb");
        for i in 0..20 {
            rename(&core, if i % 3 == 0 { &a } else { &b }, &format!("t{i}"));
        }
        let head = hub.current_head();
        for after in 0..=head.0 + 1 {
            for filter in [JournalFilter::All, JournalFilter::Shell, JournalFilter::Thread(&a), JournalFilter::Thread(&b)] {
                for limit in [1, 2, 7, 512] {
                    let after = Cursor(after);
                    let seek = hub.entries_after(&core, after, filter, limit).unwrap();
                    assert_eq!(seek, scanned(&hub, after, filter, limit), "after {after:?} limit {limit}");
                    // The ring and SQLite agree too.
                    assert_eq!(seek, core.journal_after(after, filter, limit).unwrap());
                }
            }
        }
    }

    #[test]
    fn entries_sharing_a_position_are_all_kept_after_the_seek() {
        let core = Core::open_in_memory().unwrap();
        let hub = Hub::install(&core).unwrap();
        // One commit's batch can share a position; keep every entry of a
        // position above the cursor, none at or below it.
        let batch = [
            timeline(5, "t", "x"), timeline(5, "t", "y"),
            timeline(6, "t", "z"), timeline(6, "u", "w"), timeline(6, "t", "v"),
            timeline(8, "t", "q"),
        ];
        hub.append(&batch[..2]);
        hub.append(&batch[2..5]);
        hub.append(&batch[5..]);
        let t = ThreadId::new("t");
        for after in 0..=9 {
            for limit in [1, 2, 3, 10] {
                assert_eq!(
                    hub.entries_after(&core, Cursor(after), JournalFilter::Thread(&t), limit).unwrap(),
                    scanned(&hub, Cursor(after), JournalFilter::Thread(&t), limit),
                );
            }
        }
        let after5 = hub.entries_after(&core, Cursor(5), JournalFilter::All, 10).unwrap();
        assert_eq!(after5, batch[2..].to_vec());
        let after4 = hub.entries_after(&core, Cursor(4), JournalFilter::Thread(&t), 10).unwrap();
        assert_eq!(after4, vec![batch[0].clone(), batch[1].clone(), batch[2].clone(), batch[4].clone(), batch[5].clone()]);
    }

    #[test]
    fn seek_cost_is_logarithmic_in_the_ring() {
        let core = Core::open_in_memory().unwrap();
        let hub = Hub::install(&core).unwrap();
        let entries: Vec<_> = (1..=RING_ENTRIES as u64).map(|p| timeline(p, "t", "i")).collect();
        hub.append(&entries);
        let probe = |after: u64| {
            let before = hub.probe.ring_scanned.load(std::sync::atomic::Ordering::Relaxed);
            let got = hub.entries_after(&core, Cursor(after), JournalFilter::All, 4).unwrap();
            assert_eq!(got, entries[after as usize..(after as usize + 4).min(entries.len())].to_vec());
            hub.probe.ring_scanned.load(std::sync::atomic::Ordering::Relaxed) - before
        };
        // Tail of a full ring: the front walk compared ~20k entries.
        let tail = probe(RING_ENTRIES as u64 - 4);
        assert!(tail <= 20, "{tail} comparisons");
        assert!(probe(0) <= 20);
        assert!(probe(10_000) <= 20);
    }

    #[test]
    fn eviction_moves_coverage_and_falls_back_to_sqlite_exactly() {
        let core = Core::open_in_memory().unwrap();
        let start = core.head().unwrap();
        let hub = Hub::install(&core).unwrap();
        let a = ThreadId::new("a");
        create(&core, &a, "pa");
        for i in 0..(RING_ENTRIES + 10) {
            rename(&core, &a, &format!("t{i}"));
        }
        let (covers, oldest) = {
            let ring = hub.ring.lock();
            (ring.covers_after, ring.entries.front().unwrap().position())
        };
        assert_eq!(hub.ring.lock().entries.len(), RING_ENTRIES);
        assert!(covers > start && covers < oldest);
        for after in [start, Cursor(covers.0 - 1), covers, oldest, Cursor(oldest.0 + 3)] {
            for filter in [JournalFilter::All, JournalFilter::Shell, JournalFilter::Thread(&a)] {
                assert_eq!(
                    hub.entries_after(&core, after, filter, 64).unwrap(),
                    core.journal_after(after, filter, 64).unwrap(),
                    "after {after:?}",
                );
            }
        }
    }

    fn drain(rx: &mut Subscription) -> Vec<HubEvent> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn announcements_reach_only_their_streams_in_global_order() {
        let core = Core::open_in_memory().unwrap();
        let hub = Hub::install(&core).unwrap();
        let (a, b) = (ThreadId::new("a"), ThreadId::new("b"));
        create(&core, &a, "pa");
        create(&core, &b, "pb");
        let mut shell = hub.subscribe_shell();
        let mut thread_a = hub.subscribe_thread("a");
        let mut thread_b = hub.subscribe_thread("b");
        let mut workspace_b = hub.subscribe_thread("b");
        let h0 = hub.current_head();
        hub.publish_live("a", LiveEvent::ToolEnded { call_id: "1".into(), is_error: false, interruption: None });
        rename(&core, &a, "a1");
        let h1 = hub.current_head();
        hub.publish_live("a", LiveEvent::ToolEnded { call_id: "2".into(), is_error: false, interruption: None });
        hub.publish_live("b", LiveEvent::ToolEnded { call_id: "3".into(), is_error: true, interruption: None });
        rename(&core, &b, "b1");
        let h2 = hub.current_head();
        // Live events of unwatched threads go nowhere and keep no channel.
        hub.publish_live("c", LiveEvent::ToolEnded { call_id: "4".into(), is_error: false, interruption: None });
        let shape = |events: Vec<HubEvent>| events.into_iter().map(|e| match e {
            HubEvent::Head { before, head } => format!("head {}..{}", before.0, head.0),
            HubEvent::Live(live) => match &*live {
                LiveEvent::ToolEnded { call_id, .. } => format!("live {call_id}"),
                other => panic!("{other:?}"),
            },
        }).collect::<Vec<_>>();
        assert_eq!(shape(drain(&mut thread_a)), [
            "live 1".to_owned(), format!("head {}..{}", h0.0, h1.0), "live 2".to_owned(),
        ]);
        let expected_b = ["live 3".to_owned(), format!("head {}..{}", h1.0, h2.0)];
        assert_eq!(shape(drain(&mut thread_b)), expected_b);
        assert_eq!(shape(drain(&mut workspace_b)), expected_b, "the workspace stream still sees its thread's ToolEnded");
        assert_eq!(shape(drain(&mut shell)), [format!("head {}..{}", h0.0, h1.0), format!("head {}..{}", h1.0, h2.0)]);
        assert_eq!(hub.subscribers(), (4, 2));
        drop((thread_a, thread_b, workspace_b));
        assert_eq!(hub.subscribers(), (1, 0), "quiet routes disappear immediately");
        let _resubscribed = hub.subscribe_thread("d");
        assert_eq!(hub.subscribers(), (2, 1), "channels without receivers are dropped");
    }

    #[test]
    fn final_subscription_drop_races_safely_with_resubscribe() {
        let core = Core::open_in_memory().unwrap();
        let hub = Hub::install(&core).unwrap();
        for _ in 0..100 {
            let original = hub.subscribe_thread("a");
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let drop_barrier = barrier.clone();
            let closer = std::thread::spawn(move || {
                drop_barrier.wait();
                drop(original);
            });
            barrier.wait();
            let mut replacement = hub.subscribe_thread("a");
            closer.join().unwrap();
            assert_eq!(hub.subscribers(), (1, 1));
            hub.publish_live("a", LiveEvent::ToolEnded { call_id: "resubscribed".into(), is_error: false, interruption: None });
            assert!(matches!(replacement.try_recv(), Ok(HubEvent::Live(_))));
            drop(replacement);
            assert_eq!(hub.subscribers(), (0, 0));
        }
    }

    #[test]
    fn a_lagging_receiver_is_told_and_others_are_unaffected() {
        let core = Core::open_in_memory().unwrap();
        let hub = Hub::install(&core).unwrap();
        let mut slow = hub.subscribe_thread("a");
        let mut other = hub.subscribe_thread("b");
        for i in 0..CHANNEL_CAPACITY + 5 {
            hub.publish_live("a", LiveEvent::ToolEnded { call_id: i.to_string(), is_error: false, interruption: None });
        }
        hub.publish_live("b", LiveEvent::ToolEnded { call_id: "b".into(), is_error: false, interruption: None });
        assert!(matches!(slow.try_recv(), Err(broadcast::error::TryRecvError::Lagged(5))));
        assert!(matches!(other.try_recv(), Ok(HubEvent::Live(_))));
        assert!(other.try_recv().is_err());
    }

    #[test]
    fn simultaneous_publication_keeps_one_order_per_channel() {
        let core = Arc::new(Core::open_in_memory().unwrap());
        let hub = Hub::install(&core).unwrap();
        let a = ThreadId::new("a");
        create(&core, &a, "pa");
        let mut first = hub.subscribe_thread("a");
        let mut second = hub.subscribe_thread("a");
        let writers: Vec<_> = (0..4).map(|w| {
            let (core, hub, a) = (core.clone(), hub.clone(), a.clone());
            std::thread::spawn(move || for i in 0..100 {
                if i % 2 == 0 {
                    rename(&core, &a, &format!("{w}-{i}"));
                } else {
                    hub.publish_live("a", LiveEvent::ToolEnded { call_id: format!("{w}-{i}"), is_error: false, interruption: None });
                }
            })
        }).collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let (first, second) = (drain(&mut first), drain(&mut second));
        assert_eq!(first.len(), 400);
        let key = |e: &HubEvent| format!("{e:?}");
        assert_eq!(first.iter().map(key).collect::<Vec<_>>(), second.iter().map(key).collect::<Vec<_>>());
        // Heads chain without gaps: each commit starts where the last ended.
        let heads: Vec<_> = first.iter().filter_map(|e| match e {
            HubEvent::Head { before, head } => Some((*before, *head)),
            HubEvent::Live(_) => None,
        }).collect();
        assert_eq!(heads.len(), 200);
        for pair in heads.windows(2) {
            assert_eq!(pair[0].1, pair[1].0);
        }
    }
}
