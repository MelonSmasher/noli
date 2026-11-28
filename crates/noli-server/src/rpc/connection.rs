//! One WebSocket connection: handshake, authentication, the request and
//! stream registry, liveness and closing.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures::{SinkExt, StreamExt};
use noli_ui_api::{ErrorClass, Retry};
use noli_wire::{
    ClientMessage, CloseReason, RefusedCode, RequestId, ServerMessage, SessionGrant, StreamEnd,
};
use noli_wire::features::Projection;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::requests::{self, Caller, error};
use super::streams::{self, Credit, StreamCtx};
use super::{Shared, now_ms};
use crate::listener::PeerIdentity;

/// Frames queued for the socket. Bounded, so a client that stops reading
/// stops the producers (streams wait on credit long before this fills).
const OUTBOX: usize = 256;

/// Unfinished requests and open streams, by client id. Each entry has a
/// token so a finished task never removes a later entry that reused its id.
#[derive(Debug, Default)]
pub(crate) struct Registry {
    entries: Mutex<HashMap<u64, Entry>>,
    next: AtomicU64,
}

#[derive(Debug)]
struct Entry {
    token: u64,
    cancel: CancellationToken,
    /// Streams only.
    credit: Option<Arc<Credit>>,
}

impl Registry {
    /// Registers `id`; `None` when it is already in use.
    fn insert(
        &self,
        id: RequestId,
        credit: Option<Arc<Credit>>,
        parent: &CancellationToken,
    ) -> Option<(u64, CancellationToken)> {
        let mut entries = self.entries.lock();
        if entries.contains_key(&id.0) {
            return None;
        }
        let token = self.next.fetch_add(1, Ordering::Relaxed);
        let cancel = parent.child_token();
        entries.insert(
            id.0,
            Entry {
                token,
                cancel: cancel.clone(),
                credit,
            },
        );
        Some((token, cancel))
    }

    pub(crate) fn remove(&self, id: RequestId, token: u64) {
        let mut entries = self.entries.lock();
        if entries.get(&id.0).is_some_and(|e| e.token == token) {
            entries.remove(&id.0);
        }
    }

    fn cancel(&self, id: RequestId) {
        if let Some(entry) = self.entries.lock().get(&id.0) {
            entry.cancel.cancel();
        }
    }

    fn credit(&self, id: RequestId, frames: u32) {
        if let Some(credit) = self
            .entries
            .lock()
            .get(&id.0)
            .and_then(|e| e.credit.clone())
        {
            credit.grant(frames);
        }
    }

    fn counts(&self) -> (usize, usize) {
        let entries = self.entries.lock();
        let streams = entries.values().filter(|e| e.credit.is_some()).count();
        (entries.len() - streams, streams)
    }
}

fn encode(message: &ServerMessage) -> Option<String> {
    match noli_wire::encode(message) {
        Ok(text) => Some(text),
        Err(e) => {
            tracing::error!(error = %e, "message could not be encoded");
            None
        }
    }
}

pub(crate) async fn run(shared: Arc<Shared>, peer: PeerIdentity, socket: WebSocket) {
    let (mut sink, mut source) = socket.split();
    let (out, mut outbox) = mpsc::channel::<String>(OUTBOX);
    // The writer: everything the connection sends goes through `out`, so a
    // `closing` queued last is sent last.
    let writer = tokio::spawn(async move {
        while let Some(text) = outbox.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                return;
            }
        }
        let _ = sink
            .send(Message::Close(Some(CloseFrame {
                code: axum::extract::ws::close_code::NORMAL,
                reason: "".into(),
            })))
            .await;
        let _ = sink.close().await;
    });
    let idle = Duration::from_millis(shared.limits.idle_timeout_ms);
    let span = tracing::info_span!("connection", peer = %peer.description);
    let _span = span.enter();

    // -- Handshake
    let hello = tokio::time::timeout(idle, source.next()).await;
    let hello = match hello {
        Ok(Some(Ok(Message::Text(text)))) => noli_wire::decode::<ClientMessage>(&text).ok(),
        _ => None,
    };
    let refuse = |code: RefusedCode, message: String| {
        let out = out.clone();
        async move {
            tracing::info!(?code, %message, "connection refused");
            if let Some(text) = encode(&ServerMessage::Refused { code, message }) {
                let _ = out.send(text).await;
            }
        }
    };
    let Some(ClientMessage::Hello {
        wire_version,
        client,
        credential,
        features,
    }) = hello
    else {
        refuse(
            RefusedCode::ProtocolError,
            "The first message must be hello.".into(),
        )
        .await;
        drop(out);
        let _ = writer.await;
        return;
    };
    if shared.shutdown.is_cancelled() {
        refuse(
            RefusedCode::Unavailable,
            "The server is shutting down.".into(),
        )
        .await;
        let _ = writer.await;
        return;
    }
    if !shared.descriptor.wire_versions.contains(&wire_version) {
        refuse(
            RefusedCode::WireVersion,
            format!(
                "This server speaks wire versions {:?}, not {wire_version}.",
                shared.descriptor.wire_versions
            ),
        )
        .await;
        drop(out);
        let _ = writer.await;
        return;
    }
    let grant = match shared
        .auth
        .authenticate(&peer, credential.as_ref(), now_ms())
    {
        Ok(grant) => grant,
        Err(refusal) => {
            refuse(refusal.code, refusal.message).await;
            drop(out);
            let _ = writer.await;
            return;
        }
    };
    let mesh_peer = match &peer.transport {
        crate::listener::Transport::Mesh { controller_id } => Some(controller_id.as_str()),
        _ => None,
    };
    let internal = mesh_peer.is_some() && crate::gateway::replica::internal_peer_client(&client.name);
    let label = format!("{} {} on {}", client.name, client.version, client.device);
    let session = shared.sessions.open(&grant, label, now_ms());
    if internal {
        tracing::debug!(session_id = %session.id, method = ?grant.method, "session opened");
    } else {
        tracing::info!(session_id = %session.id, method = ?grant.method, "session opened");
    }
    // The client's features this server also supports (its descriptor lists
    // them), in the client's order. Kept for the connection: what is sent
    // to it is projected to what it negotiated.
    let granted = noli_wire::features::grant(features, &shared.descriptor.features);
    let projection = Projection::for_granted(&granted);
    let welcome = ServerMessage::Welcome {
        wire_version,
        server: shared.descriptor.clone(),
        session: SessionGrant {
            session_id: session.id.clone(),
            method: grant.method,
            scopes: grant.scopes.clone(),
            expires_ms: grant.expires_ms,
        },
        limits: shared.limits.clone(),
        features: granted,
    };
    let Some(text) = encode(&welcome) else {
        drop(out);
        let _ = writer.await;
        return;
    };
    if out.send(text).await.is_err() {
        return;
    }
    if let Some(peer) = mesh_peer && let Ok(replica) = shared.runtime.gateway.replica() {
        replica.peer_dialed(peer);
    }
    // Held for the connection's life: what it presented at admission and when
    // it closed describe the controller in the owner's device list (noli#325).
    let _presence = mesh_peer.map(|peer| {
        shared.runtime.reconcile_mesh_presence();
        shared.runtime.mesh_presence.connected(peer, (!internal).then_some(&client))
    });

    // -- Session
    let all = session.revoked.child_token();
    let _connection_owner = all.clone().drop_guard();
    let Ok(forge_session) = shared.runtime.forge_logins.open_session(&all) else { return; };
    let caller = Caller {
        session_id: session.id.clone(),
        scopes: grant.scopes.clone(),
        mesh_peer: match &peer.transport {
            crate::listener::Transport::Mesh { controller_id } => Some(controller_id.clone()),
            _ => None,
        },
        lifetime: Some(all.clone()),
        forge_controller: Some(forge_session.controller()),
    };
    let registry = Arc::new(Registry::default());
    let ping_every = Duration::from_millis(shared.limits.ping_interval_ms);
    let mut heard = tokio::time::Instant::now();
    let mut ping = tokio::time::interval_at(heard + ping_every, ping_every);
    let mut nonce: u64 = 0;
    let expiry = async {
        match grant.expires_ms {
            Some(at) => {
                let wait = u64::try_from(at.saturating_sub(now_ms())).unwrap_or(0);
                tokio::time::sleep(Duration::from_millis(wait)).await;
            }
            None => std::future::pending().await,
        }
    };
    tokio::pin!(expiry);
    let close = loop {
        let silence = tokio::time::sleep_until(heard + idle);
        tokio::select! {
            () = shared.shutdown.cancelled() => {
                break (CloseReason::ShuttingDown, "The server is shutting down.");
            }
            () = session.revoked.cancelled() => {
                break (CloseReason::SessionRevoked, "This session was revoked.");
            }
            () = &mut expiry => break (CloseReason::SessionExpired, "This session has expired."),
            () = silence => break (CloseReason::IdleTimeout, "Nothing was heard from the client."),
            _ = ping.tick() => {
                nonce += 1;
                if let Some(text) = encode(&ServerMessage::Ping { nonce }) && out.send(text).await.is_err() {
                    break (CloseReason::IdleTimeout, "");
                }
            }
            frame = source.next() => {
                heard = tokio::time::Instant::now();
                let text = match frame {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        // The client went away: nothing more to say.
                        all.cancel();
                        drop(out);
                        let _ = writer.await;
                        if internal {
                            tracing::debug!(session_id = %session.id, "connection closed by the client");
                        } else {
                            tracing::info!(session_id = %session.id, "connection closed by the client");
                        }
                        return;
                    }
                    Some(Ok(Message::Binary(_))) => {
                        break (CloseReason::ProtocolError, "Binary frames are not part of the protocol.");
                    }
                };
                let message = match noli_wire::decode::<ClientMessage>(&text) {
                    Ok(message) => message,
                    Err(_) => {
                        // Deserialization errors can quote offending values,
                        // including malformed terminal input. Never log them.
                        tracing::info!("undecodable message");
                        break (CloseReason::ProtocolError, "A message could not be decoded.");
                    }
                };
                if let Err(reason) = handle(&shared, &caller, projection, &registry, &all, &out, message).await {
                    break (CloseReason::ProtocolError, reason);
                }
            }
        }
    };
    if internal {
        tracing::debug!(session_id = %session.id, reason = ?close.0, "closing connection");
    } else {
        tracing::info!(session_id = %session.id, reason = ?close.0, "closing connection");
    }
    all.cancel();
    if let Some(text) = encode(&ServerMessage::Closing {
        reason: close.0,
        message: close.1.into(),
    }) {
        let _ = out.send(text).await;
    }
    drop(out);
    let _ = writer.await;
}

/// Handles one client message; `Err` is a protocol error.
async fn handle(
    shared: &Arc<Shared>,
    caller: &Caller,
    projection: Projection,
    registry: &Arc<Registry>,
    all: &CancellationToken,
    out: &mpsc::Sender<String>,
    message: ClientMessage,
) -> Result<(), &'static str> {
    match message {
        ClientMessage::Hello { .. } => return Err("hello was already received."),
        ClientMessage::Ping { nonce } => {
            if let Some(text) = encode(&ServerMessage::Pong { nonce }) {
                let _ = out.send(text).await;
            }
        }
        ClientMessage::Pong { .. } => {}
        ClientMessage::Cancel { id } => registry.cancel(id),
        ClientMessage::Credit { id, frames } => registry.credit(id, frames),
        ClientMessage::Request {
            id,
            trace_id,
            timeout_ms,
            request,
        } => {
            let (requests_open, _) = registry.counts();
            let over =
                requests_open >= usize::try_from(shared.limits.max_requests).unwrap_or(usize::MAX);
            let Some((token, cancel)) = registry.insert(id, None, all) else {
                return Err("A request id was reused while still in use.");
            };
            let shared = shared.clone();
            let caller = caller.clone();
            let registry = registry.clone();
            let out = out.clone();
            tokio::spawn(async move {
                let outcome = if over {
                    noli_wire::Outcome::Err {
                        error: error(
                            ErrorClass::Unavailable,
                            "limit.requests",
                            "Too many requests are running on this connection.",
                            trace_id.as_deref().unwrap_or(""),
                            Retry::After { ms: 500 },
                        ),
                    }
                } else {
                    requests::run(&shared, &caller, trace_id, timeout_ms, request, cancel).await
                };
                registry.remove(id, token);
                let mut outcome = outcome;
                if let noli_wire::Outcome::Ok { result } = &mut outcome {
                    projection.result(result);
                }
                if let Some(text) = encode(&ServerMessage::Result { id, outcome }) {
                    let _ = out.send(text).await;
                }
            });
        }
        ClientMessage::Open { id, stream, credit } => {
            let (_, streams_open) = registry.counts();
            let credit = Arc::new(Credit::new(credit));
            let Some((token, cancel)) = registry.insert(id, Some(credit.clone()), all) else {
                return Err("A stream id was reused while still in use.");
            };
            let refusal = if streams_open
                >= usize::try_from(shared.limits.max_streams).unwrap_or(usize::MAX)
            {
                Some(error(
                    ErrorClass::Unavailable,
                    "limit.streams",
                    "Too many streams are open on this connection.",
                    "",
                    Retry::After { ms: 500 },
                ))
            } else if !caller.scopes.contains(&stream.scope()) {
                Some(error(
                    ErrorClass::Auth,
                    "auth.scope",
                    "This session can't open that stream.",
                    "",
                    Retry::Never,
                ))
            } else {
                None
            };
            if let Some(error) = refusal {
                registry.remove(id, token);
                streams::send_end(out, id, StreamEnd::Failed { error }).await;
                return Ok(());
            }
            let ctx = StreamCtx {
                shared: shared.clone(),
                id,
                token,
                out: out.clone(),
                credit,
                cancel,
                registry: registry.clone(),
                session_id: caller.session_id.clone(),
                projection,
            };
            tokio::spawn(streams::run(ctx, stream));
        }
    }
    Ok(())
}
