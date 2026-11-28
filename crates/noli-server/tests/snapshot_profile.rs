//! Repeatable, opt-in end-to-end server measurements. No latency threshold is asserted.
//!
//! `snapshot_delivery_profile` (#37): run with `cargo test -p noli-server --features
//! snapshot-profile --test snapshot_profile snapshot_delivery_profile -- --ignored --nocapture`.
//! SNAPSHOT_PROFILE_OUT selects the exported native payloads (default:
//! /tmp/noli-snapshot37-profile). The database, server and agents are isolated
//! and stopped before SNAPSHOT_PROFILE_OK is printed.
//! SNAPSHOT_PROFILE_SCALE=8 repeats content eightfold for the large page case;
//! use the same scale before/after. Default 1 is the representative page.
//!
//! `executor_contention_profile` (#138): run with `cargo test --release -p noli-server
//! --features snapshot-profile --test snapshot_profile executor_contention_profile --
//! --ignored --nocapture` (release: debug builds inflate every number several-fold).
//! A foreground client (B=TARGET selected) repeatedly opens the TARGET thread stream
//! through its synced barrier and calls ServerInfo and threads.history, in three phases:
//! `baseline` (no background threads), `idle` (background agents started and their
//! streams open, nothing produced) and `contended` (every background thread's
//! runtime-created FakeAgent streaming deltas and durable HistoryAppended writes, A
//! replying). Prints one `EXECUTOR_PROFILE_METRICS {json}` line: foreground latency
//! distributions, server Tokio scheduling lag (1 ms sleep probe on the server runtime),
//! worker busy ratio, Core lock wait/hold per operation (snapshot/history/write/other),
//! locks held >1/5/10 ms and background throughput/delivery age. Asserts every write is
//! durable, delivered once and in order; no latency threshold. Knobs:
//! - EXECUTOR_PROFILE_THREADS (default 8): background replying threads; 0 = baseline only.
//! - SNAPSHOT_PROFILE_SCALE (1..=8, default 1): TARGET page and background payload size.
//! - EXECUTOR_PROFILE_STREAMS (default 1): 1 opens and consumes one stream per background
//!   thread; 0 writes without background subscribers.
//! - EXECUTOR_PROFILE_SHARED_CONNECTION (default 1): background streams share the
//!   foreground ServerConnection (as the app does); 0 uses a second connection.
//! - EXECUTOR_PROFILE_INTERVAL_MS (default 10): pause between each producer's writes
//!   (10 ≈ 100 durable writes/s per thread, a saturating stress; 100 ≈ 10/s).
//! - EXECUTOR_PROFILE_SAMPLES (default 30): foreground iterations per phase.
//! - EXECUTOR_PROFILE_WORKERS (default 4): server Tokio worker threads (the client has
//!   its own 2-worker runtime, like the separate app process).
//! - EXECUTOR_PROFILE_DIR (default the cargo target tmp dir): parent of the data directory;
//!   must not be tmpfs. The Unix socket lives in the system temp dir (path length limit).
#![cfg(feature = "snapshot-profile")]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod support;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use noli_adapter_fake::FakeAgent;
use noli_client::{
    ClientInfo, ConnectOptions, LocalSocket, Machine, ServerConnection, StreamEnvelope,
    StreamEvent, StreamHandle,
};
use noli_core::{
    BindingId, CommandId, Core, DecidedEvent, ObservedEvent, ProjectId, ThreadId,
    snapshot_profile::{Measurements, Operation},
};
use noli_protocol::{
    self as p, Agent, AgentEvent, ContentBlock, EntryContent, HistoryEntry, NativeEntryId,
    NativeToolCallId,
};
use noli_server::paths::ServerPaths;
use noli_server::runtime::AgentFactory;
use noli_ui_api::{
    self as ui, ShellItem, StreamItem, StreamRequest, ThreadItem, UiCommand, UiCommandResult,
};
use noli_wire::{ClientMessage, RequestId, ServerMessage};
use serde_json::{Value, json};
use tokio::net::UnixStream;
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

const SAMPLES: usize = 20;
const WARMUP: usize = 3;
const TOTAL: usize = 580;
const TARGET: &str = "snapshot37-target";
const WRITER: &str = "snapshot37-writer";
const BINDING: &str = "snapshot37-binding";
const PROJECT: &str = "snapshot37-project";
const BACKGROUND: &str = "executor138-background";
const INFO_CALLS: usize = 5;
const WAIT: Duration = Duration::from_secs(30);

fn us(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1_000_000.0
}

fn settings() -> ui::ThreadSettings {
    ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::Never, model: None,
    thinking: None,
    profile: None, }
}

fn create_thread(core: &Core, id: &str, folder: &Path, project: &ProjectId) {
    core.decide(
        &ThreadId::new(id),
        &[DecidedEvent::ThreadCreated {
            project_id: Some(project.clone()),
            title: if id == TARGET {
                "Snapshot batching: 580 mixed items"
            } else {
                "Concurrent agent streaming"
            }
            .into(),
            workspace: ui::Workspace {
                kind: ui::WorkspaceKind::Checkout,
                path: folder.display().to_string(),
                branch: None,
                base: None,
            },
            settings: settings(),
        }],
    )
    .unwrap();
}

// Seed through the public event/projection API, never INSERT synthetic rows.
// Attachments have real immutable owned bytes as well as durable metadata.
fn seed(paths: &ServerPaths, folder: &Path, scale: usize) -> Vec<String> {
    paths.create().unwrap();
    let core = Core::open(&paths.database()).unwrap();
    let project = ProjectId::new(PROJECT);
    core.apply(
        None,
        &CommandId::generate(),
        vec![DecidedEvent::ProjectAdded {
            project_id: project.clone(),
            name: "Snapshot profile".into(),
            path: folder.display().to_string(),
            is_git: false,
            default_branch: None,
        }],
        vec![],
    )
    .unwrap();
    create_thread(&core, TARGET, folder, &project);
    create_thread(&core, WRITER, folder, &project);
    let binding = BindingId::new(BINDING);
    core.decide(
        &ThreadId::new(TARGET),
        &[DecidedEvent::BindingActivated {
            binding_id: binding.clone(),
            session: p::NativeSessionId::new("snapshot37-session"),
            handle: p::ResumeHandle(json!({"session":"snapshot37-session"})),
            parent: None,
            branched_from: None,
        }],
    )
    .unwrap();
    let owned = paths.data.join("attachments");
    std::fs::create_dir_all(&owned).unwrap();
    let mut expected = Vec::with_capacity(TOTAL);
    let mut parent = None;
    for index in 0..TOTAL {
        let repeats = (2 + (index * 37 % 160)) * scale;
        let entry_id = NativeEntryId::new(format!("item-{index:04}"));
        if index % 5 == 0 {
            let attachment = format!("{index:064x}");
            let bytes = format!(
                "Snapshot profile report {index}\n{}",
                "Retained attachment contents.\n".repeat(repeats)
            );
            let path = owned.join(&attachment);
            std::fs::write(&path, bytes.as_bytes()).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
            core.decide(
                &ThreadId::new(TARGET),
                &[DecidedEvent::AttachmentAdded {
                    binding_id: binding.clone(),
                    attachment_id: attachment.clone(),
                    name: format!("report-{index:04}.txt"),
                    size: bytes.len() as u64,
                    caption: Some(format!("Retained report {index}")),
                }],
            )
            .unwrap();
            expected.push(format!("attachment:{attachment}"));
            continue;
        }
        let content = match index % 5 {
            1 => EntryContent::AssistantMessage {
                blocks: {
                    let mut blocks = vec![ContentBlock::Text { text: format!("## Analysis {index}\n\n{}\n- correctness\n- paging\n- consistency\n", "Variable-size **Markdown** with Unicode λ and measured durable content.\n\n".repeat(repeats)) }];
                    if index % 11 == 1 {
                        blocks.push(ContentBlock::Image { mime_type: "image/png".into(), data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aR1sAAAAASUVORK5CYII=".into() });
                    }
                    blocks
                },
                model: Some("profile/recorded".into()),
                response_id: None,
                stop: Some(p::StopReason::Stop),
                error: None,
                usage: None,
            },
            2 => EntryContent::AssistantMessage {
                blocks: vec![
                    ContentBlock::Text {
                        text: format!(
                            "### Code {index}\n```rust\n{}\n```\n",
                            "fn preserve_page(id: usize) -> usize { id + 1 }\n".repeat(repeats)
                        ),
                    },
                    ContentBlock::ToolCall {
                        call: NativeToolCallId::new(format!("paired-{index}")),
                        name: "read".into(),
                        arguments: json!({"path":format!("src/module-{index}.rs")}),
                        intent: Some("Inspect existing implementation".into()),
                    },
                ],
                model: None,
                response_id: None,
                stop: Some(p::StopReason::ToolUse),
                error: None,
                usage: None,
            },
            3 => EntryContent::ToolResult {
                call: NativeToolCallId::new(format!("unpaired-{index}")),
                tool: "bash".into(),
                text: format!(
                    "Tool output {index}\n{}",
                    "ok: checked durable transcript row\n".repeat(repeats * 2)
                ),
                is_error: false,
                interruption: None,
                images: 0,
            },
            _ => EntryContent::BashExecution {
                command: format!("printf 'profile item {index}'"),
                output: "line: persisted output, not a mocked delivery\n".repeat(repeats),
                exit_code: Some(0),
                cancelled: false,
            },
        };
        core.record_observed(
            &ThreadId::new(TARGET),
            &[ObservedEvent {
                binding_id: binding.clone(),
                generation: None,
                event: AgentEvent::HistoryAppended {
                    entry: HistoryEntry {
                        id: entry_id.clone(),
                        parent: parent.clone(),
                        timestamp_ms: Some(1_800_000_000_000 + index as i64),
                        content,
                    },
                },
            }],
        )
        .unwrap();
        parent = Some(entry_id);
        expected.push(format!("entry:{BINDING}:item-{index:04}"));
        if index % 5 == 2 {
            let result_id = NativeEntryId::new(format!("paired-result-{index:04}"));
            core.record_observed(
                &ThreadId::new(TARGET),
                &[ObservedEvent {
                    binding_id: binding.clone(),
                    generation: None,
                    event: AgentEvent::HistoryAppended {
                        entry: HistoryEntry {
                            id: result_id.clone(),
                            parent: parent.clone(),
                            timestamp_ms: Some(1_800_000_000_000 + index as i64),
                            content: EntryContent::ToolResult {
                                call: NativeToolCallId::new(format!("paired-{index}")),
                                tool: "read".into(),
                                text: "pub fn measured() {}\n".repeat(repeats),
                                is_error: false,
                                interruption: None,
                                images: 0,
                            },
                        },
                    },
                }],
            )
            .unwrap();
            parent = Some(result_id);
        }
    }
    let (_, items, before, _) = core.snapshot(&ThreadId::new(TARGET)).unwrap();
    assert_eq!(ids(&items), expected[80..]);
    let (older, next) = core
        .history(&ThreadId::new(TARGET), &before.unwrap(), u32::MAX)
        .unwrap();
    assert_eq!(ids(&older), expected[..80]);
    assert!(next.is_none());
    expected
}

fn ids(items: &[ui::TimelineItem]) -> Vec<String> {
    items.iter().map(|item| item.id.clone()).collect()
}

fn assert_snapshot(snapshot: &ui::ThreadSnapshot, expected: &[String]) {
    assert_eq!(snapshot.thread.id, TARGET);
    assert_eq!(snapshot.items.len(), ui::MAX_HISTORY_PAGE as usize);
    assert_eq!(ids(&snapshot.items), expected[80..]);
    assert!(snapshot.before.is_some());
    assert!(
        snapshot
            .items
            .iter()
            .all(|item| item.on_path && item.binding_id == BINDING)
    );
    let payload = serde_json::to_string(&snapshot.items).unwrap();
    for content in [
        "assistant",
        "```rust",
        "tool_result",
        "attachment",
        "bash",
        "paired-",
        "image/png",
        "pub fn measured",
    ] {
        assert!(payload.contains(content), "missing mixed content {content}");
    }
    assert!(
        payload.len() < 30 * 1024 * 1024,
        "exercise the 500 cap, not the byte cap"
    );
    let sizes: HashSet<_> = snapshot
        .items
        .iter()
        .map(|item| serde_json::to_vec(item).unwrap().len())
        .collect();
    assert!(sizes.len() > 100, "variable-size workload");
}

// Preserve actual delivered items, including the durable synchronization barrier.
async fn native_initial(
    connection: &ServerConnection,
    request: StreamRequest,
) -> (StreamEvent, f64, f64, u64) {
    let start = Instant::now();
    let handle = connection.open(request);
    let mut items = Vec::new();
    let mut snapshot_us = None;
    loop {
        let event = tokio::time::timeout(WAIT, handle.next())
            .await
            .unwrap()
            .unwrap();
        let StreamEvent::Items { items: incoming } = event else {
            panic!("initial delivery interrupted: {event:?}");
        };
        let synced = incoming.iter().any(|item| {
            matches!(
                item,
                StreamItem::Thread(ThreadItem::Synced { .. })
                    | StreamItem::Shell(ShellItem::Synced { .. })
            )
        });
        if snapshot_us.is_none()
            && incoming.iter().any(|item| {
                matches!(
                    item,
                    StreamItem::Thread(ThreadItem::Snapshot { .. })
                        | StreamItem::Shell(ShellItem::Snapshot { .. })
                )
            })
        {
            snapshot_us = Some(us(start));
        }
        items.extend(incoming);
        if synced {
            let barrier_us = us(start);
            handle.close();
            return (
                StreamEvent::Items { items },
                snapshot_us.expect("real initial snapshot"),
                barrier_us,
                handle.id(),
            );
        }
    }
}

fn snapshot(event: &StreamEvent) -> &ui::ThreadSnapshot {
    let StreamEvent::Items { items } = event else {
        panic!("items");
    };
    items
        .iter()
        .find_map(|item| match item {
            StreamItem::Thread(ThreadItem::Snapshot {
                reason: ui::SnapshotReason::Initial,
                snapshot,
            }) => Some(snapshot),
            _ => None,
        })
        .expect("actual initial snapshot")
}

struct RawClient {
    socket: WebSocketStream<UnixStream>,
    next: u64,
}
impl RawClient {
    async fn connect(path: &Path) -> Self {
        let stream = UnixStream::connect(path).await.unwrap();
        let mut config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
        config.max_frame_size = Some(noli_wire::Limits::DEFAULT.max_message_bytes as usize);
        config.max_message_size = config.max_frame_size;
        let (socket, _) =
            tokio_tungstenite::client_async_with_config("ws://noli/ws", stream, Some(config))
                .await
                .unwrap();
        let mut client = Self { socket, next: 1 };
        client
            .send(ClientMessage::Hello {
                wire_version: noli_wire::WIRE_VERSION,
                client: client_info(),
                credential: None,
                features: vec![],
            })
            .await;
        let (welcome, _, _) = client.recv().await;
        assert!(matches!(welcome, ServerMessage::Welcome { .. }));
        client
    }
    async fn send(&mut self, message: ClientMessage) {
        self.socket
            .send(Message::text(noli_wire::encode(&message).unwrap()))
            .await
            .unwrap();
    }
    async fn recv(&mut self) -> (ServerMessage, usize, f64) {
        loop {
            let frame = tokio::time::timeout(WAIT, self.socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let Message::Text(text) = frame {
                let start = Instant::now();
                // The same typed decoder used by ServerConnection, timed alone.
                let message: ServerMessage = noli_wire::decode(&text).unwrap();
                let decode_us = us(start);
                if let ServerMessage::Ping { nonce } = message {
                    self.send(ClientMessage::Pong { nonce }).await;
                    continue;
                }
                return (message, text.len(), decode_us);
            }
        }
    }
    async fn initial(&mut self, expected: &[String]) -> Value {
        self.next += 1;
        let id = RequestId(self.next);
        let start = Instant::now();
        self.send(ClientMessage::Open {
            id,
            stream: StreamRequest::Thread {
                thread_id: TARGET.into(),
                after: None,
            },
            credit: 100,
        })
        .await;
        let mut bytes = 0;
        let mut decode_us = 0.0;
        let mut frames = Vec::new();
        let mut snapshot_us = None;
        loop {
            let (message, frame_bytes, elapsed) = self.recv().await;
            let ServerMessage::Items { id: got, items } = &message else {
                continue;
            };
            if *got != id {
                continue;
            }
            bytes += frame_bytes;
            decode_us += elapsed;
            if items
                .iter()
                .any(|item| matches!(item, StreamItem::Thread(ThreadItem::Snapshot { .. })))
            {
                snapshot_us = Some(us(start));
            }
            let synced = items
                .iter()
                .any(|item| matches!(item, StreamItem::Thread(ThreadItem::Synced { .. })));
            frames.push((message, frame_bytes));
            if synced {
                break;
            }
        }
        let barrier_us = us(start);
        self.send(ClientMessage::Cancel { id }).await;
        // Serialization replay and assertions occur after the delivery timer.
        let mut encode_us = 0.0;
        for (message, frame_bytes) in &frames {
            let encode_start = Instant::now();
            let encoded = noli_wire::encode(message).unwrap();
            encode_us += us(encode_start);
            assert_eq!(encoded.len(), *frame_bytes, "canonical server frame bytes");
            let ServerMessage::Items { items, .. } = message else {
                unreachable!();
            };
            for item in items {
                if let StreamItem::Thread(ThreadItem::Snapshot { snapshot, .. }) = item {
                    assert_snapshot(snapshot, expected);
                }
            }
        }
        json!({"snapshot_delivery_us":snapshot_us.unwrap(), "barrier_delivery_us":barrier_us,
            "encoded_json_frame_bytes":bytes, "frames":frames.len(), "native_wire_decode_us":decode_us,
            "wire_encode_replay_us":encode_us})
    }
}

fn client_info() -> ClientInfo {
    ClientInfo { name: "snapshot37-profile".into(), version: "1".into(), device: "isolated-profile".into(), kind: None }
}

// Global drains are phase boundaries, not per-query collectors. Write is the
// real concurrent commits; other includes overlays/replay. SQL statement
// lifetimes include stepping and consumer work; these are deliberately NOT
// labelled pure SQLite CPU time.
fn profile_metrics() -> Value {
    let measurements = noli_core::snapshot_profile::drain();
    let mut scopes = serde_json::Map::new();
    for name in SCOPES {
        let selected = |operation: Operation| scope_name(operation) == name;
        scopes.insert(name.into(), json!({
            "query_count": measurements.queries.iter().filter(|sample| selected(sample.operation)).count(),
            "query_lifetime_us": measurements.queries.iter().filter(|sample| selected(sample.operation)).map(|sample| sample.elapsed_us).sum::<f64>(),
            "lock_count": measurements.locks.iter().filter(|sample| selected(sample.operation)).count(),
            "lock_wait_us": measurements.locks.iter().filter(|sample| selected(sample.operation)).map(|sample| sample.wait_us).sum::<f64>(),
            "lock_hold_us": measurements.locks.iter().filter(|sample| selected(sample.operation)).map(|sample| sample.hold_us).sum::<f64>(),
            "body_parse_count": measurements.bodies.iter().filter(|sample| selected(sample.operation)).count(),
            "body_parse_us": measurements.bodies.iter().filter(|sample| selected(sample.operation)).map(|sample| sample.elapsed_us).sum::<f64>(),
            "body_parse_connection_held_count": measurements.bodies.iter().filter(|sample| selected(sample.operation) && sample.connection_held).count(),
            "body_parse_connection_released_count": measurements.bodies.iter().filter(|sample| selected(sample.operation) && !sample.connection_held).count(),
        }));
    }
    json!({"scopes":scopes,"raw":measurements})
}

fn distribution(mut values: Vec<f64>) -> Value {
    assert!(!values.is_empty());
    values.sort_by(f64::total_cmp);
    let percentile = |p: f64| {
        values[((values.len() as f64 * p).ceil() as usize)
            .saturating_sub(1)
            .min(values.len() - 1)]
    };
    json!({"n":values.len(),"min":values[0],"median":percentile(0.5),"p95":percentile(0.95),"p99":percentile(0.99),"max":values[values.len()-1]})
}

fn profile_scale() -> usize {
    let scale: usize = std::env::var("SNAPSHOT_PROFILE_SCALE")
        .unwrap_or_else(|_| "1".into())
        .parse()
        .expect("integer SNAPSHOT_PROFILE_SCALE");
    assert!(
        (1..=8).contains(&scale),
        "scale must be in 1..=8 to preserve a full 500-item page below 30 MiB"
    );
    scale
}

// Consume the initial snapshot through its synced barrier, so later items are
// real live changes.
async fn drain_initial(handle: &StreamHandle) {
    loop {
        let event = tokio::time::timeout(WAIT, handle.next())
            .await
            .unwrap()
            .unwrap();
        let StreamEvent::Items { items } = event else {
            panic!("initial stream interrupted: {event:?}");
        };
        if items
            .iter()
            .any(|item| matches!(item, StreamItem::Thread(ThreadItem::Synced { .. })))
        {
            return;
        }
    }
}

fn summarize(
    samples: &[Value],
    prefix: &str,
    fields: &[&str],
    out: &mut serde_json::Map<String, Value>,
) {
    for field in fields {
        out.insert(
            format!("{prefix}.{field}"),
            distribution(
                samples
                    .iter()
                    .map(|sample| sample[*field].as_f64().unwrap())
                    .collect(),
            ),
        );
    }
    for scope in SCOPES {
        for field in [
            "query_count",
            "query_lifetime_us",
            "lock_count",
            "lock_wait_us",
            "lock_hold_us",
            "body_parse_count",
            "body_parse_us",
            "body_parse_connection_held_count",
            "body_parse_connection_released_count",
        ] {
            out.insert(
                format!("{prefix}.{scope}.{field}"),
                distribution(
                    samples
                        .iter()
                        .map(|sample| sample["profile"]["scopes"][scope][field].as_f64().unwrap())
                        .collect(),
                ),
            );
        }
    }
}

#[derive(Default)]
struct DeliveryTimings {
    enabled: bool,
    pending_live: HashMap<String, Instant>,
    pending_durable: HashMap<String, Instant>,
    live_us: Vec<f64>,
    durable_us: Vec<f64>,
}

async fn consume_writer(
    handle: StreamHandle,
    durable: Arc<AtomicU64>,
    live: Arc<AtomicU64>,
    timings: Arc<parking_lot::Mutex<DeliveryTimings>>,
) {
    while let Some(event) = handle.next().await {
        let StreamEvent::Items { items } = event else {
            panic!("writer stream interrupted: {event:?}");
        };
        for item in items {
            match item {
                StreamItem::Thread(ThreadItem::Timeline { item, .. })
                    if item
                        .entry_id
                        .as_deref()
                        .is_some_and(|id| id.starts_with("stream-")) =>
                {
                    let mut timing = timings.lock();
                    if let Some(start) = timing
                        .pending_durable
                        .remove(item.entry_id.as_deref().unwrap())
                    {
                        timing.durable_us.push(us(start));
                    }
                    durable.fetch_add(1, Ordering::SeqCst);
                }
                StreamItem::Thread(ThreadItem::Live {
                    event: ui::LiveEvent::StreamDelta { message_id, .. },
                }) => {
                    let mut timing = timings.lock();
                    if let Some(start) = timing.pending_live.remove(&message_id) {
                        timing.live_us.push(us(start));
                    }
                    live.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }
    }
}

async fn wait_for_counter(counter: &AtomicU64, greater_than: u64) {
    tokio::time::timeout(WAIT, async {
        while counter.load(Ordering::SeqCst) <= greater_than {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("actual runtime write reached native client");
}

fn export(path: &Path, value: &impl serde::Serialize) {
    std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "on-disk snapshot performance profile; writes SNAPSHOT_PROFILE_OUT"]
async fn snapshot_delivery_profile() {
    let scale = profile_scale();
    let out = std::env::var_os("SNAPSHOT_PROFILE_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/tmp/noli-snapshot37-profile".into());
    assert!(out.is_absolute(), "SNAPSHOT_PROFILE_OUT must be absolute");
    std::fs::create_dir_all(&out).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let paths = ServerPaths::new(directory.path().join("srv"), directory.path().join("data"));
    let folder = directory.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let expected = seed(&paths, &folder, scale);
    support::managed_selection(&paths.data);
    let agents = Arc::new(parking_lot::Mutex::new(Vec::<FakeAgent>::new()));
    let captured = agents.clone();
    let factory: AgentFactory = Arc::new(move |_| {
        let agent = FakeAgent::new();
        captured.lock().push(agent.clone());
        Arc::new(agent) as Arc<dyn Agent>
    });
    let running = noli_server::start(noli_server::Config {
        paths: paths.clone(),
        secret_store: ui::SecretStoreKind::File,
        limits: noli_wire::Limits::DEFAULT,
        agent: Some(factory),
    })
    .await
    .unwrap();
    let runtime = running.profile_runtime().clone();
    let machine = Machine::this_device();
    let connection = ServerConnection::start(
        machine.clone(),
        Arc::new(LocalSocket::connect_only(paths.socket())),
        ConnectOptions::new(client_info()),
    );
    let info = tokio::time::timeout(WAIT, connection.call(UiCommand::ServerInfo, None))
        .await
        .unwrap()
        .unwrap();
    let UiCommandResult::ServerInfo(info) = info else {
        panic!("real server info");
    };
    let writer_handle = connection.open(StreamRequest::Thread {
        thread_id: WRITER.into(),
        after: None,
    });
    // Drain its initial barrier before live production begins, so every measured
    // durable observation is received as a real timeline upsert.
    drain_initial(&writer_handle).await;
    runtime
        .send(
            WRITER,
            "Start concurrent snapshot profile writes".into(),
            vec![],
            ui::PromptDelivery::Prompt,
        )
        .await
        .unwrap();
    let agent = agents
        .lock()
        .last()
        .cloned()
        .expect("real runtime-created fake agent");
    let emitted = Arc::new(AtomicU64::new(0));
    let durable = Arc::new(AtomicU64::new(0));
    let live = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let timings = Arc::new(parking_lot::Mutex::new(DeliveryTimings::default()));
    let collector = tokio::spawn(consume_writer(
        writer_handle,
        durable.clone(),
        live.clone(),
        timings.clone(),
    ));
    let writing = emitted.clone();
    let stopping = stop.clone();
    let producing_timings = timings.clone();
    let producer = tokio::spawn(async move {
        let mut parent = None;
        while !stopping.load(Ordering::SeqCst) {
            let index = writing.load(Ordering::SeqCst);
            let message = p::NativeMessageId::new(format!("stream-message-{index}"));
            {
                let mut timing = producing_timings.lock();
                if timing.enabled {
                    timing
                        .pending_live
                        .insert(message.to_string(), Instant::now());
                }
            }
            agent.push_event(AgentEvent::MessageStarted {
                message: message.clone(),
                role: p::MessageRole::Assistant,
            });
            agent.push_event(AgentEvent::MessageDelta {
                message: message.clone(),
                block: 0,
                kind: p::DeltaKind::Text,
                text: "Concurrent streamed text λ ".repeat(24),
            });
            agent.push_event(AgentEvent::MessageCompleted { message });
            let id = NativeEntryId::new(format!("stream-{index:06}"));
            {
                let mut timing = producing_timings.lock();
                if timing.enabled {
                    timing
                        .pending_durable
                        .insert(id.to_string(), Instant::now());
                }
            }
            agent.push_event(AgentEvent::HistoryAppended {
                entry: HistoryEntry {
                    id: id.clone(),
                    parent: parent.clone(),
                    timestamp_ms: None,
                    content: EntryContent::AssistantMessage {
                        blocks: vec![ContentBlock::Text {
                            text: format!(
                                "Concurrent durable write {index}: {}",
                                "streamed content\n".repeat(64)
                            ),
                        }],
                        model: None,
                        response_id: None,
                        stop: Some(p::StopReason::Stop),
                        error: None,
                        usage: None,
                    },
                },
            });
            parent = Some(id);
            writing.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    wait_for_counter(&durable, 0).await;
    wait_for_counter(&live, 0).await;
    let mut raw = RawClient::connect(&paths.socket()).await;
    for _ in 0..WARMUP {
        assert_snapshot(&runtime.thread_snapshot(TARGET).unwrap(), &expected);
        let (event, _, _, _) = native_initial(
            &connection,
            StreamRequest::Thread {
                thread_id: TARGET.into(),
                after: None,
            },
        )
        .await;
        assert_snapshot(snapshot(&event), &expected);
        raw.initial(&expected).await;
    }
    let (shell, _, _, _) = native_initial(&connection, StreamRequest::Shell { after: None }).await;
    let StreamEvent::Items { items: shell_items } = &shell else {
        unreachable!();
    };
    assert!(shell_items.iter().any(|item| matches!(item, StreamItem::Shell(ShellItem::Snapshot { projects, threads, .. }) if projects.len() == 1 && threads.iter().any(|thread| thread.id == TARGET))));
    let _ = profile_metrics();
    let start_writes = durable.load(Ordering::SeqCst);
    let start_position = runtime.core().head().unwrap();
    timings.lock().enabled = true;
    let mut core_samples = Vec::new();
    let mut runtime_samples = Vec::new();
    let mut native_samples = Vec::new();
    let mut wire_samples = Vec::new();
    let mut history_samples = Vec::new();
    let mut native_export = None;
    let mut history_export = None;
    for index in 0..SAMPLES {
        let before_writes = durable.load(Ordering::SeqCst);
        let _ = profile_metrics();
        let start = Instant::now();
        let (_, items, before, _) = runtime.core().snapshot(&ThreadId::new(TARGET)).unwrap();
        let wall_us = us(start);
        let profile = profile_metrics();
        assert_eq!(ids(&items), expected[80..]);
        assert!(before.is_some());
        core_samples.push(json!({"sample":index,"assembly_us":wall_us,"profile":profile}));

        let _ = profile_metrics();
        let start = Instant::now();
        let assembled = runtime.thread_snapshot(TARGET).unwrap();
        let wall_us = us(start);
        let profile = profile_metrics();
        assert_snapshot(&assembled, &expected);
        runtime_samples.push(json!({"sample":index,"assembly_us":wall_us,"profile":profile}));

        let _ = profile_metrics();
        let (event, arrival_us, barrier_us, stream_id) = native_initial(
            &connection,
            StreamRequest::Thread {
                thread_id: TARGET.into(),
                after: None,
            },
        )
        .await;
        let profile = profile_metrics();
        assert_snapshot(snapshot(&event), &expected);
        let envelope = StreamEnvelope {
            machine_id: machine.id.clone(),
            stream_id,
            event,
            checkpoint: None,
        };
        let start = Instant::now();
        let envelope_json = serde_json::to_vec(&envelope).unwrap();
        let serialize_us = us(start);
        let start = Instant::now();
        let decoded: StreamEnvelope = serde_json::from_slice(&envelope_json).unwrap();
        let envelope_decode_us = us(start);
        assert_eq!(decoded, envelope);
        native_samples.push(json!({"sample":index,"snapshot_delivery_us":arrival_us,"barrier_delivery_us":barrier_us,
            "native_envelope_serialize_us":serialize_us,"native_envelope_decode_replay_us":envelope_decode_us,
            "native_envelope_bytes":envelope_json.len(),"profile":profile}));

        let _ = profile_metrics();
        let mut wire = raw.initial(&expected).await;
        wire["sample"] = json!(index);
        wire["profile"] = profile_metrics();
        wire_samples.push(wire);

        let _ = profile_metrics();
        let start = Instant::now();
        let history = connection
            .call(
                UiCommand::ThreadsHistory {
                    thread_id: TARGET.into(),
                    before: snapshot(&envelope.event).before.clone().unwrap(),
                    limit: Some(u32::MAX),
                },
                None,
            )
            .await
            .unwrap();
        let history_us = us(start);
        let profile = profile_metrics();
        let UiCommandResult::ThreadsHistory(page) = &history else {
            panic!("actual history result");
        };
        assert_eq!(page.items.len(), 80);
        assert!(page.before.is_none());
        assert_eq!(ids(&page.items), expected[..80]);
        let full: Vec<_> = page
            .items
            .iter()
            .chain(snapshot(&envelope.event).items.iter())
            .map(|item| item.id.clone())
            .collect();
        assert_eq!(full, expected, "full history has no gaps or duplicates");
        assert_eq!(full.iter().collect::<HashSet<_>>().len(), TOTAL);
        history_samples.push(json!({"sample":index,"delivery_us":history_us,"profile":profile}));
        native_export = Some(envelope.event);
        history_export = Some(history);
        wait_for_counter(&durable, before_writes).await;
    }
    let end_writes = durable.load(Ordering::SeqCst);
    assert!(
        end_writes >= start_writes + SAMPLES as u64,
        "writes continued across every sample"
    );
    assert!(
        runtime.core().head().unwrap() > start_position,
        "actual shared Core journal advanced"
    );
    stop.store(true, Ordering::SeqCst);
    producer.await.unwrap();
    let produced = emitted.load(Ordering::SeqCst);
    wait_for_counter(&durable, produced - 1).await;
    assert_eq!(durable.load(Ordering::SeqCst), produced);
    assert_eq!(live.load(Ordering::SeqCst), produced);
    let writer_snapshot = runtime.thread_snapshot(WRITER).unwrap();
    assert!(
        writer_snapshot
            .items
            .iter()
            .any(|item| item.entry_id.as_deref()
                == Some(format!("stream-{:06}", produced - 1).as_str())),
        "fake emissions persisted via running server runtime"
    );
    let mut summary = serde_json::Map::new();
    summarize(&core_samples, "core", &["assembly_us"], &mut summary);
    summarize(&runtime_samples, "runtime", &["assembly_us"], &mut summary);
    summarize(
        &native_samples,
        "native",
        &[
            "snapshot_delivery_us",
            "barrier_delivery_us",
            "native_envelope_serialize_us",
            "native_envelope_decode_replay_us",
            "native_envelope_bytes",
        ],
        &mut summary,
    );
    summarize(
        &wire_samples,
        "wire",
        &[
            "snapshot_delivery_us",
            "barrier_delivery_us",
            "encoded_json_frame_bytes",
            "native_wire_decode_us",
            "wire_encode_replay_us",
        ],
        &mut summary,
    );
    summarize(&history_samples, "history", &["delivery_us"], &mut summary);
    let timings = timings.lock();
    assert!(timings.live_us.len() >= SAMPLES && timings.durable_us.len() >= SAMPLES);
    assert!(timings.pending_live.is_empty() && timings.pending_durable.is_empty());
    summary.insert(
        "concurrent.live_emit_to_native_delivery_us".into(),
        distribution(timings.live_us.clone()),
    );
    summary.insert(
        "concurrent.durable_emit_to_native_delivery_us".into(),
        distribution(timings.durable_us.clone()),
    );
    let concurrent_samples = json!({"live_emit_to_native_delivery_us":timings.live_us,"durable_emit_to_native_delivery_us":timings.durable_us});
    drop(timings);
    let metrics = json!({
        "snapshot_item_bytes":serde_json::to_vec(&snapshot(native_export.as_ref().unwrap()).items).unwrap().len(),
        "format":1,"samples":SAMPLES,"warmup":WARMUP,"scale":scale,"snapshot_count":500,"history_count":80,"total_count":TOTAL,
        "workload":"on-disk Core public event projection; variable Markdown/code/paired and unpaired tool output/bash/owned attachments/PNG images; actual Unix RPC and ServerConnection",
        "concurrency":{"emitted":produced,"native_durable_received":durable.load(Ordering::SeqCst),"native_live_deltas_received":live.load(Ordering::SeqCst),"writes_during_samples":end_writes-start_writes,"shared_core":true,"writer_thread":WRITER},
        "measurement_notes":["SQL lifetime is wall time from SQLITE_TRACE_STMT to PROFILE, including row stepping/copying but excluding body parsing, not pure SQLite CPU.","Phase drains include concurrent work; snapshot/history/other scopes separate Core operation attribution. Direct Core snapshot counters isolate assembly; actual RPC startup has additional summary/overlay queries in other.","Core/runtime assembly timers exclude assertion/serialization work. Native arrival is open-to-first-snapshot; barrier arrival includes synced.","Encoded frame bytes are actual WebSocket text JSON payload lengths, excluding WebSocket headers. Wire encode is a timed re-encode of actual received frames, not server instrumentation.","Native wire decode uses the same typed noli_wire decoder as ServerConnection on independently received real frames. Envelope JSON decode is separately labelled replay.","Streaming writes target a separate thread in the same running server Core, preserving the target's exact 580-item history."],
        "expected_ids":expected,"summary":summary,"core":core_samples,"runtime":runtime_samples,"native":native_samples,"wire":wire_samples,"history":history_samples,
        "concurrent_delivery_samples":concurrent_samples,
    });
    export(&out.join("native.json"), &native_export.unwrap());
    export(&out.join("history.json"), &history_export.unwrap());
    export(&out.join("shell.json"), &shell);
    export(&out.join("info.json"), &info);
    export(&out.join("machine.json"), &machine);
    export(&out.join("metrics.json"), &metrics);
    collector.abort();
    let _ = collector.await;
    connection.shutdown().await;
    drop(raw);
    drop(runtime);
    running.shutdown();
    tokio::time::timeout(WAIT, running.wait())
        .await
        .unwrap()
        .unwrap();
    drop(directory);
    println!(
        "SNAPSHOT_PROFILE_METRICS {}",
        serde_json::to_string(&metrics["summary"]).unwrap()
    );
    println!("SNAPSHOT_PROFILE_EXPORT {}", out.display());
    println!("SNAPSHOT_PROFILE_OK");
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .map(|value| value.parse().unwrap_or_else(|_| panic!("integer {name}")))
        .unwrap_or(default)
}

#[cfg(target_os = "linux")]
fn fs_type(path: &Path) -> String {
    use nix::sys::statfs::{
        BTRFS_SUPER_MAGIC, EXT4_SUPER_MAGIC, OVERLAYFS_SUPER_MAGIC, TMPFS_MAGIC, XFS_SUPER_MAGIC,
        statfs,
    };
    let kind = statfs(path).unwrap().filesystem_type();
    [
        (EXT4_SUPER_MAGIC, "ext4"),
        (BTRFS_SUPER_MAGIC, "btrfs"),
        (XFS_SUPER_MAGIC, "xfs"),
        (TMPFS_MAGIC, "tmpfs"),
        (OVERLAYFS_SUPER_MAGIC, "overlayfs"),
    ]
    .into_iter()
    .find_map(|(magic, name)| (magic == kind).then(|| name.to_owned()))
    .unwrap_or_else(|| format!("magic:{:#x}", kind.0))
}

/// macOS reports the name directly (`apfs`, `tmpfs` for RAM disks).
#[cfg(not(target_os = "linux"))]
fn fs_type(path: &Path) -> String {
    nix::sys::statfs::statfs(path).unwrap().filesystem_type_name().to_owned()
}

const SCOPES: [&str; 4] = ["snapshot", "history", "write", "other"];

fn scope_name(operation: Operation) -> &'static str {
    match operation {
        Operation::Snapshot => "snapshot",
        Operation::History => "history",
        Operation::Write => "write",
        Operation::Other => "other",
    }
}

fn optional_distribution(values: Vec<f64>) -> Value {
    if values.is_empty() {
        Value::Null
    } else {
        distribution(values)
    }
}

// Core::conn() lock samples for one phase, on any thread. `write` is every
// apply/decide/record_observed commit (background HistoryAppended included);
// `other` is reads such as hub replay, overlays and ServerInfo status.
fn lock_metrics(measurements: &Measurements, wall_us: f64) -> Value {
    let over = |values: &[f64], ms: f64| values.iter().filter(|v| **v > ms * 1000.0).count();
    let mut out = serde_json::Map::new();
    for name in ["snapshot", "history", "write", "other", "all"] {
        let selected = || {
            measurements
                .locks
                .iter()
                .filter(move |sample| name == "all" || scope_name(sample.operation) == name)
        };
        let hold: Vec<f64> = selected().map(|sample| sample.hold_us).collect();
        let wait: Vec<f64> = selected().map(|sample| sample.wait_us).collect();
        let held: f64 = hold.iter().sum();
        out.insert(name.into(), json!({
            "count":hold.len(),
            "hold_over_1ms":over(&hold, 1.0),"hold_over_5ms":over(&hold, 5.0),"hold_over_10ms":over(&hold, 10.0),
            "wait_over_1ms":over(&wait, 1.0),"wait_over_5ms":over(&wait, 5.0),"wait_over_10ms":over(&wait, 10.0),
            "hold_total_us":held,"hold_share_of_wall":held / wall_us,"wait_total_us":wait.iter().sum::<f64>(),
            "hold_us":optional_distribution(hold),"wait_us":optional_distribution(wait),
        }));
    }
    let mut longest: Vec<_> = measurements.locks.iter().collect();
    longest.sort_by(|a, b| b.hold_us.total_cmp(&a.hold_us));
    longest.truncate(5);
    out.insert("longest_holds".into(), json!(longest));
    let mut queries = serde_json::Map::new();
    for name in SCOPES {
        let elapsed: Vec<f64> = measurements
            .queries
            .iter()
            .filter(|sample| scope_name(sample.operation) == name)
            .map(|sample| sample.elapsed_us)
            .collect();
        let bodies = measurements.bodies.iter().filter(|sample| scope_name(sample.operation) == name);
        queries.insert(name.into(), json!({"count":elapsed.len(),"over_1ms":over(&elapsed, 1.0),"lifetime_total_us":elapsed.iter().sum::<f64>(),"lifetime_us":optional_distribution(elapsed),
            "body_parse_total_us":bodies.clone().map(|sample| sample.elapsed_us).sum::<f64>(),
            "body_parse_connection_held_us":bodies.filter(|sample| sample.connection_held).map(|sample| sample.elapsed_us).sum::<f64>()}));
    }
    out.insert("sql_statements".into(), Value::Object(queries));
    Value::Object(out)
}

/// One background replying thread: its runtime-created agent's writes and
/// what its (optional) stream consumer received.
#[derive(Default)]
struct Background {
    id: String,
    emitted: AtomicU64,
    /// Next contiguous durable index received; gaps and reordering panic.
    delivered: AtomicU64,
    duplicates: AtomicU64,
    live: AtomicU64,
    resyncs: AtomicU64,
    interrupted: AtomicU64,
    pending: parking_lot::Mutex<HashMap<u64, Instant>>,
    durable_us: parking_lot::Mutex<Vec<f64>>,
}

impl Background {
    fn entry(&self, index: u64) -> String {
        format!("{}-{index:06}", self.id)
    }

    fn accept(&self, entry_id: Option<&str>) {
        let Some(index) = entry_id
            .and_then(|id| id.strip_prefix(self.id.as_str()))
            .and_then(|id| id.strip_prefix('-'))
            .map(|index| index.parse::<u64>().unwrap())
        else {
            return;
        };
        let next = self.delivered.load(Ordering::SeqCst);
        if index < next {
            self.duplicates.fetch_add(1, Ordering::SeqCst);
            return;
        }
        assert_eq!(index, next, "{}: durable writes delivered in order without gaps", self.id);
        if let Some(start) = self.pending.lock().remove(&index) {
            self.durable_us.lock().push(us(start));
        }
        self.delivered.store(next + 1, Ordering::SeqCst);
    }
}

async fn consume_background(handle: StreamHandle, background: Arc<Background>) {
    while let Some(event) = handle.next().await {
        let items = match event {
            StreamEvent::Items { items } => items,
            StreamEvent::Interrupted { .. } => {
                background.interrupted.fetch_add(1, Ordering::SeqCst);
                continue;
            }
            StreamEvent::Ended { end } => panic!("{} stream ended: {end:?}", background.id),
        };
        for item in items {
            match item {
                StreamItem::Thread(ThreadItem::Timeline { item, .. }) => {
                    background.accept(item.entry_id.as_deref());
                }
                // A resumed or overflowed stream restarts from a snapshot.
                StreamItem::Thread(ThreadItem::Snapshot { snapshot, .. }) => {
                    background.resyncs.fetch_add(1, Ordering::SeqCst);
                    for item in &snapshot.items {
                        background.accept(item.entry_id.as_deref());
                    }
                }
                StreamItem::Thread(ThreadItem::Live {
                    event: ui::LiveEvent::StreamDelta { .. },
                }) => {
                    background.live.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }
    }
}

// The same event shape as the #37 writer, per background thread.
async fn produce_background(
    background: Arc<Background>,
    agent: FakeAgent,
    stop: Arc<AtomicBool>,
    scale: usize,
    interval: Duration,
    track: bool,
) {
    let mut parent = None;
    let delta = "Concurrent streamed text λ ".repeat(24 * scale);
    let body = "streamed content\n".repeat(64 * scale);
    while !stop.load(Ordering::SeqCst) {
        let index = background.emitted.load(Ordering::SeqCst);
        let message = p::NativeMessageId::new(format!("{}-message-{index}", background.id));
        agent.push_event(AgentEvent::MessageStarted {
            message: message.clone(),
            role: p::MessageRole::Assistant,
        });
        agent.push_event(AgentEvent::MessageDelta {
            message: message.clone(),
            block: 0,
            kind: p::DeltaKind::Text,
            text: delta.clone(),
        });
        agent.push_event(AgentEvent::MessageCompleted { message });
        let id = NativeEntryId::new(background.entry(index));
        if track {
            background.pending.lock().insert(index, Instant::now());
        }
        agent.push_event(AgentEvent::HistoryAppended {
            entry: HistoryEntry {
                id: id.clone(),
                parent: parent.clone(),
                timestamp_ms: None,
                content: EntryContent::AssistantMessage {
                    blocks: vec![ContentBlock::Text {
                        text: format!("Background durable write {index}: {body}"),
                    }],
                    model: None,
                    stop: Some(p::StopReason::Stop),
                    error: None,
                    usage: None,
                },
            },
        });
        parent = Some(id);
        background.emitted.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(interval).await;
    }
}

/// Scheduling lag of a task on the server runtime: how late a 1 ms sleep
/// resumes (Tokio timer granularity is 1 ms, so the idle floor is up to ~1 ms).
#[derive(Default)]
struct Probe {
    stop: AtomicBool,
    lag_us: parking_lot::Mutex<Vec<f64>>,
    global_queue_depth: parking_lot::Mutex<Vec<f64>>,
}

impl Probe {
    fn take(&self) -> (Vec<f64>, Vec<f64>) {
        (
            std::mem::take(&mut *self.lag_us.lock()),
            std::mem::take(&mut *self.global_queue_depth.lock()),
        )
    }
}

async fn run_probe(probe: Arc<Probe>) {
    let metrics = tokio::runtime::Handle::current().metrics();
    while !probe.stop.load(Ordering::SeqCst) {
        let start = Instant::now();
        tokio::time::sleep(Duration::from_millis(1)).await;
        let lag = us(start) - 1000.0;
        probe.lag_us.lock().push(lag);
        probe
            .global_queue_depth
            .lock()
            .push(metrics.global_queue_depth() as f64);
    }
}

fn busy(server: &tokio::runtime::Handle) -> Duration {
    let metrics = server.metrics();
    (0..metrics.num_workers())
        .map(|worker| metrics.worker_total_busy_duration(worker))
        .sum()
}

// Foreground B=TARGET selected: open its snapshot stream through the synced
// barrier, then cheap RPCs and the older history page. Only ids are checked in
// the loop so client-side assertion work does not distort the measurement.
async fn foreground_phase(
    connection: &ServerConnection,
    expected: &[String],
    samples: usize,
    probe: &Probe,
    server: &tokio::runtime::Handle,
    backgrounds: &[Arc<Background>],
) -> Value {
    let sum = |field: fn(&Background) -> &AtomicU64| -> u64 {
        backgrounds
            .iter()
            .map(|background| field(background).load(Ordering::SeqCst))
            .sum()
    };
    for background in backgrounds {
        background.durable_us.lock().clear();
    }
    let _ = noli_core::snapshot_profile::drain();
    let _ = probe.take();
    let emitted = sum(|b| &b.emitted);
    let delivered = sum(|b| &b.delivered);
    let live = sum(|b| &b.live);
    let busy_start = busy(server);
    let start = Instant::now();
    let (mut snapshot_us, mut barrier_us, mut info_us, mut history_us) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for _ in 0..samples {
        let (event, arrival, barrier, _) = native_initial(
            connection,
            StreamRequest::Thread {
                thread_id: TARGET.into(),
                after: None,
            },
        )
        .await;
        snapshot_us.push(arrival);
        barrier_us.push(barrier);
        let page = snapshot(&event);
        assert_eq!(ids(&page.items), expected[80..]);
        for _ in 0..INFO_CALLS {
            let start = Instant::now();
            let info = connection.call(UiCommand::ServerInfo, None).await.unwrap();
            info_us.push(us(start));
            assert!(matches!(info, UiCommandResult::ServerInfo(_)));
        }
        let start = Instant::now();
        let history = connection
            .call(
                UiCommand::ThreadsHistory {
                    thread_id: TARGET.into(),
                    before: page.before.clone().unwrap(),
                    limit: Some(u32::MAX),
                },
                None,
            )
            .await
            .unwrap();
        history_us.push(us(start));
        let UiCommandResult::ThreadsHistory(older) = history else {
            panic!("actual history result");
        };
        assert_eq!(ids(&older.items), expected[..80]);
        assert!(older.before.is_none());
    }
    let wall_us = us(start);
    let busy_us = (busy(server) - busy_start).as_secs_f64() * 1e6;
    let locks = noli_core::snapshot_profile::drain();
    let (lag, depth) = probe.take();
    let durable_us: Vec<f64> = backgrounds
        .iter()
        .flat_map(|background| std::mem::take(&mut *background.durable_us.lock()))
        .collect();
    let writes = sum(|b| &b.emitted) - emitted;
    json!({
        "wall_ms":wall_us / 1000.0,
        "foreground":{
            "snapshot_delivery_us":distribution(snapshot_us),
            "barrier_delivery_us":distribution(barrier_us),
            "server_info_us":distribution(info_us),
            "history_us":distribution(history_us),
        },
        "executor":{
            "probe_lag_us":distribution(lag.clone()),
            // The timer floor makes most idle samples ~1 ms late; count beyond it.
            "probe_lag_over_2ms":lag.iter().filter(|v| **v > 2000.0).count(),
            "probe_lag_over_5ms":lag.iter().filter(|v| **v > 5000.0).count(),
            "probe_lag_over_10ms":lag.iter().filter(|v| **v > 10_000.0).count(),
            "global_queue_depth":distribution(depth),
            "worker_busy_ratio":busy_us / (server.metrics().num_workers() as f64 * wall_us),
        },
        "core_locks":lock_metrics(&locks, wall_us),
        "background":{
            "durable_writes":writes,
            "durable_writes_per_s":writes as f64 / (wall_us / 1e6),
            "durable_delivered":sum(|b| &b.delivered) - delivered,
            "live_deltas_delivered":sum(|b| &b.live) - live,
            "durable_emit_to_delivery_us":optional_distribution(durable_us),
        },
    })
}

#[test]
#[ignore = "on-disk executor contention profile; see the module documentation"]
fn executor_contention_profile() {
    let workers = env_usize("EXECUTOR_PROFILE_WORKERS", 4);
    // The client is a separate process in production; its decoding must not
    // run on (and be counted against) the server's executor.
    let server = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .thread_name("profile-server")
        .enable_all()
        .build()
        .unwrap();
    let client = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("profile-client")
        .enable_all()
        .build()
        .unwrap();
    let metrics = client.block_on(executor_contention(server.handle().clone(), workers));
    drop(client);
    drop(server);
    println!(
        "EXECUTOR_PROFILE_METRICS {}",
        serde_json::to_string(&metrics).unwrap()
    );
    println!("EXECUTOR_PROFILE_OK");
}

async fn executor_contention(server: tokio::runtime::Handle, workers: usize) -> Value {
    let scale = profile_scale();
    let threads = env_usize("EXECUTOR_PROFILE_THREADS", 8);
    let streams = env_usize("EXECUTOR_PROFILE_STREAMS", 1) != 0;
    let shared = env_usize("EXECUTOR_PROFILE_SHARED_CONNECTION", 1) != 0;
    let interval = Duration::from_millis(env_usize("EXECUTOR_PROFILE_INTERVAL_MS", 10) as u64);
    let samples = env_usize("EXECUTOR_PROFILE_SAMPLES", 30);
    assert!(samples > 0, "EXECUTOR_PROFILE_SAMPLES must be positive");
    let parent = std::env::var_os("EXECUTOR_PROFILE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")));
    std::fs::create_dir_all(&parent).unwrap();
    let data_directory = tempfile::tempdir_in(&parent).unwrap();
    let data_fs = fs_type(data_directory.path());
    assert_ne!(data_fs, "tmpfs", "measure SQLite on a real disk");
    let socket_directory = tempfile::tempdir().unwrap();
    let paths = ServerPaths::new(
        socket_directory.path().join("srv"),
        data_directory.path().join("data"),
    );
    let folder = data_directory.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let expected = seed(&paths, &folder, scale);
    let ids: Vec<String> = (0..threads).map(|t| format!("{BACKGROUND}-{t:02}")).collect();
    {
        let core = Core::open(&paths.database()).unwrap();
        // Concurrent replying threads each own a checkout (a worktree in the
        // app); one shared checkout admits only one running thread.
        for id in &ids {
            let checkout = folder.join(id);
            std::fs::create_dir(&checkout).unwrap();
            create_thread(&core, id, &checkout, &ProjectId::new(PROJECT));
        }
    }
    support::managed_selection(&paths.data);
    let agents = Arc::new(parking_lot::Mutex::new(Vec::<FakeAgent>::new()));
    let captured = agents.clone();
    let factory: AgentFactory = Arc::new(move |_| {
        let agent = FakeAgent::new();
        captured.lock().push(agent.clone());
        Arc::new(agent) as Arc<dyn Agent>
    });
    let running = server
        .spawn(noli_server::start(noli_server::Config {
            paths: paths.clone(),
            secret_store: ui::SecretStoreKind::File,
            limits: noli_wire::Limits::DEFAULT,
            agent: Some(factory),
        }))
        .await
        .unwrap()
        .unwrap();
    let runtime = running.profile_runtime().clone();
    let start_position = runtime.core().head().unwrap();
    let connection = ServerConnection::start(
        Machine::this_device(),
        Arc::new(LocalSocket::connect_only(paths.socket())),
        ConnectOptions::new(client_info()),
    );
    // The first ServerInfo probes the host; later ones are the cheap cached path.
    tokio::time::timeout(WAIT, connection.call(UiCommand::ServerInfo, None))
        .await
        .unwrap()
        .unwrap();
    let second = (!shared).then(|| {
        ServerConnection::start(
            Machine::this_device(),
            Arc::new(LocalSocket::connect_only(paths.socket())),
            ConnectOptions::new(client_info()),
        )
    });
    let probe = Arc::new(Probe::default());
    let probe_task = server.spawn(run_probe(probe.clone()));
    for _ in 0..WARMUP {
        let (event, _, _, _) = native_initial(
            &connection,
            StreamRequest::Thread {
                thread_id: TARGET.into(),
                after: None,
            },
        )
        .await;
        assert_snapshot(snapshot(&event), &expected);
    }
    // No background agent, stream or write exists yet.
    let baseline = foreground_phase(&connection, &expected, samples, &probe, &server, &[]).await;
    let background_connection = second.as_ref().unwrap_or(&connection);
    let mut backgrounds = Vec::with_capacity(threads);
    let mut consumers = Vec::new();
    let mut handles = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let background = Arc::new(Background {
            id: id.clone(),
            ..Background::default()
        });
        if streams {
            let handle = background_connection.open(StreamRequest::Thread {
                thread_id: id.clone(),
                after: None,
            });
            drain_initial(&handle).await;
            handles.push(handle.id());
            consumers.push(tokio::spawn(consume_background(handle, background.clone())));
        }
        let sending = runtime.clone();
        let thread = id.clone();
        server
            .spawn(async move {
                sending
                    .send(
                        &thread,
                        "Start background replies".into(),
                        vec![],
                        ui::PromptDelivery::Prompt,
                    )
                    .await
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(agents.lock().len(), index + 1, "one runtime-created agent per thread");
        backgrounds.push(background);
    }
    // Agents started and streams open, but nothing produced: separates
    // background startup/idle cost from production contention.
    let idle = if threads == 0 {
        Value::Null
    } else {
        foreground_phase(&connection, &expected, samples, &probe, &server, &backgrounds).await
    };
    let contended = if threads == 0 {
        Value::Null
    } else {
        let stop = Arc::new(AtomicBool::new(false));
        let producers: Vec<_> = backgrounds
            .iter()
            .zip(agents.lock().iter())
            .map(|(background, agent)| {
                server.spawn(produce_background(
                    background.clone(),
                    agent.clone(),
                    stop.clone(),
                    scale,
                    interval,
                    streams,
                ))
            })
            .collect();
        for background in &backgrounds {
            wait_for_counter(&background.emitted, 0).await;
            if streams {
                wait_for_counter(&background.delivered, 0).await;
            }
        }
        let phase = foreground_phase(&connection, &expected, samples, &probe, &server, &backgrounds).await;
        stop.store(true, Ordering::SeqCst);
        for producer in producers {
            producer.await.unwrap();
        }
        phase
    };
    probe.stop.store(true, Ordering::SeqCst);
    probe_task.await.unwrap();
    // Every write is durable in order on its own binding and, with streams,
    // was delivered once, in order, to the native client.
    let mut totals = json!({"emitted":0,"delivered":0,"duplicates":0,"live":0,"resyncs":0,"interrupted":0});
    for background in &backgrounds {
        let produced = background.emitted.load(Ordering::SeqCst);
        if streams && produced > 0 {
            wait_for_counter(&background.delivered, produced - 1).await;
            assert_eq!(background.delivered.load(Ordering::SeqCst), produced);
            assert!(background.pending.lock().is_empty());
        }
        let thread = ThreadId::new(&background.id);
        let binding = runtime.core().thread(&thread).unwrap().binding_id.unwrap();
        let entries: Vec<_> = runtime
            .core()
            .entries(&thread, &BindingId::new(binding))
            .unwrap()
            .into_iter()
            .filter(|entry| entry.id.as_str().starts_with(background.id.as_str()))
            .collect();
        let durable: Vec<String> = entries.iter().map(|entry| entry.id.to_string()).collect();
        let wanted: Vec<String> = (0..produced).map(|index| background.entry(index)).collect();
        assert_eq!(durable, wanted, "{}: every write durable in order", background.id);
        assert!(entries.iter().all(|entry| entry.on_path));
        for pair in entries.windows(2) {
            assert_eq!(pair[1].parent.as_ref(), Some(&pair[0].id));
        }
        for (field, value) in [
            ("emitted", produced),
            ("delivered", background.delivered.load(Ordering::SeqCst)),
            ("duplicates", background.duplicates.load(Ordering::SeqCst)),
            ("live", background.live.load(Ordering::SeqCst)),
            ("resyncs", background.resyncs.load(Ordering::SeqCst)),
            ("interrupted", background.interrupted.load(Ordering::SeqCst)),
        ] {
            totals[field] = json!(totals[field].as_u64().unwrap() + value);
        }
    }
    if threads > 0 {
        assert!(runtime.core().head().unwrap() > start_position, "shared Core journal advanced");
        if streams {
            assert!(totals["live"].as_u64().unwrap() > 0, "live deltas reached background clients");
        }
    }
    for consumer in consumers {
        consumer.abort();
        let _ = consumer.await;
    }
    connection.shutdown().await;
    if let Some(second) = &second {
        second.shutdown().await;
    }
    drop(runtime);
    running.shutdown();
    tokio::time::timeout(WAIT, running.wait())
        .await
        .unwrap()
        .unwrap();
    let socket_fs = fs_type(socket_directory.path());
    let data_path = data_directory.path().display().to_string();
    drop(data_directory);
    drop(socket_directory);
    json!({
        "format":1,
        "config":{
            "background_threads":threads,"scale":scale,"background_streams":streams,
            "background_streams_open":handles.len(),"shared_connection":shared,
            "producer_interval_ms":interval.as_millis() as u64,"samples":samples,"server_info_calls_per_sample":INFO_CALLS,
            "server_workers":workers,"client_workers":2,
            "cpus":std::thread::available_parallelism().unwrap().get(),
            "data_dir":data_path,"data_fs":data_fs,"socket_fs":socket_fs,
            "target_items":TOTAL,"target_snapshot_items":ui::MAX_HISTORY_PAGE,
            "limits":noli_wire::Limits::DEFAULT,"transcript_read_permits":1,
        },
        "baseline":baseline,
        "idle":idle,
        "contended":contended,
        "background_totals":totals,
        "measurement_notes":[
            "Server and test client run on separate Tokio runtimes; probe, producers and the server share the server runtime.",
            "Probe lag is 1 ms sleep lateness on the server runtime, including the 1 ms timer granularity floor.",
            "Core lock samples are every Core::conn() acquisition in the phase on any thread; write is apply/decide/record_observed commits (background HistoryAppended included).",
            "Baseline has no background threads; idle has the agents started and background streams open but no production.",
        ],
    })
}
