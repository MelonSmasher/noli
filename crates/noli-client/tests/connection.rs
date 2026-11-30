//! `ServerConnection` against an in-test fake `noli-server` (axum on a Unix
//! socket) that speaks boundary D: descriptor, hello/welcome, requests,
//! credit-based durable streams with a prunable journal, receipts and
//! `commands.status`, and controls to drop connections or go silent.

#![allow(clippy::expect_used, clippy::unwrap_used)]
// Unix only: the fake server is axum on a Unix socket.
#![cfg(unix)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::get;
use noli_client::transport::StageFn;
use noli_client::{
    Backoff, ByteStream, ConnectError, ConnectOptions, ConnectionState, Machine, ServerConnection,
    StreamEvent, Transport,
};
use noli_ui_api::{
    AuthMethod, CommandStatus, Cursor, FolderListing, Scope, ShellItem, SnapshotReason, StreamItem,
    StreamRequest, TerminalItem, UiCommand, UiCommandResult,
};
use noli_wire::{
    AuthDescriptor, ClientInfo, ClientMessage, Limits, Outcome, RequestId, ServerDescriptor,
    ServerMessage, SessionGrant,
};
use parking_lot::Mutex;
use tokio::sync::watch;

// ---------------------------------------------------------------------------
// Fake server
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Fake {
    /// Position → the items of that change, in order.
    journal: Mutex<Vec<(u64, Vec<StreamItem>)>>,
    /// Positions at or below this are gone.
    floor: Mutex<u64>,
    /// Bumped on every journal change.
    head: watch::Sender<u64>,
    /// Bumping it drops every connection.
    generation: watch::Sender<u64>,
    connections: AtomicU32,
    /// Answer nothing after `welcome` (not even pings).
    mute: AtomicBool,
    /// Hold `fs.list_folders` results until two are pending, then answer
    /// them newest first.
    reverse: AtomicBool,
    /// On the next mutation: record its receipt and run it, then drop the
    /// connection before the result.
    drop_after_receipt: AtomicBool,
    /// On the next mutation: drop the connection before receiving it.
    drop_before_receipt: AtomicBool,
    receipts: Mutex<HashMap<String, Outcome>>,
    runs: AtomicU32,
    status_calls: AtomicU32,
    /// Stored results have expired: `commands.status` answers `finished`.
    expired: AtomicBool,
    /// The descriptor's server id; `None` is "fake-server". Changing it
    /// plays a reset or reinstalled server behind the same address.
    server_id: Mutex<Option<String>>,
    /// The `after` of every shell stream opened, in order.
    shell_opens: Mutex<Vec<Option<u64>>>,
    /// `items` frames sent on shell streams.
    shell_frames: AtomicU32,
    limits: Mutex<Option<Limits>>,
    /// Negotiate `terminal.stream` when the client asks for it.
    terminal_stream: AtomicBool,
    /// The fake PTY's whole output; offsets are byte offsets into it.
    terminal_output: Mutex<String>,
    /// The `after` of every terminal stream opened, in order.
    terminal_opens: Mutex<Vec<Option<u64>>>,
    /// Send the next shell frame as a newer server would: with an item
    /// this client can't decode.
    unreadable: AtomicBool,
}

fn removed(p: u64, id: String) -> StreamItem {
    StreamItem::Shell(ShellItem::ThreadRemoved {
        position: Cursor(p),
        thread_id: id,
    })
}

impl Fake {
    /// Appends a change at the next position with two items sharing it.
    fn append(&self) -> u64 {
        let mut journal = self.journal.lock();
        let p = journal.last().map(|e| e.0).unwrap_or(*self.floor.lock()) + 1;
        journal.push((
            p,
            vec![removed(p, format!("t{p}a")), removed(p, format!("t{p}b"))],
        ));
        drop(journal);
        self.head.send_replace(p);
        p
    }

    fn prune_through(&self, p: u64) {
        self.journal.lock().retain(|e| e.0 > p);
        *self.floor.lock() = p;
    }

    fn head(&self) -> u64 {
        self.journal
            .lock()
            .last()
            .map(|e| e.0)
            .unwrap_or(*self.floor.lock())
    }

    fn terminal_print(&self, text: &str) {
        self.terminal_output.lock().push_str(text);
        self.head.send_modify(|_| {});
    }

    fn drop_connections(&self) {
        self.generation.send_modify(|g| *g += 1);
    }

    fn descriptor(&self) -> ServerDescriptor {
        ServerDescriptor {
            wire_versions: vec![noli_wire::WIRE_VERSION],
            server_version: "0.1.0".into(),
            server_id: self.server_id.lock().clone().unwrap_or_else(|| "fake-server".into()),
            label: "fake".into(),
            hostname: "fake".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            auth: AuthDescriptor {
                methods: vec![AuthMethod::PeerCredentials, AuthMethod::PairedKey],
            },
            ui_api_versions: vec![1],
            features: vec![noli_wire::FEATURE_TERMINAL_STREAM.into()],
        }
    }
}

struct Server {
    fake: Arc<Fake>,
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

async fn serve() -> Server {
    let dir = tempfile::tempdir().expect("tmp");
    let socket = dir.path().join("server.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    let fake = Arc::new(Fake::default());
    let app = Router::new()
        .route(
            noli_wire::DESCRIPTOR_PATH,
            get(|State(fake): State<Arc<Fake>>| async move { axum::Json(fake.descriptor()) }),
        )
        .route(noli_wire::WS_PATH, get(upgrade))
        .with_state(Arc::clone(&fake));
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    Server {
        fake,
        socket,
        _dir: dir,
    }
}

async fn upgrade(State(fake): State<Arc<Fake>>, ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(move |socket| connection(fake, socket))
}

async fn send(ws: &mut WebSocket, message: &ServerMessage) -> bool {
    ws.send(Message::Text(
        noli_wire::encode(message).expect("encode").into(),
    ))
    .await
    .is_ok()
}

/// A path whose listing comes back as a newer server would send it: under a
/// result this client can't decode.
const NEWER: &str = "/newer";

/// Sends `message` with `from` replaced by `to`: a frame from a newer server
/// that uses a value this build doesn't know.
async fn send_newer(ws: &mut WebSocket, message: &ServerMessage, from: &str, to: &str) -> bool {
    let text = noli_wire::encode(message).expect("encode");
    assert!(text.contains(from), "{from} isn't in {text}");
    ws.send(Message::Text(text.replace(from, to).into())).await.is_ok()
}

struct OpenShell {
    id: RequestId,
    /// Last position sent.
    cursor: u64,
    credit: u32,
    snapshot: Option<SnapshotReason>,
}

struct OpenTerminal {
    id: RequestId,
    /// Byte offset sent through; `None` until the initial reset.
    cursor: Option<u64>,
    credit: u32,
}

async fn connection(fake: Arc<Fake>, mut ws: WebSocket) {
    fake.connections.fetch_add(1, Ordering::SeqCst);
    let mut generation = fake.generation.subscribe();
    generation.borrow_and_update();
    let mut head = fake.head.subscribe();
    let Some(Ok(Message::Text(hello))) = ws.recv().await else {
        return;
    };
    let Ok(ClientMessage::Hello { features, .. }) = noli_wire::decode::<ClientMessage>(&hello) else {
        return;
    };
    let limits = fake.limits.lock().clone().unwrap_or(Limits::DEFAULT);
    send(
        &mut ws,
        &ServerMessage::Welcome {
            wire_version: noli_wire::WIRE_VERSION,
            server: fake.descriptor(),
            session: SessionGrant {
                session_id: "s".into(),
                method: AuthMethod::PeerCredentials,
                scopes: vec![Scope::Read, Scope::Operate, Scope::Admin],
                expires_ms: None,
            },
            limits,
            features: features
                .into_iter()
                .filter(|f| {
                    f == noli_wire::FEATURE_TERMINAL_STREAM
                        && fake.terminal_stream.load(Ordering::SeqCst)
                })
                .collect(),
        },
    )
    .await;
    if fake.mute.load(Ordering::SeqCst) {
        loop {
            tokio::select! {
                _ = generation.changed() => return,
                m = ws.recv() => if m.is_none() { return },
            }
        }
    }
    let mut shell: Option<OpenShell> = None;
    let mut terminal: Option<OpenTerminal> = None;
    let mut held: Vec<(RequestId, Outcome)> = Vec::new();
    loop {
        // Send what credit allows.
        if let Some(s) = shell.as_mut() {
            while s.credit > 0 {
                let items = if let Some(reason) = s.snapshot.take() {
                    let p = fake.head();
                    s.cursor = p;
                    vec![StreamItem::Shell(ShellItem::Snapshot {
                        reason,
                        position: Cursor(p),
                        projects: vec![],
                        threads: vec![],
                    })]
                } else {
                    let next = fake.journal.lock().iter().find(|e| e.0 > s.cursor).cloned();
                    match next {
                        Some((p, items)) => {
                            s.cursor = p;
                            items
                        }
                        None => break,
                    }
                };
                s.credit -= 1;
                fake.shell_frames.fetch_add(1, Ordering::SeqCst);
                let message = ServerMessage::Items { id: s.id, items };
                let sent = if fake.unreadable.swap(false, Ordering::SeqCst) {
                    send_newer(&mut ws, &message, "\"thread_removed\"", "\"thread_from_a_newer_server\"").await
                } else {
                    send(&mut ws, &message).await
                };
                if !sent {
                    return;
                }
            }
        }
        if let Some(t) = terminal.as_mut() {
            while t.credit > 0 {
                let output = fake.terminal_output.lock().clone();
                let end = output.len() as u64;
                let item = match t.cursor {
                    None => TerminalItem::Reset {
                        reason: SnapshotReason::Initial,
                        offset: Cursor(end),
                        data: output,
                    },
                    Some(c) if c < end => TerminalItem::Output {
                        offset: Cursor(end),
                        data: output[c as usize..].to_owned(),
                        echo_fence: 0,
                        discipline: noli_ui_api::TerminalDiscipline {
                            canonical: true,
                            echo: true,
                            echo_erase: true,
                            erase: Some(0x7f),
                        },
                    },
                    Some(_) => break,
                };
                t.cursor = Some(end);
                t.credit -= 1;
                let items = vec![StreamItem::Terminal(item)];
                if !send(&mut ws, &ServerMessage::Items { id: t.id, items }).await {
                    return;
                }
            }
        }
        let frame = tokio::select! {
            _ = generation.changed() => return,
            _ = head.changed() => continue,
            m = ws.recv() => m,
        };
        let Some(Ok(Message::Text(text))) = frame else {
            return;
        };
        let message: ClientMessage = noli_wire::decode(&text).expect("valid client message");
        match message {
            ClientMessage::Open { id, stream: StreamRequest::Terminal { after, .. }, credit } => {
                fake.terminal_opens.lock().push(after.map(|c| c.0));
                if !fake.terminal_stream.load(Ordering::SeqCst) {
                    // An old server can't decode the request and closes.
                    return;
                }
                terminal = Some(OpenTerminal { id, cursor: after.map(|c| c.0), credit });
            }
            ClientMessage::Open { id, stream, credit } => {
                let StreamRequest::Shell { after } = stream else {
                    panic!("only shell and terminal streams here");
                };
                fake.shell_opens.lock().push(after.map(|c| c.0));
                let floor = *fake.floor.lock();
                shell = Some(match after {
                    None => OpenShell {
                        id,
                        cursor: 0,
                        credit,
                        snapshot: Some(SnapshotReason::Initial),
                    },
                    Some(Cursor(a)) if a < floor => OpenShell {
                        id,
                        cursor: 0,
                        credit,
                        snapshot: Some(SnapshotReason::Pruned),
                    },
                    // Resume one position early: the client must drop what
                    // it already has (subscribe-before-snapshot overlap).
                    Some(Cursor(a)) => OpenShell {
                        id,
                        cursor: a.saturating_sub(1),
                        credit,
                        snapshot: None,
                    },
                });
            }
            ClientMessage::Credit { id, frames } => {
                if let Some(s) = shell.as_mut().filter(|s| s.id == id) {
                    s.credit += frames;
                }
                if let Some(t) = terminal.as_mut().filter(|t| t.id == id) {
                    t.credit += frames;
                }
            }
            ClientMessage::Cancel { id } => {
                if shell.as_ref().is_some_and(|s| s.id == id) {
                    shell = None;
                    send(
                        &mut ws,
                        &ServerMessage::End {
                            id,
                            end: noli_wire::StreamEnd::Cancelled,
                        },
                    )
                    .await;
                }
            }
            ClientMessage::Ping { nonce } => {
                send(&mut ws, &ServerMessage::Pong { nonce }).await;
            }
            ClientMessage::Pong { .. } | ClientMessage::Hello { .. } => {}
            ClientMessage::Request { id, request, .. } => match request.command {
                UiCommand::FsListFolders { path } => {
                    let newer = path == NEWER;
                    let outcome = Outcome::Ok {
                        result: UiCommandResult::FsListFolders(FolderListing {
                            path,
                            parent: None,
                            entries: vec![],
                        }),
                    };
                    if newer {
                        let message = ServerMessage::Result { id, outcome };
                        send_newer(&mut ws, &message, "\"fs.list_folders\"", "\"fs.list_folders_v2\"").await;
                        continue;
                    }
                    if fake.reverse.load(Ordering::SeqCst) {
                        held.push((id, outcome));
                        if held.len() == 2 {
                            for (id, outcome) in held.drain(..).rev() {
                                send(&mut ws, &ServerMessage::Result { id, outcome }).await;
                            }
                        }
                    } else {
                        send(&mut ws, &ServerMessage::Result { id, outcome }).await;
                    }
                }
                UiCommand::ProjectsIcon { project_id } => {
                    assert!(request.command_id.is_none(), "icon read has no mutation receipt");
                    assert_eq!(project_id, "p1");
                    let outcome = Outcome::Ok {
                        result: UiCommandResult::ProjectsIcon(Some(noli_ui_api::ProjectIconAsset {
                            path: "logo.svg".into(),
                            data_url: "data:image/svg+xml;base64,PHN2Zy8+".into(),
                            source_hash: "a".repeat(64), variants: Vec::new(),
                        })),
                    };
                    send(&mut ws, &ServerMessage::Result { id, outcome }).await;
                }
                UiCommand::AgentsOutput {
                    thread_id,
                    agent_id,
                    offset,
                    limit,
                } => {
                    assert!(
                        request.command_id.is_none(),
                        "output read must not acquire a mutation receipt"
                    );
                    assert_eq!(thread_id, "root");
                    assert_eq!(offset, Some(400));
                    assert_eq!(limit, Some(2));
                    let outcome = Outcome::Ok {
                        result: UiCommandResult::AgentsOutput(noli_ui_api::AgentOutput {
                            agent_id,
                            text: "older\nnewer".into(),
                            spans: vec![],
                            next_offset: Some(398),
                        }),
                    };
                    send(&mut ws, &ServerMessage::Result { id, outcome }).await;
                }
                UiCommand::TerminalWrite { sequence, .. } => {
                    assert!(request.command_id.is_none());
                    fake.runs.fetch_add(1, Ordering::SeqCst);
                    if fake.drop_after_receipt.swap(false, Ordering::SeqCst) {
                        return;
                    }
                    let outcome = Outcome::Ok {
                        result: UiCommandResult::TerminalWrite(noli_ui_api::TerminalWritten {
                            sequence,
                        }),
                    };
                    send(&mut ws, &ServerMessage::Result { id, outcome }).await;
                }
                UiCommand::ProjectsCancelClone { .. } => {
                    let command_id = request.command_id.expect("mutation carries an id").0;
                    if fake.drop_before_receipt.swap(false, Ordering::SeqCst) {
                        return;
                    }
                    let known = fake.receipts.lock().get(&command_id).cloned();
                    let outcome = match known {
                        Some(outcome) => outcome,
                        None => {
                            fake.runs.fetch_add(1, Ordering::SeqCst);
                            let outcome = Outcome::Ok {
                                result: UiCommandResult::ProjectsCancelClone,
                            };
                            fake.receipts.lock().insert(command_id, outcome.clone());
                            outcome
                        }
                    };
                    if fake.drop_after_receipt.swap(false, Ordering::SeqCst) {
                        return;
                    }
                    send(&mut ws, &ServerMessage::Result { id, outcome }).await;
                }
                UiCommand::CommandsStatus { command_id } => {
                    fake.status_calls.fetch_add(1, Ordering::SeqCst);
                    let expired = fake.expired.load(Ordering::SeqCst);
                    let status = match fake.receipts.lock().get(&command_id.0) {
                        Some(outcome) if expired => CommandStatus::Finished {
                            succeeded: matches!(outcome, Outcome::Ok { .. }),
                        },
                        Some(Outcome::Ok { result }) => CommandStatus::Succeeded {
                            result: result.clone(),
                        },
                        Some(Outcome::Err { error }) => CommandStatus::Failed {
                            error: error.clone(),
                        },
                        None => CommandStatus::NotReceived,
                    };
                    let outcome = Outcome::Ok {
                        result: UiCommandResult::CommandsStatus(Box::new(status)),
                    };
                    send(&mut ws, &ServerMessage::Result { id, outcome }).await;
                }
                other => panic!("unexpected command {other:?}"),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Client side
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct UnixTransport {
    path: PathBuf,
    /// When set, `prepare` fails with a transient error.
    fail: AtomicBool,
}

#[async_trait]
impl Transport for UnixTransport {
    fn describe(&self) -> String {
        "test socket".into()
    }

    async fn prepare(&self, _stage: StageFn<'_>) -> Result<(), ConnectError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(ConnectError::transient(
                "server_unreachable",
                "down for the test",
            ));
        }
        Ok(())
    }

    async fn connect(&self) -> Result<Box<dyn ByteStream>, ConnectError> {
        tokio::net::UnixStream::connect(&self.path)
            .await
            .map(|s| Box::new(s) as Box<dyn ByteStream>)
            .map_err(|e| ConnectError::transient("server_unreachable", e.to_string()))
    }

    async fn shutdown(&self) {}
}

fn options() -> ConnectOptions {
    let mut opts = ConnectOptions::new(ClientInfo { name: "test".into(), version: "0".into(), device: "test".into(), kind: None });
    opts.backoff = Backoff::new(Duration::from_millis(20), Duration::from_millis(20));
    opts.stream_window = 2;
    opts.call_wait = Duration::from_secs(10);
    opts
}

fn connect(server: &Server) -> ServerConnection {
    ServerConnection::start(
        Machine::this_device(),
        Arc::new(UnixTransport {
            path: server.socket.clone(),
            fail: AtomicBool::new(false),
        }),
        options(),
    )
}

#[tokio::test]
async fn project_icon_roundtrips_as_a_read_without_a_receipt() {
    let server = serve().await;
    let client = connect(&server);
    let result = within("project icon", client.call(
        UiCommand::ProjectsIcon { project_id: "p1".into() }, None,
    )).await.unwrap();
    assert_eq!(result, UiCommandResult::ProjectsIcon(Some(noli_ui_api::ProjectIconAsset {
        path: "logo.svg".into(), data_url: "data:image/svg+xml;base64,PHN2Zy8+".into(),
        source_hash: "a".repeat(64), variants: Vec::new(),
    })));
    assert!(server.fake.receipts.lock().is_empty());
    client.shutdown().await;
}

#[tokio::test]
async fn agent_output_roundtrips_as_a_read_without_a_receipt() {
    let server = serve().await;
    let client = connect(&server);
    let result = within(
        "agent output",
        client.call(
            UiCommand::AgentsOutput {
                thread_id: "root".into(),
                agent_id: "child".into(),
                offset: Some(400),
                limit: Some(2),
            },
            None,
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        result,
        UiCommandResult::AgentsOutput(noli_ui_api::AgentOutput {
            agent_id: "child".into(),
            text: "older\nnewer".into(),
            spans: vec![],
            next_offset: Some(398),
        })
    );
    assert!(server.fake.receipts.lock().is_empty());
    client.shutdown().await;
}
#[tokio::test]
async fn ephemeral_input_is_not_replayed_after_lost_acknowledgement() {
    let server = serve().await;
    let client = connect(&server);
    server.fake.drop_after_receipt.store(true, Ordering::SeqCst);
    let error = within(
        "uncertain input",
        client.call(
            UiCommand::TerminalWrite {
                terminal_id: "pty".into(),
                sequence: 1,
                data: b"dummy-audit".to_vec(),
            },
            None,
        ),
    )
    .await
    .expect_err("acknowledgement must be uncertain");
    assert_eq!(error.code, "terminal.input_uncertain");
    // Force a successful post-reconnect round trip before checking counts.
    within(
        "reconnected read",
        client.call(
            UiCommand::FsListFolders {
                path: "/tmp".into(),
            },
            None,
        ),
    )
    .await
    .expect("read");
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 1);
    assert_eq!(server.fake.status_calls.load(Ordering::SeqCst), 0);
    assert!(server.fake.receipts.lock().is_empty());
    client.shutdown().await;
}

async fn within<T>(what: &str, f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), f)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Thread ids of every `thread_removed` item, and the stream's other
/// events in order, as text.
#[derive(Default, Debug)]
struct Seen {
    ids: Vec<String>,
    log: Vec<String>,
}

/// Records the stream's next event.
async fn step(handle: &noli_client::StreamHandle, seen: &mut Seen) {
    match handle.next().await.expect("stream open") {
        StreamEvent::Items { items } => {
            for item in items {
                match item {
                    StreamItem::Shell(ShellItem::ThreadRemoved { thread_id, .. }) => {
                        seen.ids.push(thread_id);
                    }
                    StreamItem::Shell(ShellItem::Snapshot {
                        reason, position, ..
                    }) => {
                        seen.log.push(format!("snapshot {reason:?} {}", position.0));
                    }
                    other => seen.log.push(format!("{other:?}")),
                }
            }
        }
        StreamEvent::Interrupted { .. } => seen.log.push("interrupted".into()),
        StreamEvent::Ended { end } => panic!("stream ended: {end:?}"),
    }
}

/// Reads until `done` holds.
async fn read_while(
    handle: &noli_client::StreamHandle,
    seen: &mut Seen,
    what: &str,
    done: impl Fn(&Seen) -> bool,
) {
    within(what, async {
        while !done(seen) {
            step(handle, seen).await;
        }
    })
    .await;
}

/// Reads until thread `last` is seen.
async fn read_until(handle: &noli_client::StreamHandle, seen: &mut Seen, last: &str) {
    read_while(handle, seen, last, |s| s.ids.iter().any(|i| i == last)).await;
}

/// Reads until a snapshot whose log line starts with `prefix`.
async fn read_snapshot(handle: &noli_client::StreamHandle, seen: &mut Seen, prefix: &str) {
    read_while(handle, seen, prefix, |s| {
        s.log.iter().any(|l| l.starts_with(prefix))
    })
    .await;
}

fn expected_ids(range: std::ops::RangeInclusive<u64>) -> Vec<String> {
    range
        .flat_map(|p| [format!("t{p}a"), format!("t{p}b")])
        .collect()
}

#[tokio::test]
async fn results_are_matched_to_their_calls_when_they_arrive_out_of_order() {
    let server = serve().await;
    server.fake.reverse.store(true, Ordering::SeqCst);
    let conn = connect(&server);
    let list = |path: &str| conn.call(UiCommand::FsListFolders { path: path.into() }, None);
    let (a, b) = within("both results", async {
        tokio::join!(list("/first"), list("/second"))
    })
    .await;
    let path = |r: Result<UiCommandResult, noli_ui_api::UiError>| match r.expect("ok") {
        UiCommandResult::FsListFolders(listing) => listing.path,
        other => panic!("{other:?}"),
    };
    assert_eq!(path(a), "/first");
    assert_eq!(path(b), "/second");
}

#[tokio::test]
async fn a_resumed_stream_delivers_every_change_exactly_once() {
    let server = serve().await;
    let conn = connect(&server);
    let handle = conn.open(StreamRequest::Shell { after: None });
    let mut seen = Seen::default();
    read_snapshot(&handle, &mut seen, "snapshot Initial").await;
    for _ in 1..=5 {
        server.fake.append();
    }
    read_until(&handle, &mut seen, "t5b").await;

    // Drop the connection with more changes than the credit window behind
    // it, and add more while the client is away.
    for _ in 6..=8 {
        server.fake.append();
    }
    server.fake.drop_connections();
    for _ in 9..=12 {
        server.fake.append();
    }
    read_until(&handle, &mut seen, "t12b").await;
    // Once more, mid-stream.
    server.fake.drop_connections();
    for _ in 13..=14 {
        server.fake.append();
    }
    read_until(&handle, &mut seen, "t14b").await;

    assert_eq!(seen.ids, expected_ids(1..=14), "{:?}", seen.log);
    assert_eq!(seen.log[0], "snapshot Initial 0");
    assert!(
        seen.log
            .iter()
            .all(|l| l == "interrupted" || l.starts_with("snapshot Initial")),
        "{:?}",
        seen.log
    );
    assert!(server.fake.connections.load(Ordering::SeqCst) >= 3);
}

#[tokio::test]
async fn a_resume_point_the_server_pruned_starts_over_with_a_snapshot() {
    let server = serve().await;
    let conn = connect(&server);
    let handle = conn.open(StreamRequest::Shell { after: None });
    let mut seen = Seen::default();
    read_snapshot(&handle, &mut seen, "snapshot Initial").await;
    for _ in 1..=3 {
        server.fake.append();
    }
    read_until(&handle, &mut seen, "t3b").await;
    // While the client is away the server moves on and forgets 4..=5. Wait
    // until the old connection is really gone and the muted one is up, so
    // nothing after 3 reaches the client before the prune.
    server.fake.mute.store(true, Ordering::SeqCst);
    let before = server.fake.connections.load(Ordering::SeqCst);
    server.fake.drop_connections();
    read_while(&handle, &mut seen, "the interruption", |s| {
        s.log.iter().any(|l| l == "interrupted")
    })
    .await;
    within("the muted reconnection", async {
        while server.fake.connections.load(Ordering::SeqCst) == before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    for _ in 4..=6 {
        server.fake.append();
    }
    server.fake.prune_through(5);
    server.fake.mute.store(false, Ordering::SeqCst);
    server.fake.drop_connections();
    read_snapshot(&handle, &mut seen, "snapshot Pruned").await;
    server.fake.append();
    read_until(&handle, &mut seen, "t7b").await;

    assert_eq!(
        seen.ids,
        [expected_ids(1..=3), expected_ids(7..=7)].concat(),
        "the snapshot covers 4..=6; nothing pruned is replayed"
    );
    assert!(
        seen.log.iter().any(|l| l == "snapshot Pruned 6"),
        "{:?}",
        seen.log
    );
    let interrupted = seen
        .log
        .iter()
        .position(|l| l == "interrupted")
        .expect("interrupted");
    let snapshot = seen
        .log
        .iter()
        .position(|l| l == "snapshot Pruned 6")
        .expect("snapshot");
    assert!(interrupted < snapshot);
}

#[tokio::test]
async fn terminal_stream_unsupported_ends_locally_without_open() {
    let server = serve().await;
    let conn = connect(&server);
    let handle = conn.open(StreamRequest::Terminal { terminal_id: "pty".into(), after: Some(Cursor(4)) });
    let event = within("the local end", handle.next()).await;
    match event {
        Some(StreamEvent::Ended { end: noli_wire::StreamEnd::Failed { error } }) => {
            assert_eq!(error.class, noli_ui_api::ErrorClass::Unavailable);
            assert_eq!(error.code, "terminal.stream_unsupported");
        }
        other => panic!("expected a local failure, got {other:?}"),
    }
    assert!(within("the closed stream", handle.next()).await.is_none());
    // Nothing was sent that an old server would choke on: the connection
    // that refused the feature still serves calls.
    let listed = within("a call", conn.call(UiCommand::FsListFolders { path: "/x".into() }, None)).await;
    assert!(listed.is_ok());
    assert!(server.fake.terminal_opens.lock().is_empty());
    assert_eq!(server.fake.connections.load(Ordering::SeqCst), 1);
}

/// A newer server's frame can carry a value this build doesn't know. Only
/// the stream it arrived on fails; the connection, its calls and new streams
/// carry on, and frames already in flight on the failed stream are dropped.
#[tokio::test]
async fn an_unreadable_item_fails_only_its_stream() {
    let server = serve().await;
    let conn = connect(&server);
    let handle = conn.open(StreamRequest::Shell { after: None });
    let mut seen = Seen::default();
    read_snapshot(&handle, &mut seen, "snapshot Initial").await;
    server.fake.unreadable.store(true, Ordering::SeqCst);
    server.fake.append();
    server.fake.append();
    match within("the stream's end", handle.next()).await {
        Some(StreamEvent::Ended { end: noli_wire::StreamEnd::Failed { error } }) => {
            assert_eq!(error.class, noli_ui_api::ErrorClass::Capability);
            assert_eq!(error.code, "protocol.unreadable");
            assert!(error.message.contains("thread_from_a_newer_server"), "{}", error.message);
        }
        other => panic!("expected the stream to fail, got {other:?}"),
    }
    assert!(within("the closed stream", handle.next()).await.is_none());
    let listed = within("a call", conn.call(UiCommand::FsListFolders { path: "/x".into() }, None)).await;
    assert!(listed.is_ok());
    let again = conn.open(StreamRequest::Shell { after: None });
    read_snapshot(&again, &mut Seen::default(), "snapshot Initial").await;
    assert_eq!(server.fake.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_unreadable_result_fails_only_its_call() {
    let server = serve().await;
    let conn = connect(&server);
    let newer = within("the unreadable result", conn.call(UiCommand::FsListFolders { path: NEWER.into() }, None)).await;
    let error = newer.expect_err("a result this build can't read");
    assert_eq!(error.code, "protocol.unreadable");
    assert!(error.message.contains("fs.list_folders_v2"), "{}", error.message);
    let listed = within("a call", conn.call(UiCommand::FsListFolders { path: "/x".into() }, None)).await;
    assert!(listed.is_ok());
    assert_eq!(server.fake.connections.load(Ordering::SeqCst), 1);
}

/// Reads a terminal stream until its rendered text equals `want`, and
/// returns it.
async fn read_terminal(handle: &noli_client::StreamHandle, text: &mut String, interrupted: &mut bool, want: &str) {
    within(want, async {
        while text != want {
            match handle.next().await.expect("stream open") {
                StreamEvent::Items { items } => {
                    for item in items {
                        match item {
                            StreamItem::Terminal(TerminalItem::Reset { data, .. }) => *text = data,
                            StreamItem::Terminal(TerminalItem::Output { data, .. }) => text.push_str(&data),
                            other => panic!("unexpected {other:?}"),
                        }
                    }
                }
                StreamEvent::Interrupted { .. } => *interrupted = true,
                StreamEvent::Ended { end } => panic!("stream ended: {end:?}"),
            }
        }
    })
    .await;
}

#[tokio::test]
async fn terminal_stream_reopens_after_last_offset_on_reconnect() {
    let server = serve().await;
    server.fake.terminal_stream.store(true, Ordering::SeqCst);
    server.fake.terminal_print("hello");
    let conn = connect(&server);
    let handle = conn.open(StreamRequest::Terminal { terminal_id: "pty".into(), after: None });
    let (mut text, mut interrupted) = (String::new(), false);
    read_terminal(&handle, &mut text, &mut interrupted, "hello").await;
    server.fake.terminal_print(" abc");
    read_terminal(&handle, &mut text, &mut interrupted, "hello abc").await;

    server.fake.drop_connections();
    within("the interruption", async {
        while !interrupted {
            match handle.next().await.expect("stream open") {
                StreamEvent::Interrupted { .. } => interrupted = true,
                other => panic!("unexpected {other:?}"),
            }
        }
    })
    .await;
    server.fake.terminal_print(" def");
    read_terminal(&handle, &mut text, &mut interrupted, "hello abc def").await;
    server.fake.terminal_print("!");
    read_terminal(&handle, &mut text, &mut interrupted, "hello abc def!").await;

    // The reopen resumed after the last byte rendered: no reset, nothing twice.
    let opens = server.fake.terminal_opens.lock().clone();
    assert_eq!(opens, vec![None, Some(9)]);
}

#[tokio::test]
async fn a_silent_server_is_detected_and_the_client_reconnects() {
    let server = serve().await;
    server.fake.mute.store(true, Ordering::SeqCst);
    *server.fake.limits.lock() = Some(Limits {
        ping_interval_ms: 50,
        idle_timeout_ms: 300,
        ..Limits::DEFAULT
    });
    let conn = connect(&server);
    let mut states = conn.watch();
    let started = tokio::time::Instant::now();
    let idle = within("idle detection", async {
        loop {
            states.changed().await.expect("state");
            if let ConnectionState::Reconnecting { code, .. } = &*states.borrow() {
                break code.clone();
            }
        }
    })
    .await;
    assert_eq!(idle, "idle_timeout");
    assert!(started.elapsed() >= Duration::from_millis(300));
    // It comes back once the server talks again.
    server.fake.mute.store(false, Ordering::SeqCst);
    within("reconnect", async {
        loop {
            if matches!(
                *states.borrow_and_update(),
                ConnectionState::Connected { .. }
            ) {
                break;
            }
            states.changed().await.expect("state");
        }
    })
    .await;
}

#[tokio::test]
async fn a_mutation_whose_result_was_lost_is_resolved_not_rerun() {
    let server = serve().await;
    let conn = connect(&server);
    server.fake.drop_after_receipt.store(true, Ordering::SeqCst);
    let result = within(
        "the lost result",
        conn.call(
            UiCommand::ProjectsCancelClone {
                project_id: "p".into(),
            },
            None,
        ),
    )
    .await;
    assert_eq!(result.expect("ok"), UiCommandResult::ProjectsCancelClone);
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 1);
    assert_eq!(server.fake.status_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_mutation_the_server_never_received_is_sent_again_once() {
    let server = serve().await;
    let conn = connect(&server);
    server
        .fake
        .drop_before_receipt
        .store(true, Ordering::SeqCst);
    let result = within(
        "the resent call",
        conn.call(
            UiCommand::ProjectsCancelClone {
                project_id: "p".into(),
            },
            None,
        ),
    )
    .await;
    assert_eq!(result.expect("ok"), UiCommandResult::ProjectsCancelClone);
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 1);
    assert_eq!(
        server.fake.receipts.lock().len(),
        1,
        "one command id, resent"
    );
}

/// Fails every attempt with `error` and counts the attempts.
#[derive(Debug)]
struct Refusing {
    error: ConnectError,
    attempts: AtomicU32,
}

#[async_trait]
impl Transport for Refusing {
    fn describe(&self) -> String {
        "refusing".into()
    }

    async fn prepare(&self, _stage: StageFn<'_>) -> Result<(), ConnectError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        Err(self.error.clone())
    }

    async fn connect(&self) -> Result<Box<dyn ByteStream>, ConnectError> {
        Err(self.error.clone())
    }

    async fn shutdown(&self) {}
}

impl Refusing {
    fn attempts(&self) -> u32 {
        self.attempts.load(Ordering::SeqCst)
    }
}

/// A connection whose every attempt fails with `error`, retrying on
/// noli-client-mobile's schedule (1 s doubling to 5 minutes).
fn refused(error: ConnectError) -> (ServerConnection, Arc<Refusing>) {
    let transport = Arc::new(Refusing { error, attempts: AtomicU32::new(0) });
    let mut opts = options();
    opts.backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(300));
    let conn = ServerConnection::start(Machine::this_device(), Arc::clone(&transport) as Arc<dyn Transport>, opts);
    (conn, transport)
}

fn unreachable() -> ConnectError {
    ConnectError::transient("server_unreachable", "down for the test")
}

/// The next `Reconnecting` state's attempt and announced delay.
async fn next_wait(states: &mut watch::Receiver<ConnectionState>) -> (u32, u64) {
    loop {
        states.changed().await.expect("state");
        if let ConnectionState::Reconnecting { attempt, retry_in_ms, .. } = &*states.borrow_and_update() {
            return (*attempt, *retry_in_ms);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn retries_back_off_exponentially_with_jitter_up_to_five_minutes() {
    let (conn, transport) = refused(unreachable());
    let mut states = conn.watch();
    let ceilings = [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300].map(|seconds: u64| seconds * 1000);
    let mut waits = Vec::new();
    let (mut attempt, mut wait) = next_wait(&mut states).await;
    let mut announced = tokio::time::Instant::now();
    for (index, ceiling) in ceilings.into_iter().enumerate() {
        assert_eq!(attempt as usize, index + 1);
        assert!(
            (ceiling / 2..=ceiling).contains(&wait),
            "retry {attempt} waits {wait} ms, outside {}..={ceiling}",
            ceiling / 2
        );
        waits.push(wait);
        (attempt, wait) = next_wait(&mut states).await;
        // The retry ran when announced, not sooner or later (the timer has
        // 1 ms ticks).
        let waited = u64::try_from(announced.elapsed().as_millis()).unwrap();
        assert!(waited.abs_diff(waits[index]) <= 1, "retry {}: waited {waited} ms, announced {} ms", index + 1, waits[index]);
        announced = tokio::time::Instant::now();
    }
    assert_eq!(transport.attempts(), 13);
    // Jittered: the delays aren't the ceilings themselves.
    assert!(waits.iter().zip(ceilings).any(|(wait, ceiling)| *wait < ceiling), "{waits:?}");
}

#[tokio::test(start_paused = true)]
async fn a_wakeup_skips_the_wait_and_restarts_the_ladder() {
    for explicit in [false, true] {
        let (conn, transport) = refused(unreachable());
        let mut states = conn.watch();
        // Up to the 5-minute step.
        while next_wait(&mut states).await.1 < 150_000 {}
        let attempts = transport.attempts();
        let woken = tokio::time::Instant::now();
        if explicit { conn.reconnect() } else { conn.wake() }
        let (attempt, wait) = next_wait(&mut states).await;
        assert_eq!(transport.attempts(), attempts + 1, "explicit {explicit}");
        assert!(woken.elapsed() < Duration::from_millis(1), "retried {:?} after the wakeup", woken.elapsed());
        assert_eq!(attempt, 1);
        assert!((500..=1000).contains(&wait), "{wait}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_failure_only_a_change_can_fix_waits_for_a_wakeup_with_no_timer() {
    // noli-client-mobile's error while the phone's mesh node is stopped:
    // suspended in the background, or turned off.
    let (conn, transport) = refused(ConnectError::until_woken("mesh.offline", "Tailscale is offline; connect and retry"));
    let mut states = conn.watch();
    while !matches!(&*states.borrow_and_update(), ConnectionState::Failed { code, .. } if code == "mesh.offline") {
        states.changed().await.expect("state");
    }
    assert_eq!(transport.attempts(), 1);
    // An hour in the background: no attempt, no timer.
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert_eq!(transport.attempts(), 1);
    assert!(matches!(conn.state(), ConnectionState::Failed { .. }));
    // A wakeup (a network change, the foreground) tries once, then waits again.
    conn.wake();
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(transport.attempts(), 2);
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert_eq!(transport.attempts(), 2);
    assert!(matches!(conn.state(), ConnectionState::Failed { .. }));
}

/// Each attempt waits until the test says how it ends.
#[derive(Debug)]
struct Scripted {
    outcomes: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<ConnectError>>,
    attempts: AtomicU32,
}

#[async_trait]
impl Transport for Scripted {
    fn describe(&self) -> String {
        "scripted".into()
    }

    async fn prepare(&self, _stage: StageFn<'_>) -> Result<(), ConnectError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let outcome = self.outcomes.lock().await.recv().await;
        Err(outcome.unwrap_or_else(|| ConnectError::fatal("test.over", "the script ended")))
    }

    async fn connect(&self) -> Result<Box<dyn ByteStream>, ConnectError> {
        Err(ConnectError::fatal("test.unused", "never dialled"))
    }

    async fn shutdown(&self) {}
}

/// A connection whose attempts end as the test sends them, on the mobile schedule.
fn scripted() -> (ServerConnection, Arc<Scripted>, tokio::sync::mpsc::UnboundedSender<ConnectError>) {
    let (end, outcomes) = tokio::sync::mpsc::unbounded_channel();
    let transport = Arc::new(Scripted { outcomes: tokio::sync::Mutex::new(outcomes), attempts: AtomicU32::new(0) });
    let mut opts = options();
    opts.backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(300));
    let conn = ServerConnection::start(Machine::this_device(), Arc::clone(&transport) as Arc<dyn Transport>, opts);
    (conn, transport, end)
}

impl Scripted {
    fn attempts(&self) -> u32 {
        self.attempts.load(Ordering::SeqCst)
    }
}

/// Lets the supervisor run until it blocks (an attempt in flight, or a wait).
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

fn node_stopped() -> ConnectError {
    ConnectError::until_woken("mesh.offline", "Tailscale is offline")
}

#[tokio::test(start_paused = true)]
async fn wakes_during_an_attempt_that_ends_offline_retry_once_at_once() {
    // The node comes online (a wake) before the attempt it raced reports
    // its `mesh.offline` failure.
    let (conn, transport, end) = scripted();
    settle().await;
    assert_eq!(transport.attempts(), 1);
    for _ in 0..3 {
        conn.wake();
    }
    end.send(node_stopped()).unwrap();
    settle().await;
    assert_eq!(transport.attempts(), 2, "the wake held during the attempt retries as soon as it ends");
    end.send(node_stopped()).unwrap();
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert_eq!(transport.attempts(), 2, "three wakes made one retry");
    assert!(matches!(conn.state(), ConnectionState::Failed { .. }));
}

#[tokio::test(start_paused = true)]
async fn a_wake_after_an_offline_failure_retries_once() {
    // The failure is reported first, then the node comes online.
    let (conn, transport, end) = scripted();
    settle().await;
    end.send(node_stopped()).unwrap();
    settle().await;
    assert_eq!(transport.attempts(), 1);
    // A burst of wakes while waiting: one attempt.
    for _ in 0..5 {
        conn.wake();
    }
    settle().await;
    assert_eq!(transport.attempts(), 2);
    end.send(node_stopped()).unwrap();
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert_eq!(transport.attempts(), 2, "no wake was stored for later");
}

#[tokio::test(start_paused = true)]
async fn a_wake_never_redials_a_denied_machine_but_the_users_retry_does() {
    let (conn, transport, end) = scripted();
    settle().await;
    // Wakes during the attempt, which then ends in a refusal.
    conn.wake();
    conn.wake();
    end.send(ConnectError::fatal("mesh.denied", "the server refused this phone")).unwrap();
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert_eq!(transport.attempts(), 1, "the held wake was dropped");
    assert!(matches!(conn.state(), ConnectionState::Failed { code, .. } if code == "mesh.denied"));
    // Later wakes are ignored too.
    conn.wake();
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert_eq!(transport.attempts(), 1);
    // The user's retry still redials.
    conn.reconnect();
    settle().await;
    assert_eq!(transport.attempts(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_wake_during_an_attempt_that_ends_on_the_ladder_skips_the_step() {
    let (conn, transport, end) = scripted();
    settle().await;
    conn.wake();
    end.send(unreachable()).unwrap();
    settle().await;
    assert_eq!(transport.attempts(), 2, "retried without waiting the step out");
    // Without a wake the next failure waits its step.
    end.send(unreachable()).unwrap();
    settle().await;
    assert_eq!(transport.attempts(), 2);
    assert!(matches!(conn.state(), ConnectionState::Reconnecting { attempt: 1, .. }));
}

#[tokio::test]
async fn the_ladder_restarts_only_after_a_connection_stayed_up() {
    let server = serve().await;
    let mut opts = options();
    // Long enough that each `Reconnecting` is seen before the retry.
    opts.backoff = Backoff::new(Duration::from_millis(200), Duration::from_millis(200));
    opts.stable_after = Duration::from_millis(1500);
    let transport = UnixTransport { path: server.socket.clone(), fail: AtomicBool::new(false) };
    let conn = ServerConnection::start(Machine::this_device(), Arc::new(transport), opts);
    let mut states = conn.watch();
    connected(&conn).await;
    // A connection that drops at once is no recovery: the count goes on.
    for expected in 1..=3 {
        server.fake.drop_connections();
        let (attempt, _) = within("the drop", next_wait(&mut states)).await;
        assert_eq!(attempt, expected);
        connected(&conn).await;
    }
    // One that stayed up past `stable_after` starts the ladder over.
    tokio::time::sleep(Duration::from_millis(1700)).await;
    server.fake.drop_connections();
    let (attempt, _) = within("the drop", next_wait(&mut states)).await;
    assert_eq!(attempt, 1);
}

/// Exercises production MeshTunnel/IPC plus descriptor, WebSocket and RPC over
/// an in-process Unix helper fixture. TLS/pairing authorization is tested by the
/// real helper suite, not bypassed in production transport code.
#[tokio::test]
async fn paired_mesh_tunnel_carries_descriptor_handshake_and_rpc() {
    use noli_client::{MeshClient, MeshRequest, MeshTunnel, TransportSpec};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let server = serve().await;
    let directory = tempfile::tempdir().unwrap();
    let control = directory.path().join("mesh.sock");
    let listener = tokio::net::UnixListener::bind(&control).unwrap();
    let socket = server.socket.clone();
    let helper = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let socket = socket.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<MeshRequest>(&line).unwrap(),
                    MeshRequest::Dial {
                        instance_id: "a".repeat(64)
                    }
                );
                let mut remote = tokio::net::UnixStream::connect(&socket).await.unwrap();
                let mut stream = reader.into_inner();
                stream
                    .write_all(b"{\"ok\":true,\"value\":null}\n")
                    .await
                    .unwrap();
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut remote).await;
            });
        }
    });
    let machine = Machine {
        id: "mesh-test".into(),
        label: "Paired worker".into(),
        name_override: None,
        hostname: None,
        transport: TransportSpec::Mesh {
            instance_id: "a".repeat(64),
        },
    };
    let client = ServerConnection::start(
        machine,
        Arc::new(MeshTunnel::new(MeshClient::new(control), "a".repeat(64))),
        options(),
    );
    let result = within(
        "mesh RPC",
        client.call(
            UiCommand::AgentsOutput {
                thread_id: "root".into(),
                agent_id: "child".into(),
                offset: Some(400),
                limit: Some(2),
            },
            None,
        ),
    )
    .await
    .unwrap();
    assert!(
        matches!(result, UiCommandResult::AgentsOutput(output) if output.text == "older\nnewer")
    );
    assert!(matches!(client.state(), ConnectionState::Connected { .. }));
    client.shutdown().await;
    helper.abort();
}

// ---------------------------------------------------------------------------
// Recovery after process death: admitted operations and stream checkpoints
// ---------------------------------------------------------------------------

async fn connected(conn: &ServerConnection) {
    let mut states = conn.watch();
    within("the connection", async {
        while !matches!(*states.borrow_and_update(), ConnectionState::Connected { .. }) {
            states.changed().await.expect("state");
        }
    })
    .await;
}

fn cancel_clone(project: &str) -> UiCommand {
    UiCommand::ProjectsCancelClone { project_id: project.into() }
}

#[tokio::test]
async fn admitted_operations_resolve_by_receipt_across_process_death_and_never_resend() {
    use noli_client::{OperationStatus, OperationTarget, Uncertainty};

    let server = serve().await;
    let conn = connect(&server);
    connected(&conn).await;

    // Only mutations are admitted; terminal input never becomes one.
    let read = conn.admit(&UiCommand::FsListFolders { path: "/".into() }).expect_err("read");
    assert_eq!(read.code, "operation.read");
    let input = UiCommand::TerminalWrite { terminal_id: "pty".into(), sequence: 1, data: b"secret".to_vec() };
    assert_eq!(conn.admit(&input).expect_err("ephemeral").code, "operation.ephemeral");

    let operation = conn.admit(&cancel_clone("p")).expect("admitted");
    assert_eq!(operation.server_id, "fake-server");
    assert_eq!(operation.command, "projects.cancel_clone");
    assert_eq!(operation.target, OperationTarget::Project { project_id: "p".into() });

    // Killed after recording, before dispatch: the server never saw it, and
    // asking sends nothing.
    let restarted = connect(&server);
    let status = within("status", restarted.operation_status(&operation)).await.unwrap();
    assert_eq!(status, OperationStatus::Uncertain { reason: Uncertainty::NotReceived });
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 0);

    // A different command under the admitted id is refused locally.
    let wrong = within("mismatch", restarted.dispatch(&operation, cancel_clone("q"), None)).await;
    assert_eq!(wrong.expect_err("mismatch").code, "operation.mismatch");
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 0);

    // Dispatched; the result is lost with the connection: resolved by
    // receipt within the process, under the admitted id.
    server.fake.drop_after_receipt.store(true, Ordering::SeqCst);
    let result = within("dispatch", restarted.dispatch(&operation, cancel_clone("p"), None)).await;
    assert_eq!(result.expect("resolved"), UiCommandResult::ProjectsCancelClone);
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 1);
    assert!(server.fake.receipts.lock().contains_key(&operation.command_id.0));

    // Killed after dispatch: the next process reads the receipt; an explicit
    // retry under the same id runs nothing again.
    let again = connect(&server);
    let status = within("status", again.operation_status(&operation)).await.unwrap();
    assert_eq!(status, OperationStatus::Succeeded { result: UiCommandResult::ProjectsCancelClone });
    within("retry", again.dispatch(&operation, cancel_clone("p"), None)).await.expect("same result");
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 1, "one command id ran once");

    // Pruned result: finished, but uncertain how.
    server.fake.expired.store(true, Ordering::SeqCst);
    let status = within("status", again.operation_status(&operation)).await.unwrap();
    assert_eq!(status, OperationStatus::Uncertain { reason: Uncertainty::ResultExpired { succeeded: true } });

    // The machine now answers as another server: its receipts can't answer,
    // and the operation is never sent there.
    *server.fake.server_id.lock() = Some("reset-server".into());
    let calls = server.fake.status_calls.load(Ordering::SeqCst);
    let reset = connect(&server);
    let status = within("status", reset.operation_status(&operation)).await.unwrap();
    assert_eq!(
        status,
        OperationStatus::Uncertain { reason: Uncertainty::ServerChanged { server_id: "reset-server".into() } }
    );
    let refused = within("dispatch", reset.dispatch(&operation, cancel_clone("p"), None)).await;
    assert_eq!(refused.expect_err("server changed").code, "operation.server_changed");
    assert_eq!(server.fake.status_calls.load(Ordering::SeqCst), calls, "nothing was asked of the new server");
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 1);

    // An admission belongs to its machine.
    let mut foreign = operation.clone();
    foreign.machine_id = "elsewhere".into();
    let refused = within("status", reset.operation_status(&foreign)).await;
    assert_eq!(refused.expect_err("foreign").code, "operation.mismatch");
    for conn in [conn, restarted, again, reset] {
        conn.shutdown().await;
    }
}

#[tokio::test]
async fn a_dispatched_operation_the_server_never_received_is_not_sent_again() {
    use noli_client::{OperationStatus, Uncertainty};
    use noli_ui_api::ErrorClass;

    let server = serve().await;
    let conn = connect(&server);
    connected(&conn).await;
    let operation = conn.admit(&cancel_clone("p")).expect("admitted");

    // The connection drops before the server records the command. `call`
    // would send it again on the next connection; a journaled dispatch
    // reads the receipt and leaves the decision to the user.
    server.fake.drop_before_receipt.store(true, Ordering::SeqCst);
    let lost = within("dispatch", conn.dispatch(&operation, cancel_clone("p"), None)).await;
    let error = lost.expect_err("not received");
    assert_eq!((error.class, error.code.as_str()), (ErrorClass::Unavailable, "operation.not_received"));
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 0, "nothing ran");
    assert!(server.fake.receipts.lock().is_empty(), "nothing was sent again");
    let status = within("status", conn.operation_status(&operation)).await.unwrap();
    assert_eq!(status, OperationStatus::Uncertain { reason: Uncertainty::NotReceived });

    // The user's explicit retry sends it, under the same id, once.
    within("retry", conn.dispatch(&operation, cancel_clone("p"), None)).await.expect("ran");
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 1);
    conn.shutdown().await;
}

#[tokio::test]
async fn admission_needs_a_live_connection() {
    let server = serve().await;
    let transport = Arc::new(UnixTransport { path: server.socket.clone(), fail: AtomicBool::new(true) });
    let conn = ServerConnection::start(Machine::this_device(), transport, options());
    let error = conn.admit(&cancel_clone("p")).expect_err("offline");
    assert_eq!(error.code, "machine.offline");
    assert_eq!(server.fake.runs.load(Ordering::SeqCst), 0);
    conn.shutdown().await;
}

/// Reads `handle` until thread `last` is seen, returning the checkpoint of
/// the last `items` event read.
async fn read_checkpointed(
    handle: &noli_client::StreamHandle,
    seen: &mut Seen,
    last: &str,
) -> Option<noli_client::StreamCheckpoint> {
    let mut checkpoint = None;
    within(last, async {
        while !seen.ids.iter().any(|id| id == last) {
            let (event, mark) = handle.next_checkpointed().await.expect("stream open");
            if let StreamEvent::Items { items } = event {
                assert!(mark.is_some(), "a durable stream's items carry a checkpoint");
                checkpoint = mark;
                for item in items {
                    match item {
                        StreamItem::Shell(ShellItem::ThreadRemoved { thread_id, .. }) => seen.ids.push(thread_id),
                        StreamItem::Shell(ShellItem::Snapshot { reason, position, .. }) => {
                            seen.log.push(format!("snapshot {reason:?} {}", position.0));
                        }
                        other => seen.log.push(format!("{other:?}")),
                    }
                }
            }
        }
    })
    .await;
    checkpoint
}

#[tokio::test]
async fn a_committed_checkpoint_replays_exactly_what_was_not_committed() {
    use noli_client::StreamCheckpoint;

    let server = serve().await;
    let conn = connect(&server);
    let handle = conn.open(StreamRequest::Shell { after: None });
    let mut seen = Seen::default();
    read_snapshot(&handle, &mut seen, "snapshot Initial").await;
    for _ in 1..=3 {
        server.fake.append();
    }
    let committed = read_checkpointed(&handle, &mut seen, "t3b").await.expect("checkpoint");
    assert_eq!(committed, StreamCheckpoint { server_id: "fake-server".into(), after: Cursor(3) });
    // Received but never committed when the process dies.
    for _ in 4..=5 {
        server.fake.append();
    }
    read_checkpointed(&handle, &mut seen, "t5b").await;
    drop(handle);
    conn.shutdown().await;

    // The next process reopens from what it committed: 4..=5 again, and
    // nothing up to 3 (the fake resumes one position early on purpose).
    let restarted = connect(&server);
    let resumed = restarted.open_at(StreamRequest::Shell { after: None }, committed).expect("durable");
    let mut replay = Seen::default();
    let checkpoint = read_checkpointed(&resumed, &mut replay, "t5b").await;
    assert_eq!(replay.ids, expected_ids(4..=5), "{:?}", replay.log);
    assert!(replay.log.iter().all(|line| !line.starts_with("snapshot")), "{:?}", replay.log);
    assert_eq!(checkpoint, Some(StreamCheckpoint { server_id: "fake-server".into(), after: Cursor(5) }));
    assert_eq!(server.fake.shell_opens.lock().last(), Some(&Some(3)));

    // Streams without positions have nothing to resume.
    let gateway = restarted.open_at(StreamRequest::Gateway {}, checkpoint.clone().unwrap());
    assert_eq!(gateway.expect_err("not durable").code, "stream.not_durable");
    restarted.shutdown().await;

    // A reset server (new id) never sees the old position: it starts over.
    *server.fake.server_id.lock() = Some("reset-server".into());
    let reset = connect(&server);
    let fresh = reset.open_at(StreamRequest::Shell { after: None }, checkpoint.unwrap()).expect("durable");
    let mut after_reset = Seen::default();
    read_snapshot(&fresh, &mut after_reset, "snapshot Initial").await;
    assert_eq!(after_reset.log.first().map(String::as_str), Some("snapshot Initial 5"), "{:?}", after_reset.log);
    server.fake.append();
    let mark = read_checkpointed(&fresh, &mut after_reset, "t6b").await.expect("checkpoint");
    assert_eq!(server.fake.shell_opens.lock().last(), Some(&None));
    assert_eq!(mark.server_id, "reset-server");
    reset.shutdown().await;
}

#[tokio::test]
async fn a_live_stream_restarts_when_another_server_answers() {
    let server = serve().await;
    let conn = connect(&server);
    let handle = conn.open(StreamRequest::Shell { after: None });
    let mut seen = Seen::default();
    read_snapshot(&handle, &mut seen, "snapshot Initial").await;
    server.fake.append();
    read_checkpointed(&handle, &mut seen, "t1b").await;
    *server.fake.server_id.lock() = Some("reset-server".into());
    server.fake.drop_connections();
    // The reopened stream starts over with a snapshot from the new server.
    let mut after = Seen::default();
    read_snapshot(&handle, &mut after, "snapshot Initial").await;
    server.fake.append();
    let mark = read_checkpointed(&handle, &mut after, "t2b").await.expect("checkpoint");
    assert_eq!(after.ids, expected_ids(2..=2));
    assert_eq!(*server.fake.shell_opens.lock(), vec![None, None], "the reopen sent no foreign position");
    assert_eq!(mark.server_id, "reset-server");
    conn.shutdown().await;
}

#[tokio::test]
async fn a_stalled_consumer_stops_credit_at_the_window() {
    let server = serve().await;
    let conn = connect(&server);
    let handle = conn.open(StreamRequest::Shell { after: None });
    let mut seen = Seen::default();
    read_snapshot(&handle, &mut seen, "snapshot Initial").await;
    let before = server.fake.shell_frames.load(Ordering::SeqCst);
    // The consumer stops reading while the server has 20 changes for it.
    for _ in 1..=20 {
        server.fake.append();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = server.fake.shell_frames.load(Ordering::SeqCst) - before;
    assert_eq!(sent, options().stream_window, "the server sends only what credit allows");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(server.fake.shell_frames.load(Ordering::SeqCst) - before, sent, "and nothing more while stalled");
    // Reading again grants credit again; every change arrives once, in order.
    read_until(&handle, &mut seen, "t20b").await;
    assert_eq!(seen.ids, expected_ids(1..=20));
    conn.shutdown().await;
}
