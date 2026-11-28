//! Issue #43 measurement: unrelated stream wakeups, ring comparisons,
//! subscribers and supervisor timers through the real runtime, hub and
//! stream tasks (fake agent, in-memory database). Prints `HUB43` lines;
//! run with `cargo test -p noli-server --lib hub_profile -- --nocapture`.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use noli_adapter_fake::FakeAgent;
use noli_core::{CommandId, Core, DecidedEvent, ThreadId};
use noli_protocol::{Agent, AgentEvent, ContentBlock, DeltaKind, EntryContent, HistoryEntry, NativeEntryId, NativeMessageId};
use noli_ui_api as ui;
use noli_wire::{Limits, RequestId};
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::connection::Registry;
use super::streams::{self, Credit, StreamCtx};
use super::{Shared, Sessions};
use crate::auth::{Authenticator, NoTokens};
use crate::hub::Hub;
use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};

pub(crate) struct Fixture {
    pub shared: Arc<Shared>,
    pub agents: Arc<Mutex<Vec<FakeAgent>>>,
    _dir: tempfile::TempDir,
    cancel: CancellationToken,
    next: std::sync::atomic::AtomicU64,
}

/// Frames one stream sent, as text.
pub(crate) type Frames = Arc<Mutex<Vec<String>>>;

impl Fixture {
    pub fn new() -> Self {
        Self::with_live_probe(|_| {})
    }

    fn with_live_probe(observe: impl Fn(&ui::LiveEvent) + Send + Sync + 'static) -> Self {
        let dir = tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let core = Arc::new(Core::open_in_memory().unwrap());
        let hub = Hub::install(&core).unwrap();
        let live_hub = hub.clone();
        let agents = Arc::new(Mutex::new(Vec::new()));
        let captured = agents.clone();
        let runtime = Runtime::with_factory(
            core.clone(),
            RuntimeConfig {
                identity: ServerIdentity { server_id: "hub43".into(), server_version: "0".into(), started_ms: 0 },
                data_dir: dir.path().into(),
                host: noli_host::Host::local(),
                launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()),
                omp_path: None,
                secrets: Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json"))),
                live: Arc::new(move |thread, event| {
                    observe(&event);
                    live_hub.publish_live(thread, event);
                }),
            },
            Arc::new(move |_| {
                let agent = FakeAgent::new();
                captured.lock().push(agent.clone());
                Arc::new(agent) as Arc<dyn Agent>
            }),
        )
        .unwrap();
        let auth = Authenticator::for_current_user(Arc::new(NoTokens)).unwrap();
        let shared = Arc::new(Shared {
            runtime,
            core,
            hub,
            sessions: Sessions::new(auth.tokens().clone()),
            auth,
            inflight: Arc::default(),
            descriptor: noli_wire::ServerDescriptor {
                wire_versions: vec![noli_wire::WIRE_VERSION],
                server_version: "0".into(),
                server_id: "hub43".into(),
                label: "hub43".into(),
                hostname: "hub43".into(),
                os: "linux".into(),
                arch: "x86_64".into(),
                auth: noli_wire::AuthDescriptor { methods: vec![] },
                ui_api_versions: noli_wire::VersionRange::UI_API.versions(),
                features: noli_wire::features::feature_names(),
            },
            limits: Limits::DEFAULT,
            shutdown: CancellationToken::new(),
        });
        Self { shared, agents, _dir: dir, cancel: CancellationToken::new(), next: 1.into() }
    }

    /// A projectless thread (temporary workspace: no Git observation).
    pub fn thread(&self, title: &str) -> String {
        let id = ThreadId::generate();
        let workspace = crate::temporary_workspace::create(id.as_str()).unwrap();
        self.shared.core.apply(Some(&id), &CommandId::generate(), vec![DecidedEvent::ThreadCreated {
            project_id: None,
            title: title.into(),
            workspace,
            settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None },
        }], vec![]).unwrap();
        id.to_string()
    }

    /// Opens a stream through the real stream task with unlimited credit.
    pub fn open(&self, request: ui::StreamRequest) -> Frames {
        self.open_projected(request, noli_wire::features::Projection::ALL)
    }

    /// [`Self::open`] for a client that negotiated only some features.
    pub fn open_projected(&self, request: ui::StreamRequest, projection: noli_wire::features::Projection) -> Frames {
        let (out, mut rx) = mpsc::channel::<String>(1024);
        let frames: Frames = Arc::default();
        let sink = frames.clone();
        tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                sink.lock().push(frame);
            }
        });
        let ctx = StreamCtx {
            shared: self.shared.clone(),
            id: RequestId(self.next.fetch_add(1, Ordering::Relaxed)),
            token: 0,
            out,
            credit: Arc::new(Credit::new(u32::MAX)),
            cancel: self.cancel.child_token(),
            registry: Arc::new(Registry::default()),
            session_id: "hub43".into(),
            projection,
        };
        tokio::spawn(streams::run(ctx, request));
        frames
    }

    /// Starts a thread's (fake) agent through the real send path.
    pub async fn start(&self, thread: &str) -> FakeAgent {
        let before = self.agents.lock().len();
        self.shared.runtime.send(thread, "go".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        self.shared.runtime.wait_accepted_effects(thread).await.unwrap();
        let agents = self.agents.lock();
        assert_eq!(agents.len(), before + 1, "one supervisor/agent per newly visited thread");
        agents[before].clone()
    }

    pub fn stop(&self) {
        self.cancel.cancel();
    }
}

pub(crate) async fn settle() {
    // Real stream tasks run on other workers; give them time to drain.
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) fn delta(i: usize) -> AgentEvent {
    AgentEvent::MessageDelta { message: NativeMessageId::new("a-reply"), block: 0, kind: DeltaKind::Text, text: format!("token {i} ") }
}

pub(crate) fn history(i: usize) -> AgentEvent {
    AgentEvent::HistoryAppended { entry: HistoryEntry {
        id: NativeEntryId::new(format!("a-{i}")),
        parent: (i > 0).then(|| NativeEntryId::new(format!("a-{}", i - 1))),
        timestamp_ms: None,
        content: EntryContent::AssistantMessage { blocks: vec![ContentBlock::Text { text: format!("Background reply {i}") }], model: None, response_id: None, stop: None, error: None, usage: None },
    } }
}

fn counters(hub: &Hub) -> [u64; 4] {
    let p = &hub.probe;
    [
        p.wakeups[0].load(Ordering::Relaxed),
        p.wakeups[1].load(Ordering::Relaxed),
        p.wakeups[2].load(Ordering::Relaxed),
        p.ring_scanned.load(Ordering::Relaxed),
    ]
}

fn diff(a: [u64; 4], b: [u64; 4]) -> [u64; 4] {
    std::array::from_fn(|i| b[i] - a[i])
}

/// The issue-note shape: A replies in the background while shell, B's
/// thread stream and B's workspace stream are open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_profile_background_a_foreground_b() {
    let f = Fixture::new();
    let a = f.thread("A — background replies");
    let b = f.thread("B — selected");
    let agent = f.start(&a).await;
    let shell = f.open(ui::StreamRequest::Shell { after: None });
    let thread_b = f.open(ui::StreamRequest::Thread { thread_id: b.clone(), after: None });
    let workspace_b = f.open(ui::StreamRequest::Workspace { thread_id: b.clone() });
    settle().await;
    let hub = &f.shared.hub;
    let b_frames = thread_b.lock().len();
    let (subscribers, channels) = hub.subscribers();

    let start = counters(hub);
    for i in 0..2000 {
        agent.push_event(delta(i));
    }
    settle().await;
    let live = diff(start, counters(hub));

    let start = counters(hub);
    for i in 0..200 {
        agent.push_event(history(i));
    }
    settle().await;
    let durable = diff(start, counters(hub));

    assert_eq!(thread_b.lock().len(), b_frames, "B's thread stream sends nothing for A");
    println!(
        "HUB43 background_a_foreground_b subscribers={subscribers} thread_channels={channels} \
         live2000: shell_wakeups={} thread_b_wakeups={} workspace_b_wakeups={} \
         | durable200: shell_wakeups={} thread_b_wakeups={} workspace_b_wakeups={} ring_scanned={} \
         | shell_frames={} pending={}",
        live[0], live[1], live[2],
        durable[0], durable[1], durable[2], durable[3],
        shell.lock().len(), hub.pending(),
    );
    drop(workspace_b);
    f.stop();
}

/// Many background threads: wakeups of streams on idle threads while
/// several others reply, and the ring cost of a stream that resumes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_profile_many_streams() {
    const THREADS: usize = 16;
    let f = Fixture::new();
    let threads: Vec<String> = (0..THREADS).map(|i| f.thread(&format!("T{i}"))).collect();
    let mut agents = Vec::new();
    for thread in &threads[..4] {
        agents.push(f.start(thread).await);
    }
    let active_threads = threads[..agents.len()].to_vec();
    let bindings = f.shared.runtime.transcript_read(move |runtime| active_threads.into_iter().map(|thread| {
        let thread = ThreadId::new(thread);
        let binding = runtime.core().latest_binding(&thread).unwrap().unwrap().id;
        (thread, binding)
    }).collect::<Vec<_>>()).await.unwrap();
    // One thread stream per idle thread (as several windows/machines would).
    let idle_streams: Vec<_> = threads[4..].iter().map(|thread| {
        f.open(ui::StreamRequest::Thread { thread_id: thread.clone(), after: None })
    }).collect();
    for stream in &idle_streams {
        until(stream, |items| items.iter().any(|item| matches!(item,
            ui::StreamItem::Thread(ui::ThreadItem::Synced { .. })))).await;
    }
    let hub = &f.shared.hub;
    let start = counters(hub);
    for i in 0..500 {
        for agent in &agents {
            agent.push_event(delta(i));
        }
    }
    for i in 0..50 {
        for agent in &agents {
            agent.push_event(history(i));
        }
    }
    // Enqueueing native events does not mean their journal publications ran.
    // Observe the last entry on every producer before sampling the hub counters.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let bindings = bindings.clone();
            let published = f.shared.runtime.transcript_read(move |runtime| bindings.iter().all(|(thread, binding)| {
                runtime.core().recent_entries(thread, binding, 1).unwrap().pop().as_ref().map(|entry| entry.as_str()) == Some("a-49")
            })).await.unwrap();
            if published { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("all active threads must publish their final native entries");
    let busy = diff(start, counters(hub));

    // A thread stream resuming from early in a full ring.
    let head = hub.current_head();
    let resumed_from = noli_core::Cursor(head.0.saturating_sub(4));
    let calls = hub.probe.ring_calls.load(Ordering::Relaxed);
    let scanned = hub.probe.ring_scanned.load(Ordering::Relaxed);
    let resumed = f.open(ui::StreamRequest::Thread { thread_id: threads[0].clone(), after: Some(resumed_from) });
    until(&resumed, |items| items.iter().any(|item| matches!(item,
        ui::StreamItem::Thread(ui::ThreadItem::Synced { .. })))).await;
    let resume_calls = hub.probe.ring_calls.load(Ordering::Relaxed) - calls;
    let resume_scanned = hub.probe.ring_scanned.load(Ordering::Relaxed) - scanned;
    assert!(!resumed.lock().is_empty());
    println!(
        "HUB43 many_streams idle_thread_streams={} idle_wakeups={} ring_scanned={} \
         | resume_tail4: ring_calls={resume_calls} ring_scanned={resume_scanned} head={}",
        THREADS - 4, busy[1], busy[3], head.0,
    );
    f.stop();
}

/// Supervisors across many visited threads: count, revisit reuse and
/// timer wakeups while every agent is idle.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_profile_visited_supervisors() {
    const VISITED: usize = 40;
    let f = Fixture::new();
    let threads: Vec<String> = (0..VISITED).map(|i| f.thread(&format!("V{i}"))).collect();
    let runtime = &f.shared.runtime;
    for thread in &threads {
        f.start(thread).await;
    }
    let first = runtime.supervisor_count();
    // Revisit: the same supervisors are reused, no new agents.
    for thread in &threads {
        runtime.send(thread, "again".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
        runtime.wait_accepted_effects(thread).await.unwrap();
        assert_eq!(runtime.live(thread).process, ui::ProcessState::Live);
    }
    assert_eq!(runtime.supervisor_count(), first);
    assert_eq!(f.agents.lock().len(), VISITED);
    settle().await;
    // Just after every thread's turn ended, then once fully quiet.
    let before = runtime.progress_wakeups.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let after_turns = runtime.progress_wakeups.load(Ordering::Relaxed) - before;
    let before = runtime.progress_wakeups.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let idle = runtime.progress_wakeups.load(Ordering::Relaxed) - before;
    // Every supervisor still serves its live agent after the timers parked.
    for thread in &threads {
        runtime.send(thread, "third".into(), vec![], ui::PromptDelivery::Prompt).await.unwrap();
    }
    assert_eq!(runtime.supervisor_count(), VISITED);
    let tasks = tokio::runtime::Handle::current().metrics().num_alive_tasks();
    println!(
        "HUB43 visited_supervisors visited={VISITED} supervisors={} agents={} alive_tasks={tasks} \
         supervisor_bytes={} timer_wakeups_first3s_after_turns={after_turns} timer_wakeups_next3s_idle={idle}",
        runtime.supervisor_count(), f.agents.lock().len(), std::mem::size_of::<crate::runtime::Supervisor>(),
    );
    println!(
        "HUB43 sizes hub_event_bytes={} live_event_bytes={}",
        std::mem::size_of::<crate::hub::HubEvent>(), std::mem::size_of::<ui::LiveEvent>(),
    );
    f.stop();
}

/// Items a stream sent, decoded, in order.
fn items(frames: &Frames) -> Vec<ui::StreamItem> {
    frames.lock().iter().flat_map(|frame| {
        let value: serde_json::Value = serde_json::from_str(frame).unwrap();
        serde_json::from_value::<Vec<ui::StreamItem>>(value["items"].clone()).unwrap()
    }).collect()
}

/// What a thread stream showed after its snapshot/sync: durable positions
/// and live text, as one ordered trace.
fn trace(items: &[ui::StreamItem]) -> Vec<String> {
    items.iter().filter_map(|item| match item {
        ui::StreamItem::Thread(ui::ThreadItem::Timeline { position, item }) => Some(format!("timeline {} {}", position.0, item.id)),
        ui::StreamItem::Thread(ui::ThreadItem::Summary { position, .. }) => Some(format!("summary {}", position.0)),
        ui::StreamItem::Thread(ui::ThreadItem::Live { event: ui::LiveEvent::StreamDelta { text, .. } }) => Some(format!("live {text}")),
        _ => None,
    }).collect()
}

async fn until(frames: &Frames, done: impl Fn(&[ui::StreamItem]) -> bool) -> Vec<ui::StreamItem> {
    for _ in 0..500 {
        let items = items(frames);
        if done(&items) {
            return items;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("stream never reached the expected state: {:?}", trace(&items(frames)));
}

fn has(text: &str) -> impl Fn(&[ui::StreamItem]) -> bool + '_ {
    move |items| trace(items).iter().any(|line| line.contains(text))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_snapshots_and_positioned_replay_preserve_replacements_and_thread_isolation() {
    let f = Fixture::new();
    let a = f.thread("Queue A");
    let b = f.thread("Queue B");
    let a_id = ThreadId::new(&a);
    let message = |id: &str| ui::QueuedMessage {
        id: id.into(), text: format!("Message {id}"), context_source: Some(format!("Source {id}")),
        images: vec![], created_ms: 1, updated_ms: 1,
    };
    f.shared.core.decide(&a_id, &[
        DecidedEvent::QueuedMessageAdded { message: message("first") },
        DecidedEvent::QueuedMessageAdded { message: message("second") },
        DecidedEvent::MessageQueueHeld { reason: ui::QueueHold::Restarted },
    ]).unwrap();
    let initial = f.shared.core.message_queue(&a_id).unwrap();
    let thread = f.open(ui::StreamRequest::Thread { thread_id: a.clone(), after: None });
    let shell = f.open(ui::StreamRequest::Shell { after: None });
    let other = f.open(ui::StreamRequest::Thread { thread_id: b.clone(), after: None });
    let synced = |items: &[ui::StreamItem]| items.iter().any(|item| matches!(item,
        ui::StreamItem::Thread(ui::ThreadItem::Synced { .. }) | ui::StreamItem::Shell(ui::ShellItem::Synced { .. })));
    let first = until(&thread, synced).await;
    assert!(first.iter().any(|item| matches!(item,
        ui::StreamItem::Thread(ui::ThreadItem::Snapshot { snapshot, .. }) if snapshot.queued == initial)));
    until(&shell, synced).await;
    until(&other, synced).await;
    let baseline = f.shared.core.head().unwrap();
    let mut expected = Vec::new();
    for event in [
        DecidedEvent::QueuedMessageEdited {
            id: "first".into(), text: "Edited first".into(), context_source: None, images: vec![],
        },
        DecidedEvent::QueuedMessageMoved { id: "second".into(), before_id: Some("first".into()) },
        DecidedEvent::QueuedMessageRemoved { id: "first".into() },
        DecidedEvent::MessageQueueHeld { reason: ui::QueueHold::Stopped },
        DecidedEvent::MessageQueueResumed,
    ] {
        let before = f.shared.core.head().unwrap();
        f.shared.core.decide(&a_id, &[event]).unwrap();
        expected.extend(f.shared.core.journal_after(before, noli_core::JournalFilter::Thread(&a_id), 100).unwrap().into_iter().filter_map(|entry| match entry {
            noli_core::JournalEntry::Queued { position, queue, .. } => Some((position, queue)),
            _ => None,
        }));
    }
    // A different thread's queue must not leak into A, or into shell items.
    f.shared.core.decide(&ThreadId::new(&b), &[
        DecidedEvent::QueuedMessageAdded { message: message("foreign") },
    ]).unwrap();
    let replacements = |items: &[ui::StreamItem]| items.iter().filter_map(|item| match item {
        ui::StreamItem::Thread(ui::ThreadItem::Queued { position, queue }) => Some((*position, queue.clone())),
        _ => None,
    }).collect::<Vec<_>>();
    let all = until(&thread, |items| replacements(items).len() == expected.len()).await;
    assert_eq!(replacements(&all), expected);
    let other_items = until(&other, |items| !replacements(items).is_empty()).await;
    let foreign = replacements(&other_items);
    assert_eq!(foreign.len(), 1);
    assert_eq!(foreign[0].1.items[0].id, "foreign");
    settle().await;
    assert!(items(&shell).iter().all(|item| matches!(item, ui::StreamItem::Shell(_))));

    // Replay from each durable cut must preserve the historical queue, not
    // substitute today's final projection for earlier replacements.
    for after in std::iter::once(baseline).chain(expected.iter().map(|(position, _)| *position)) {
        let replay = f.open(ui::StreamRequest::Thread { thread_id: a.clone(), after: Some(after) });
        let replayed = until(&replay, synced).await;
        let tail = expected.iter().filter(|(position, _)| *position > after).cloned().collect::<Vec<_>>();
        assert_eq!(replacements(&replayed), tail, "queue replay after {}", after.0);
    }
    let final_snapshot = f.open(ui::StreamRequest::Thread { thread_id: a, after: None });
    let final_items = until(&final_snapshot, synced).await;
    let final_queue = &expected.last().unwrap().1;
    assert!(final_items.iter().any(|item| matches!(item,
        ui::StreamItem::Thread(ui::ThreadItem::Snapshot { snapshot, .. }) if &snapshot.queued == final_queue)));
    f.stop();
}


/// Live deltas and durable history of A interleave exactly as produced on
/// A's stream while B (in the same journal) commits between them; replay
/// from any cursor gives the same durable sequence; unrelated streams see
/// nothing; B's workspace stream still sees B's ToolEnded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn routed_streams_keep_order_replay_and_skip_unrelated_positions() {
    let f = Fixture::new();
    let a = f.thread("A");
    let b = f.thread("B");
    let agent_a = f.start(&a).await;
    let agent_b = f.start(&b).await;
    let stream_a = f.open(ui::StreamRequest::Thread { thread_id: a.clone(), after: None });
    until(&stream_a, |items| items.iter().any(|i| matches!(i, ui::StreamItem::Thread(ui::ThreadItem::Synced { .. })))).await;
    let synced_at = f.shared.hub.current_head();
    let skipped_before = items(&stream_a).len();
    for i in 0..30 {
        // B commits between every A change: A's stream must skip B's
        // positions without losing or reordering any of A's.
        agent_b.push_event(AgentEvent::HistoryAppended { entry: HistoryEntry {
            id: NativeEntryId::new(format!("b-{i}")), parent: (i > 0).then(|| NativeEntryId::new(format!("b-{}", i - 1))),
            timestamp_ms: None, content: EntryContent::AssistantMessage { blocks: vec![ContentBlock::Text { text: "b".into() }], model: None, response_id: None, stop: None, error: None, usage: None },
        } });
        agent_a.push_event(AgentEvent::MessageStarted { message: NativeMessageId::new(format!("m{i}")), role: noli_protocol::MessageRole::Assistant });
        agent_a.push_event(AgentEvent::MessageDelta { message: NativeMessageId::new(format!("m{i}")), block: 0, kind: DeltaKind::Text, text: format!("<{i}>") });
        agent_a.push_event(history(i));
    }
    let all = until(&stream_a, has("a-29")).await;
    let lines = trace(&all[skipped_before..]);
    // Each live delta precedes its own history entry and follows the
    // previous one: the exact production order.
    let order: Vec<&String> = lines.iter().filter(|l| l.starts_with("live") || l.contains(":a-")).collect();
    let mut expected = Vec::new();
    for i in 0..30 {
        expected.push(format!("live <{i}>"));
        expected.push(format!("a-{i}"));
    }
    assert_eq!(order.len(), expected.len(), "{lines:?}");
    for (got, want) in order.iter().zip(&expected) {
        assert!(got.contains(want.as_str()), "{got} vs {want}: {lines:?}");
    }
    let positions: Vec<u64> = all.iter().filter_map(|i| match i {
        ui::StreamItem::Thread(ui::ThreadItem::Timeline { position, .. } | ui::ThreadItem::Summary { position, .. }) => Some(position.0),
        _ => None,
    }).collect();
    assert!(positions.windows(2).all(|w| w[0] <= w[1]), "positions never go back: {positions:?}");

    // Replay: resuming from every cursor since the sync gives exactly the
    // tail of the durable sequence the live stream delivered.
    let durable = |items: &[ui::StreamItem]| trace(items).into_iter().filter(|l| !l.starts_with("live")).collect::<Vec<_>>();
    let live_durable = durable(&all[skipped_before..]);
    let head = f.shared.hub.current_head();
    for after in [synced_at.0, synced_at.0 + 1, (synced_at.0 + head.0) / 2, head.0 - 1, head.0] {
        let resumed = f.open(ui::StreamRequest::Thread { thread_id: a.clone(), after: Some(noli_core::Cursor(after)) });
        let got = until(&resumed, |items| items.iter().any(|i| matches!(i, ui::StreamItem::Thread(ui::ThreadItem::Synced { .. })))).await;
        let expected: Vec<String> = live_durable.iter().filter(|l| {
            l.split(' ').nth(1).and_then(|p| p.parse::<u64>().ok()).is_some_and(|p| p > after)
        }).cloned().collect();
        assert_eq!(durable(&got), expected, "replay after {after}");
    }

    // A tool-completion barrier follows B's final history publication on
    // the same native event FIFO. Observe workspace consumption itself:
    // neither its first frame nor a delay proves it drained those events.
    async fn through_tool(events: &mut mpsc::Receiver<crate::hub::HubEvent>, call: &str) -> Vec<String> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut tools = Vec::new();
            while let Some(event) = events.recv().await {
                if let crate::hub::HubEvent::Live(event) = event {
                    match &*event {
                        ui::LiveEvent::ToolStarted { tool } => tools.push(tool.call_id.clone()),
                        ui::LiveEvent::ToolEnded { call_id, .. } => {
                            tools.push(call_id.clone());
                            if call_id == call { return tools; }
                        }
                        _ => {}
                    }
                }
            }
            panic!("workspace observer closed before tool {call}");
        }).await.expect("workspace must consume its tool-completion barrier")
    }
    let (observed, mut workspace_events) = mpsc::channel(1024);
    *f.shared.hub.probe.workspace_events.lock() = Some(observed);
    let _workspace_b = f.open(ui::StreamRequest::Workspace { thread_id: b.clone() });
    tokio::time::timeout(Duration::from_secs(5), f.shared.hub.probe.workspace_ready.notified()).await
        .expect("B's workspace must subscribe before its native barrier is published");
    agent_b.push_event(AgentEvent::ToolStarted { call: noli_protocol::NativeToolCallId::new("b-ready"), name: "bash".into(), arguments: serde_json::Value::Null, intent: None });
    agent_b.push_event(AgentEvent::ToolCompleted { call: noli_protocol::NativeToolCallId::new("b-ready"), is_error: false, interruption: None });
    through_tool(&mut workspace_events, "b-ready").await;

    let mut source_a = f.shared.hub.subscribe_thread(&a);
    agent_a.push_event(AgentEvent::ToolStarted { call: noli_protocol::NativeToolCallId::new("ta"), name: "bash".into(), arguments: serde_json::Value::Null, intent: None });
    agent_a.push_event(AgentEvent::ToolCompleted { call: noli_protocol::NativeToolCallId::new("ta"), is_error: false, interruption: None });
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(event) = source_a.recv().await {
            if matches!(event, crate::hub::HubEvent::Live(event) if matches!(&*event, ui::LiveEvent::ToolEnded { call_id, .. } if call_id == "ta")) {
                return;
            }
        }
        panic!("A's stream closed before its tool completed");
    }).await.expect("A's native tools must actually be consumed");

    // A's tools have been published before B's next marker. Consuming that
    // marker drains every earlier routed event, including any leaked A tool.
    agent_b.push_event(AgentEvent::ToolStarted { call: noli_protocol::NativeToolCallId::new("tb"), name: "bash".into(), arguments: serde_json::Value::Null, intent: None });
    agent_b.push_event(AgentEvent::ToolCompleted { call: noli_protocol::NativeToolCallId::new("tb"), is_error: false, interruption: None });
    let tool_wakes = through_tool(&mut workspace_events, "tb").await;
    assert_eq!(tool_wakes.iter().filter(|call| *call == "ta").count(), 0, "A's tools never wake B's workspace");
    assert_eq!(tool_wakes.iter().filter(|call| *call == "tb").count(), 2, "B's tool start and end reach B's workspace stream");
    f.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn native_output_consumption_runs_off_the_async_worker() {
    let async_worker = std::thread::current().id();
    let (sent, received) = tokio::sync::oneshot::channel();
    let sent = Mutex::new(Some(sent));
    let f = Fixture::with_live_probe(move |event| {
        if matches!(event, ui::LiveEvent::StreamDelta { .. })
            && let Some(sent) = sent.lock().take()
        {
            let _ = sent.send(std::thread::current().id());
        }
    });
    let thread = f.thread("Native worker boundary");
    let agent = f.start(&thread).await;
    agent.push_event(delta(0));
    let consumer = tokio::time::timeout(Duration::from_secs(2), received).await
        .expect("native output must be consumed").unwrap();
    assert_ne!(consumer, async_worker, "native consumption takes Core locks and must use the blocking pool");
    f.stop();
}

/// A thread stream that falls behind its channel resends the whole live
/// state and still converges on every durable entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lagged_thread_stream_resnapshots_live_state_without_gaps() {
    let f = Fixture::new();
    let a = f.thread("A");
    let agent = f.start(&a).await;
    // A one-frame outbox nobody reads: after the initial frame the task
    // blocks in `send` and stops receiving from its channel.
    let (out, mut rx) = mpsc::channel::<String>(1);
    let ctx = StreamCtx {
        shared: f.shared.clone(), id: RequestId(99), token: 0, out, credit: Arc::new(Credit::new(u32::MAX)),
        cancel: f.cancel.child_token(), registry: Arc::new(Registry::default()), session_id: "hub43".into(), projection: noli_wire::features::Projection::ALL,
    };
    tokio::spawn(streams::run(ctx, ui::StreamRequest::Thread { thread_id: a.clone(), after: None }));
    settle().await;
    agent.push_event(delta(0));
    settle().await;
    // Far more announcements than the channel holds while the task waits.
    for i in 1..10_000 {
        agent.push_event(delta(i));
    }
    for i in 0..5 {
        agent.push_event(history(i));
    }
    // `push_event` queues native work; a fixed sleep does not prove the
    // announcements filled the blocked stream under full-suite contention.
    // The final durable entry follows every delta on the same native reader.
    let thread = ThreadId::new(&a);
    let binding_thread = thread.clone();
    let binding = f.shared.runtime.transcript_read(move |runtime| runtime.core().latest_binding(&binding_thread))
        .await.unwrap().unwrap().unwrap().id;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let thread = thread.clone();
            let binding = binding.clone();
            let last = f.shared.runtime.transcript_read(move |runtime| runtime.core().recent_entries(&thread, &binding, 1))
                .await.unwrap().unwrap().pop();
            if last.as_ref().map(|entry| entry.as_str()) == Some("a-4") { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("all native announcements must reach the still-blocked stream");
    let collected: Frames = Arc::default();
    let sink = collected.clone();
    tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            sink.lock().push(frame);
        }
    });
    let all = until(&collected, has("a-4")).await;
    let durable: Vec<String> = trace(&all).into_iter().filter(|l| l.contains(":a-")).collect();
    assert_eq!(durable.len(), 5, "{durable:?}");
    let resent = all.iter().filter(|i| matches!(i, ui::StreamItem::Thread(ui::ThreadItem::LiveState { .. }))).count();
    assert!(resent >= 1, "lag resends live state");
    assert!(items(&collected).len() < 10_000, "the lost deltas were replaced, not replayed");
    f.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_stream_completes_for_deleted_threads_but_rejects_unknown_threads() {
    let fixture = Fixture::new();
    for delete_before_open in [false, true] {
        let thread = fixture.thread("workspace deletion");
        if delete_before_open {
            fixture.shared.core.decide(&ThreadId::new(&thread), &[DecidedEvent::ThreadDeleted]).unwrap();
        }
        let frames = fixture.open(ui::StreamRequest::Workspace { thread_id: thread.clone() });
        if !delete_before_open {
            until(&frames, |items| items.iter().any(|item| matches!(item, ui::StreamItem::Workspace(state) if state.thread_id == thread))).await;
            fixture.shared.core.decide(&ThreadId::new(&thread), &[DecidedEvent::ThreadDeleted]).unwrap();
        }
        let end = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(end) = frames.lock().iter().find_map(|frame| {
                    match noli_wire::decode::<noli_wire::ServerMessage>(frame).unwrap() {
                        noli_wire::ServerMessage::End { end, .. } => Some(end),
                        _ => None,
                    }
                }) { break end; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("deletion must retire the workspace stream");
        assert!(matches!(end, noli_wire::StreamEnd::Completed));
    }
    let frames = fixture.open(ui::StreamRequest::Workspace { thread_id: "never-existed".into() });
    let error = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(error) = frames.lock().iter().find_map(|frame| {
                match noli_wire::decode::<noli_wire::ServerMessage>(frame).unwrap() {
                    noli_wire::ServerMessage::End { end: noli_wire::StreamEnd::Failed { error }, .. } => Some(error),
                    _ => None,
                }
            }) { break error; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("an unknown thread must still report its error");
    assert_eq!(error.code, "unknown_thread");
    fixture.stop();
}

/// A project thread whose workspace is a Git checkout at `<temp>/<name>`.
fn git_thread(f: &Fixture, name: &str) -> (String, std::path::PathBuf) {
    let root = f._dir.path().join(name);
    std::fs::create_dir(&root).unwrap();
    assert!(std::process::Command::new("git").args(["init", "--quiet", "--initial-branch=main"]).current_dir(&root).status().unwrap().success());
    let (project, id, path) = (noli_core::ProjectId::generate(), ThreadId::generate(), root.display().to_string());
    f.shared.core.apply(Some(&id), &CommandId::generate(), vec![
        DecidedEvent::ProjectAdded { project_id: project.clone(), name: name.into(), path: path.clone(), is_git: true, default_branch: Some("main".into()) },
        DecidedEvent::ThreadCreated {
            project_id: Some(project), title: name.into(),
            workspace: ui::Workspace { kind: ui::WorkspaceKind::Checkout, path, branch: Some("main".into()), base: None },
            settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None, thinking: None, profile: None },
        },
    ], vec![]).unwrap();
    (id.to_string(), root)
}

/// Discovery's `git rev-parse --is-inside-work-tree` runs once per read,
/// between the read's two context keys.
const DISCOVERY: &str = "--is-inside-work-tree";

/// Makes each of the next `reads` discovery reads of `root` race a reactor
/// invalidation between its two context keys, so each ends in
/// `workspace_observation_changed`. `held` must be armed before the first.
async fn race_context_reads(runtime: &Runtime, root: &std::path::Path, mut held: crate::workspace::git_hold::Registration, reads: u32) {
    for read in 1..=reads {
        held.entered(DISCOVERY).await;
        runtime.reactor.invalidate();
        drop(held);
        if read == reads { return; }
        held = crate::workspace::git_hold::hold(root, &[DISCOVERY]);
    }
}

fn ends(frames: &Frames) -> Vec<noli_wire::StreamEnd> {
    frames.lock().iter().filter_map(|frame| match noli_wire::decode::<noli_wire::ServerMessage>(frame).unwrap() {
        noli_wire::ServerMessage::End { end, .. } => Some(end),
        _ => None,
    }).collect()
}

/// (start, end) of every workspace observation of `root`.
fn reads_of(runtime: &Runtime, root: &std::path::Path) -> Vec<(tokio::time::Instant, tokio::time::Instant)> {
    let path = root.display().to_string();
    runtime.git_observations.reads.lock().iter().filter(|(read, ..)| *read == path).map(|(_, start, end)| (*start, *end)).collect()
}

/// A workspace read whose every server attempt spanned a repository context
/// change keeps the stream open; it publishes the next consistent read. Only
/// a conflict that persists across reads ends the stream with the error.
/// During each backoff a thread event and the poll interval's immediate first
/// tick are pending, and neither brings the next read forward.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_stream_survives_a_transient_context_change() {
    use crate::git_actions::OBSERVATION_ATTEMPTS;
    // Real time: every read runs Git subprocesses with command timeouts, which
    // a paused clock would fire while the runtime waits on their output.
    let f = Fixture::new();
    let runtime = &f.shared.runtime;
    let (thread, root) = git_thread(&f, "transient");
    let held = crate::workspace::git_hold::hold(&root, &[DISCOVERY]);
    let frames = f.open(ui::StreamRequest::Workspace { thread_id: thread.clone() });
    race_context_reads(runtime, &root, held, OBSERVATION_ATTEMPTS).await;
    until(&frames, |items| items.iter().any(|item| matches!(item, ui::StreamItem::Workspace(state) if state.thread_id == thread))).await;
    assert_eq!(runtime.git_observations.conflicts.load(Ordering::SeqCst), u64::from(OBSERVATION_ATTEMPTS),
        "the stream's first read failed with the conflict before it published");
    assert!(ends(&frames).is_empty(), "a transient conflict neither ends the stream nor reports an error");
    let reads = reads_of(runtime, &root);
    assert!(reads[1].0 - reads[0].1 >= Duration::from_secs(1), "the next read waits for the backoff: {reads:?}");

    let (thread, root) = git_thread(&f, "persistent");
    let held = crate::workspace::git_hold::hold(&root, &[DISCOVERY]);
    let wakeups = f.shared.hub.probe.wakeups[2].load(Ordering::Relaxed);
    let frames = f.open(ui::StreamRequest::Workspace { thread_id: thread.clone() });
    // A thread commit lands right after each conflicting read, inside its backoff.
    let events = tokio::spawn({
        let (core, runtime, root, id) = (f.shared.core.clone(), runtime.clone(), root.clone(), ThreadId::new(&thread));
        async move {
            for read in 1..streams::WORKSPACE_CONFLICTS as usize {
                while reads_of(&runtime, &root).len() < read { tokio::time::sleep(Duration::from_millis(5)).await; }
                core.apply(Some(&id), &CommandId::generate(), vec![DecidedEvent::ThreadRenamed { title: format!("event {read}") }], vec![]).unwrap();
            }
        }
    });
    race_context_reads(runtime, &root, held, OBSERVATION_ATTEMPTS * streams::WORKSPACE_CONFLICTS).await;
    let end = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(end) = ends(&frames).pop() { break end; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("a persistent conflict ends the stream");
    events.await.unwrap();
    assert!(matches!(&end, noli_wire::StreamEnd::Failed { error } if error.code == "workspace_observation_changed"), "{end:?}");
    assert!(frames.lock().iter().all(|frame| !frame.contains(r#""stream":"workspace""#)), "no read spanning a change was published");
    assert!(f.shared.hub.probe.wakeups[2].load(Ordering::Relaxed) >= wakeups + 2, "the thread events reached the stream during its backoffs");
    let reads = reads_of(runtime, &root);
    assert_eq!(reads.len(), streams::WORKSPACE_CONFLICTS as usize, "no extra read ran during a backoff: {reads:?}");
    assert!(reads[1].0 - reads[0].1 >= Duration::from_secs(1), "first backoff is 1 s: {reads:?}");
    assert!(reads[2].0 - reads[1].1 >= Duration::from_secs(2), "second backoff is 2 s: {reads:?}");
    f.stop();
}

/// A client without `roster.deltas@1` never receives `subagents_changed`:
/// the whole current roster takes its place. A current client gets only
/// the changed rows, which bring it to the same roster.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roster_deltas_reach_only_clients_that_negotiated_them() {
    let f = Fixture::new();
    let a = f.thread("A");
    let agent = f.start(&a).await;
    let old = f.open_projected(ui::StreamRequest::Thread { thread_id: a.clone(), after: None }, noli_wire::features::Projection::for_granted(&[]));
    let current = f.open(ui::StreamRequest::Thread { thread_id: a.clone(), after: None });
    settle().await;
    let row = |id: &str, tokens: u64| -> noli_protocol::SubagentInfo {
        serde_json::from_value(serde_json::json!({
            "id": id, "agent": "task", "status": "running", "tool_count": 0, "tokens": tokens, "cost": 0.0, "duration_ms": 0,
        })).unwrap()
    };
    let progress = |agents| AgentEvent::Ext { ext: noli_protocol::ExtEvent::OmpSubagents { agents } };
    agent.push_event(progress(vec![row("a", 1), row("b", 1)]));
    agent.push_event(progress(vec![row("a", 1), row("b", 2)]));
    let expected = vec![row("a", 1), row("b", 2)];
    let roster = |items: &[ui::StreamItem]| {
        let mut roster: Vec<noli_protocol::SubagentInfo> = Vec::new();
        let mut deltas = Vec::new();
        for item in items {
            match item {
                ui::StreamItem::Thread(ui::ThreadItem::Live { event: ui::LiveEvent::Subagents { agents } }) => roster = agents.clone(),
                ui::StreamItem::Thread(ui::ThreadItem::Live { event: ui::LiveEvent::SubagentsChanged { agents, removed } }) => {
                    deltas.push(agents.len());
                    let mut live: ui::LiveState = serde_json::from_value(serde_json::json!({
                        "process": "live", "process_detail": null, "session": null, "capabilities": [],
                        "queue": {"steering": [], "follow_up": []}, "statuses": [], "widgets": [], "subagents": roster, "running_tools": [],
                    })).unwrap();
                    live.apply_subagents_changed(agents, removed);
                    roster = live.subagents;
                }
                _ => {}
            }
        }
        (roster, deltas)
    };
    let items = until(&current, |items| roster(items).0 == expected).await;
    assert!(roster(&items).1.iter().all(|rows| *rows <= 2), "progress sends changed rows only");
    let items = until(&old, |items| roster(items).0 == expected).await;
    assert!(roster(&items).1.is_empty(), "an older client never sees a delta");
    f.stop();
}
