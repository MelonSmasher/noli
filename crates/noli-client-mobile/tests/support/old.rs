//! A Noli server from before compatibility negotiation, behind the paired
//! application ingress the core dials: its descriptor has no
//! `ui_api_versions` or `features`, and `welcome` grants `terminal.stream`
//! at most. It records every message the phone sends, answers each request
//! with a recognisable error and ends each stream, so a test can tell
//! exactly what reached it.

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use noli_ui_api::{ErrorClass, Retry, UiError};
use noli_wire::{ClientMessage, Outcome, ServerMessage, StreamEnd};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

pub struct OldServer {
    dir: tempfile::TempDir,
    received: Arc<Mutex<Vec<ClientMessage>>>,
    task: tokio::task::JoinHandle<()>,
}

impl OldServer {
    pub async fn start() -> OldServer {
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("mesh-ingress.sock")).unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&received);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, Arc::clone(&log)));
            }
        });
        OldServer { dir, received, task }
    }

    /// Where the fake core bridges granted tunnels.
    pub fn ingress(&self) -> PathBuf {
        self.dir.path().join("mesh-ingress.sock")
    }

    /// The `command` tag of every request received, in order.
    pub fn requests(&self) -> Vec<&'static str> {
        self.received
            .lock()
            .iter()
            .filter_map(|message| match message {
                ClientMessage::Request { request, .. } => Some(request.command.name()),
                _ => None,
            })
            .collect()
    }

    /// The `stream` tag of every stream opened, in order.
    pub fn opens(&self) -> Vec<&'static str> {
        self.received
            .lock()
            .iter()
            .filter_map(|message| match message {
                ClientMessage::Open { stream, .. } => Some(stream.name()),
                _ => None,
            })
            .collect()
    }

    pub fn stop(self) {
        self.task.abort();
    }
}

/// Reads up to and including `end`, one byte at a time so nothing after it
/// is consumed.
async fn read_until(stream: &mut UnixStream, end: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    while !bytes.ends_with(end) {
        bytes.push(stream.read_u8().await.ok()?);
        if bytes.len() > 64 << 10 {
            return None;
        }
    }
    Some(bytes)
}

async fn serve(mut stream: UnixStream, log: Arc<Mutex<Vec<ClientMessage>>>) {
    // The paired-application preface the core sends first.
    let Some(_preface) = read_until(&mut stream, b"\n").await else { return };
    let Some(head) = read_until(&mut stream, b"\r\n\r\n").await else { return };
    let head = String::from_utf8(head).unwrap();
    if head.starts_with(&format!("GET {} ", noli_wire::DESCRIPTOR_PATH)) {
        let body = descriptor().to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        return;
    }
    let key = head
        .lines()
        .find_map(|line| line.split_once(':').filter(|(name, _)| name.eq_ignore_ascii_case("sec-websocket-key")))
        .map(|(_, value)| value.trim().to_owned())
        .expect("a WebSocket upgrade");
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: {}\r\n\r\n",
        derive_accept_key(key.as_bytes())
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    let mut ws = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
    while let Some(Ok(frame)) = ws.next().await {
        let Message::Text(text) = frame else { continue };
        let message: ClientMessage = noli_wire::decode(&text).unwrap();
        let reply = match &message {
            ClientMessage::Hello { features, .. } => Some(json!({
                "type": "welcome", "wire_version": 1, "server": descriptor(),
                "session": { "session_id": "old", "method": "paired_key", "scopes": ["read", "operate", "admin"], "expires_ms": null },
                "limits": noli_wire::Limits::DEFAULT,
                "features": features.iter().filter(|name| *name == noli_wire::FEATURE_TERMINAL_STREAM).collect::<Vec<_>>(),
            })),
            ClientMessage::Request { id, .. } => Some(reply(ServerMessage::Result {
                id: *id,
                outcome: Outcome::Err {
                    error: UiError {
                        class: ErrorClass::Input,
                        code: "fixture.received".into(),
                        message: "The old server received this request.".into(),
                        correlation_id: String::new(),
                        retry: Retry::Never,
                    },
                },
            })),
            ClientMessage::Open { id, .. } => Some(reply(ServerMessage::End { id: *id, end: StreamEnd::Completed })),
            ClientMessage::Ping { nonce } => Some(reply(ServerMessage::Pong { nonce: *nonce })),
            _ => None,
        };
        log.lock().push(message);
        if let Some(reply) = reply
            && ws.send(Message::text(reply.to_string())).await.is_err()
        {
            return;
        }
    }
}

fn reply(message: ServerMessage) -> Value {
    serde_json::to_value(&message).unwrap()
}

/// A pre-negotiation descriptor, verbatim: no `ui_api_versions`, no
/// `features`.
fn descriptor() -> Value {
    json!({
        "wire_versions": [1], "server_version": "0.1.0", "server_id": "old-server", "label": "old",
        "hostname": "old", "os": "linux", "arch": "x86_64", "auth": { "methods": ["paired_key"] },
    })
}
