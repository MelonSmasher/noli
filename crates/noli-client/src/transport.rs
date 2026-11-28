//! How a connection reaches a server: any [`Transport`] yields byte streams
//! that HTTP and the WebSocket run over. The transport-neutral client core
//! needs only this trait. On desktop (feature `desktop`) this device uses
//! `LocalSocket` and explicitly paired servers use an authenticated
//! `MeshTunnel` through the mesh helper; mobile supplies its own transport.

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::state::ConnectStage;

#[cfg(feature = "desktop")]
mod local;
#[cfg(feature = "desktop")]
mod mesh;

#[cfg(feature = "desktop")]
pub use local::LocalSocket;
#[cfg(feature = "desktop")]
pub use mesh::MeshTunnel;

/// A byte stream to the server.
pub trait ByteStream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> ByteStream for T {}

/// Why a transport couldn't reach the server.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{reason}")]
pub struct ConnectError {
    /// Stable, e.g. `server_unreachable`, `auth_failed`, `no_bundle`,
    /// `mesh.unavailable`, `mesh.rejected`.
    pub code: String,
    pub reason: String,
    /// What may make trying again help.
    pub retry: ConnectRetry,
}

/// When a supervised connection tries again after a [`ConnectError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectRetry {
    /// It may pass on its own (an unreachable or restarting server): retry
    /// on the backoff ladder.
    Backoff,
    /// Only this device changing something ends it (on mobile, a stopped
    /// mesh node): wait with no timer for
    /// [`ServerConnection::wake`](crate::ServerConnection::wake) or
    /// [`ServerConnection::reconnect`](crate::ServerConnection::reconnect).
    Wake,
    /// Retrying can't help until the user acts (credentials, a changed key,
    /// an incompatible server, a revoked or denied session): wait for an
    /// explicit `reconnect` only. Automatic wakes never redial it.
    Reconnect,
}

impl ConnectError {
    pub fn transient(code: &str, reason: impl Into<String>) -> Self {
        Self::with(code, reason, ConnectRetry::Backoff)
    }

    /// Ends only when this device changes something; see [`ConnectRetry::Wake`].
    pub fn until_woken(code: &str, reason: impl Into<String>) -> Self {
        Self::with(code, reason, ConnectRetry::Wake)
    }

    pub fn fatal(code: &str, reason: impl Into<String>) -> Self {
        Self::with(code, reason, ConnectRetry::Reconnect)
    }

    pub fn with(code: &str, reason: impl Into<String>, retry: ConnectRetry) -> Self {
        Self {
            code: code.into(),
            reason: reason.into(),
            retry,
        }
    }
}

/// Reports what [`Transport::prepare`] is doing.
pub type StageFn<'a> = &'a (dyn Fn(ConnectStage) + Send + Sync);

#[async_trait]
pub trait Transport: Send + Sync + std::fmt::Debug {
    /// For display and logs, e.g. `this device` or `paired mesh server`.
    fn describe(&self) -> String;

    /// Makes the server reachable, starting an app-owned local server when
    /// necessary. Called before every connection attempt.
    async fn prepare(&self, stage: StageFn<'_>) -> Result<(), ConnectError>;

    /// One new byte stream to the server.
    async fn connect(&self) -> Result<Box<dyn ByteStream>, ConnectError>;

    /// Stops resources owned by this transport; independent servers survive.
    async fn shutdown(&self);
}
