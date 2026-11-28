//! Compatibility negotiation against older, current and newer servers: the
//! transport-neutral core (built without `desktop`, as on mobile) talking
//! to an in-test server whose descriptor and `welcome` are given verbatim,
//! and which records every message it receives.
//!
//! - An old server (no `ui_api_versions` or `features` in its descriptor,
//!   granting only `terminal.stream`) gets no command or stream of a gated
//!   family from a gating client: they fail locally, and the recorded
//!   traffic shows none was sent.
//! - A newer server's unknown features are ignored, and what both know is
//!   used.
//! - No version in common fails once with `server_update_required` or
//!   `client_update_required`, without a reconnect loop.
//! - A client that doesn't gate (desktop) keeps sending to old servers.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
// Unix only: the fake server is axum on a Unix socket.
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::get;
use noli_client::transport::StageFn;
use noli_client::{
    ByteStream, ConnectError, ConnectOptions, ConnectionState, Machine, ServerConnection,
    StreamEvent, Transport, TransportSpec,
};
use noli_ui_api::{
    AuthMethod, ErrorClass, GatewayRequest, Retry, Scope, StreamRequest, UiCommand, UiError,
};
use noli_wire::{ClientMessage, Limits, Outcome, ServerMessage, SessionGrant, StreamEnd};
use parking_lot::Mutex;
use serde_json::{Value, json};

/// What a pre-negotiation server's descriptor looked like.
fn old_descriptor() -> Value {
    json!({
        "wire_versions": [1], "server_version": "0.1.0", "server_id": "old", "label": "old",
        "hostname": "old", "os": "linux", "arch": "x86_64",
        "auth": { "methods": ["paired_key"] },
    })
}

/// A newer server: more versions, a field this build doesn't know, and
/// features it doesn't know next to the ones it does.
fn newer_descriptor() -> Value {
    let mut features = noli_wire::features::feature_names();
    features.extend(["tasks@2".to_owned(), "holograms@1".to_owned()]);
    json!({
        "wire_versions": [1, 2], "server_version": "9.0.0", "server_id": "newer", "label": "newer",
        "hostname": "newer", "os": "linux", "arch": "x86_64",
        "auth": { "methods": ["paired_key"] },
        "ui_api_versions": [1, 2], "features": features, "compression": "zstd",
    })
}

struct Fake {
    descriptor: Value,
    /// What `welcome` grants of the client's offer; extra names are sent
    /// even though nobody offered them, as a misbehaving newer server might.
    grant: Box<dyn Fn(&[String]) -> Vec<String> + Send + Sync>,
    descriptors: AtomicU32,
    sockets: AtomicU32,
    received: Mutex<Vec<ClientMessage>>,
}

impl Fake {
    fn new(descriptor: Value, grant: impl Fn(&[String]) -> Vec<String> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            descriptor,
            grant: Box::new(grant),
            descriptors: AtomicU32::new(0),
            sockets: AtomicU32::new(0),
            received: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<&'static str> {
        self.received
            .lock()
            .iter()
            .filter_map(|message| match message {
                ClientMessage::Request { request, .. } => Some(request.command.name()),
                _ => None,
            })
            .collect()
    }

    fn opens(&self) -> Vec<&'static str> {
        self.received
            .lock()
            .iter()
            .filter_map(|message| match message {
                ClientMessage::Open { stream, .. } => Some(stream.name()),
                _ => None,
            })
            .collect()
    }

    fn offered(&self) -> Vec<String> {
        self.received
            .lock()
            .iter()
            .find_map(|message| match message {
                ClientMessage::Hello { features, .. } => Some(features.clone()),
                _ => None,
            })
            .expect("hello")
    }
}

/// Old servers granted `terminal.stream` and nothing else.
fn old_grant(offered: &[String]) -> Vec<String> {
    offered.iter().filter(|name| *name == noli_wire::FEATURE_TERMINAL_STREAM).cloned().collect()
}

struct Server {
    fake: Arc<Fake>,
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

async fn serve(fake: Arc<Fake>) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("server.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let app = Router::new()
        .route(noli_wire::DESCRIPTOR_PATH, get(descriptor))
        .route(noli_wire::WS_PATH, get(upgrade))
        .with_state(Arc::clone(&fake));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { fake, socket, _dir: dir }
}

async fn descriptor(State(fake): State<Arc<Fake>>) -> impl IntoResponse {
    fake.descriptors.fetch_add(1, Ordering::SeqCst);
    axum::Json(fake.descriptor.clone())
}

async fn upgrade(State(fake): State<Arc<Fake>>, ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(move |socket| connection(fake, socket))
}

async fn send(ws: &mut WebSocket, message: Value) -> bool {
    ws.send(Message::Text(message.to_string().into())).await.is_ok()
}

/// Records everything; answers every request with a recognisable error and
/// ends every stream, so a test can tell what reached the server.
async fn connection(fake: Arc<Fake>, mut ws: WebSocket) {
    fake.sockets.fetch_add(1, Ordering::SeqCst);
    let Some(Ok(Message::Text(text))) = ws.recv().await else { return };
    let hello: ClientMessage = noli_wire::decode(&text).unwrap();
    let ClientMessage::Hello { features, .. } = &hello else { return };
    let granted = (fake.grant)(features);
    fake.received.lock().push(hello);
    let session = SessionGrant {
        session_id: "s".into(),
        method: AuthMethod::PairedKey,
        scopes: vec![Scope::Read, Scope::Operate, Scope::Admin],
        expires_ms: None,
    };
    // Raw JSON: the descriptor carries fields this build may not know.
    let welcome = json!({
        "type": "welcome", "wire_version": 1, "server": fake.descriptor, "session": session,
        "limits": Limits::DEFAULT, "features": granted,
    });
    if !send(&mut ws, welcome).await {
        return;
    }
    while let Some(Ok(Message::Text(text))) = ws.recv().await {
        let message: ClientMessage = noli_wire::decode(&text).unwrap();
        let reply = match &message {
            ClientMessage::Request { id, .. } => Some(ServerMessage::Result {
                id: *id,
                outcome: Outcome::Err {
                    error: UiError {
                        class: ErrorClass::Input,
                        code: "fixture.received".into(),
                        message: "The fixture received this request.".into(),
                        correlation_id: String::new(),
                        retry: Retry::Never,
                    },
                },
            }),
            ClientMessage::Open { id, .. } => Some(ServerMessage::End { id: *id, end: StreamEnd::Completed }),
            ClientMessage::Ping { nonce } => Some(ServerMessage::Pong { nonce: *nonce }),
            _ => None,
        };
        fake.received.lock().push(message);
        if let Some(reply) = reply
            && !send(&mut ws, serde_json::to_value(&reply).unwrap()).await
        {
            return;
        }
    }
}

#[derive(Debug)]
struct UnixTransport(PathBuf);

#[async_trait]
impl Transport for UnixTransport {
    fn describe(&self) -> String {
        "test socket".into()
    }

    async fn prepare(&self, _stage: StageFn<'_>) -> Result<(), ConnectError> {
        Ok(())
    }

    async fn connect(&self) -> Result<Box<dyn ByteStream>, ConnectError> {
        tokio::net::UnixStream::connect(&self.0)
            .await
            .map(|s| Box::new(s) as Box<dyn ByteStream>)
            .map_err(|e| ConnectError::transient("server_unreachable", e.to_string()))
    }

    async fn shutdown(&self) {}
}

fn connect(server: &Server, gate: bool) -> ServerConnection {
    let mut options = ConnectOptions::new(noli_wire::ClientInfo { name: "test".into(), version: "0".into(), device: "test".into(), kind: None });
    options.backoff = noli_client::Backoff::new(Duration::from_millis(20), Duration::from_millis(20));
    options.call_wait = Duration::from_secs(10);
    options.gate_features = gate;
    let machine = Machine {
        id: "a".repeat(64),
        label: "paired server".into(),
        name_override: None,
        hostname: None,
        transport: TransportSpec::Mesh { instance_id: "a".repeat(64) },
    };
    ServerConnection::start(machine, Arc::new(UnixTransport(server.socket.clone())), options)
}

async fn within<T>(what: &str, f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), f).await.unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn settled(client: &ServerConnection) -> ConnectionState {
    let mut watch = client.watch();
    within("a settled state", async {
        loop {
            let state = watch.borrow_and_update().clone();
            if matches!(state, ConnectionState::Connected { .. } | ConnectionState::Failed { .. }) {
                return state;
            }
            watch.changed().await.unwrap();
        }
    })
    .await
}

fn features(state: &ConnectionState) -> Vec<String> {
    match state {
        ConnectionState::Connected { features, .. } => features.clone(),
        other => panic!("expected connected, got {other:?}"),
    }
}

/// One command of every gated family mobile uses.
fn gated_commands() -> Vec<UiCommand> {
    let approvals: UiCommand = serde_json::from_value(json!({
        "command": "forge.approvals",
        "subject": { "kind": "thread", "thread_id": "t" },
        "request": { "op": "read", "operation_id": "o" },
    }))
    .unwrap_or_else(|e| panic!("forge.approvals fixture: {e}"));
    let forge_read = UiCommand::ForgeResources {
        thread_id: "t".into(),
        request: noli_ui_api::ForgeResourcesRequest::ResolveReview { number: "1".into() },
    };
    // An ordinary `inputs.answer` is baseline; answering a forge approval
    // needs forge.approvals@1.
    let approval_answer: UiCommand = serde_json::from_value(json!({
        "command": "inputs.answer", "thread_id": "t", "request_id": "r",
        "answer": { "kind": "forge_approval", "answer": { "operation_id": "o", "digest": "d", "decision": { "decision": "deny" } } },
    }))
    .unwrap_or_else(|e| panic!("inputs.answer fixture: {e}"));
    vec![
        approval_answer,
        UiCommand::TaskDispatcher { project_id: "p".into() },
        forge_read,
        approvals,
        UiCommand::QueuedResume { thread_id: "t".into() },
        UiCommand::PreferencesGet,
        UiCommand::Gateway { request: GatewayRequest::AccountsList },
        UiCommand::Gateway { request: GatewayRequest::UsageProjects { keys: vec![] } },
    ]
}

async fn ended(client: &ServerConnection, request: StreamRequest) -> StreamEnd {
    let stream = client.open(request);
    match within("the stream to end", stream.next()).await {
        Some(StreamEvent::Ended { end }) => end,
        other => panic!("expected an end, got {other:?}"),
    }
}

#[tokio::test]
async fn an_old_server_gets_no_traffic_for_families_it_never_advertised() {
    let server = serve(Fake::new(old_descriptor(), old_grant)).await;
    let client = connect(&server, true);
    let state = settled(&client).await;
    assert_eq!(features(&state), [noli_wire::FEATURE_TERMINAL_STREAM], "only what the old server granted");
    assert_eq!(server.fake.offered(), noli_wire::features::feature_names(), "hello offers every feature");

    for command in gated_commands() {
        let name = command.name();
        let error = within(name, client.call(command, None)).await.expect_err(name);
        assert_eq!((error.class, error.code.as_str()), (ErrorClass::Capability, "feature.unsupported"), "{name}");
        assert_eq!(error.retry, Retry::Never, "{name}");
    }
    for request in [StreamRequest::Preferences, StreamRequest::Gateway {}] {
        match ended(&client, request).await {
            StreamEnd::Failed { error } => assert_eq!(error.code, "feature.unsupported"),
            other => panic!("expected failed, got {other:?}"),
        }
    }
    // A baseline command still reaches the server, and orders after
    // everything above on the one connection.
    let answered = within("server.info", client.call(UiCommand::ServerInfo, None)).await.unwrap_err();
    assert_eq!(answered.code, "fixture.received");
    assert_eq!(server.fake.requests(), ["server.info"], "no gated command was sent");
    assert!(server.fake.opens().is_empty(), "no gated stream was opened");
    assert_eq!(server.fake.sockets.load(Ordering::SeqCst), 1, "refusals never reconnect");
    assert!(matches!(client.state(), ConnectionState::Connected { .. }));
    client.shutdown().await;
}

/// A server with the Gateway but without project metadata never receives
/// `usage.projects` (an unknown Gateway operation would close the whole
/// connection there); every other Gateway call still reaches it.
#[tokio::test]
async fn project_metadata_reads_need_their_own_gateway_feature() {
    let gateway_only = |offered: &[String]| offered.iter()
        .filter(|name| *name == noli_wire::FEATURE_TERMINAL_STREAM || *name == noli_wire::FEATURE_GATEWAY).cloned().collect();
    let server = serve(Fake::new(old_descriptor(), gateway_only)).await;
    let client = connect(&server, true);
    let state = settled(&client).await;
    assert_eq!(features(&state), [noli_wire::FEATURE_TERMINAL_STREAM, noli_wire::FEATURE_GATEWAY]);
    let projects = UiCommand::Gateway { request: GatewayRequest::UsageProjects { keys: vec!["[\"m\",\"p\"]".into()] } };
    let refused = within("usage.projects", client.call(projects.clone(), None)).await.unwrap_err();
    assert_eq!((refused.class, refused.code.as_str(), refused.retry), (ErrorClass::Capability, "feature.unsupported", Retry::Never));
    let answered = within("accounts.list", client.call(UiCommand::Gateway { request: GatewayRequest::AccountsList }, None)).await.unwrap_err();
    assert_eq!(answered.code, "fixture.received");
    assert_eq!(server.fake.requests(), ["gateway"], "only the ordinary Gateway call was sent");
    assert!(matches!(client.state(), ConnectionState::Connected { .. }));
    client.shutdown().await;

    // A server granting the feature receives it.
    let server = serve(Fake::new(newer_descriptor(), |offered| offered.to_vec())).await;
    let client = connect(&server, true);
    settled(&client).await;
    let answered = within("usage.projects", client.call(projects, None)).await.unwrap_err();
    assert_eq!(answered.code, "fixture.received");
    assert_eq!(server.fake.requests(), ["gateway"]);
    client.shutdown().await;
}

#[tokio::test]
async fn a_newer_server_is_used_for_what_both_know_and_unknown_features_are_ignored() {
    let fake = Fake::new(newer_descriptor(), |offered| {
        let mut granted = offered.to_vec();
        granted.push("holograms@1".into());
        granted
    });
    let server = serve(fake).await;
    let client = connect(&server, true);
    let state = settled(&client).await;
    assert_eq!(features(&state), noli_wire::features::feature_names(), "unknown features are ignored");
    let ConnectionState::Connected { server: descriptor, .. } = &state else { unreachable!() };
    assert!(descriptor.features.iter().any(|name| name == "tasks@2"), "the server's own list is kept for update hints");

    for command in gated_commands() {
        let name = command.name();
        let error = within(name, client.call(command, None)).await.expect_err(name);
        assert_eq!(error.code, "fixture.received", "{name} reached the server");
    }
    assert!(matches!(ended(&client, StreamRequest::Preferences).await, StreamEnd::Completed));
    assert_eq!(server.fake.opens(), ["preferences"]);
    client.shutdown().await;
}

#[tokio::test]
async fn no_version_in_common_names_the_side_to_update_without_retrying() {
    let cases = [
        (json!({ "wire_versions": [2, 3] }), "client_update_required"),
        (json!({ "wire_versions": [0] }), "server_update_required"),
        (json!({ "ui_api_versions": [5] }), "client_update_required"),
    ];
    for (patch, code) in cases {
        let mut descriptor = old_descriptor();
        for (key, value) in patch.as_object().unwrap() {
            descriptor[key] = value.clone();
        }
        let server = serve(Fake::new(descriptor, old_grant)).await;
        let client = connect(&server, true);
        match settled(&client).await {
            ConnectionState::Failed { code: got, reason } => {
                assert_eq!(got, code, "{patch}");
                assert!(reason.contains("Update"), "actionable: {reason}");
            }
            other => panic!("{patch}: expected failed, got {other:?}"),
        }
        // Failed waits for an explicit reconnect: no loop, no WebSocket.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(matches!(client.state(), ConnectionState::Failed { .. }));
        assert_eq!(server.fake.descriptors.load(Ordering::SeqCst), 1, "{patch}: fetched once");
        assert_eq!(server.fake.sockets.load(Ordering::SeqCst), 0, "{patch}: never said hello");
        client.shutdown().await;
    }
}

/// Desktop doesn't gate: against an old server it keeps sending what it
/// always sent (the old server implements it or answers an error), while
/// `terminal.stream` stays gated for everyone.
#[tokio::test]
async fn a_client_that_does_not_gate_keeps_working_with_old_servers() {
    let server = serve(Fake::new(old_descriptor(), |_| Vec::new())).await;
    let client = connect(&server, false);
    let state = settled(&client).await;
    assert!(features(&state).is_empty());
    let error = within("preferences.get", client.call(UiCommand::PreferencesGet, None)).await.unwrap_err();
    assert_eq!(error.code, "fixture.received");
    match ended(&client, StreamRequest::Terminal { terminal_id: "x".into(), after: None }).await {
        StreamEnd::Failed { error } => assert_eq!(error.code, "terminal.stream_unsupported"),
        other => panic!("expected failed, got {other:?}"),
    }
    assert_eq!(server.fake.requests(), ["preferences.get"]);
    assert!(server.fake.opens().is_empty());
    client.shutdown().await;
}
