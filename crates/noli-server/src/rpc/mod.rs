//! Boundary D: the HTTP descriptor and the RPC WebSocket (`noli-wire`),
//! served on any [`Listener`]. Everything that encodes or decodes wire
//! messages lives under this module.

mod connection;
mod requests;
pub(crate) mod sessions;
mod streams;
mod terminal_stream;
#[cfg(test)]
mod hub_profile;

use std::sync::Arc;

use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, State};
use axum::response::IntoResponse;
use axum::routing::get;
use noli_core::Core;
use noli_wire::{DESCRIPTOR_PATH, Limits, ServerDescriptor, WS_PATH};
use tokio_util::sync::CancellationToken;

use crate::auth::Authenticator;
use crate::hub::Hub;
use crate::listener::{Axum, Listener, PeerIdentity};
use crate::runtime::Runtime;

pub use requests::JOURNAL_RETENTION_DAYS;
pub(crate) use requests::{Caller, Inflight, finish_interrupted, maintain};
pub(crate) use sessions::Sessions;

/// What every connection shares.
#[derive(Debug)]
pub(crate) struct Shared {
    pub runtime: Arc<Runtime>,
    pub core: Arc<Core>,
    pub hub: Arc<Hub>,
    pub auth: Authenticator,
    pub sessions: Arc<Sessions>,
    pub inflight: Arc<Inflight>,
    pub descriptor: ServerDescriptor,
    pub limits: Limits,
    /// Cancelled when the server begins shutting down.
    pub shutdown: CancellationToken,
}

fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route(DESCRIPTOR_PATH, get(descriptor))
        .route(WS_PATH, get(websocket))
        .with_state(shared)
}

async fn descriptor(State(shared): State<Arc<Shared>>) -> impl IntoResponse {
    axum::Json(shared.descriptor.clone())
}

async fn websocket(
    State(shared): State<Arc<Shared>>,
    ConnectInfo(peer): ConnectInfo<PeerIdentity>,
    upgrade: WebSocketUpgrade,
) -> impl IntoResponse {
    let max = usize::try_from(shared.limits.max_message_bytes).unwrap_or(usize::MAX);
    upgrade
        .max_message_size(max)
        .max_frame_size(max)
        .on_upgrade(move |socket| connection::run(shared, peer, socket))
}

/// Serves `listener` until `shared.shutdown` is cancelled and every
/// connection has said `closing`.
pub(crate) async fn serve<L: Listener>(listener: L, shared: Arc<Shared>) -> std::io::Result<()> {
    let shutdown = shared.shutdown.clone();
    let app = router(shared).into_make_service_with_connect_info::<PeerIdentity>();
    axum::serve(Axum(listener), app)
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
