//! Local and mesh ingress remain distinct trust boundaries. The mesh helper
//! authenticates TLS application keys before delivering a bounded identity
//! preface on its private socket; that connection never inherits local UID trust.

use std::path::Path;

use noli_platform::ipc::{Endpoint, LocalListener, LocalStream};
use noli_platform::user::UserId;
use tokio::io::{AsyncRead, AsyncWrite};

/// What the transport knows about the other end of a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    pub transport: Transport,
    /// The peer process's OS user, when the transport can tell (a local
    /// socket or pipe can; TCP can't).
    pub user: Option<UserId>,
    /// For logs, e.g. `local pid 4242 uid 501`.
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    /// The server's own local socket (a named pipe on Windows), reached by a
    /// local process.
    UnixSocket,
    /// An approved application key asserted by the same-user mesh helper.
    Mesh { controller_id: String },
}

/// A source of connections.
pub trait Listener: Send + 'static {
    type Io: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    /// The next connection. Errors are per connection (a peer that went
    /// away mid-accept); the caller logs them and keeps accepting.
    fn accept(&mut self) -> impl Future<Output = std::io::Result<(Self::Io, PeerIdentity)>> + Send;

    /// For logs.
    fn describe(&self) -> String;
}

/// `$NOLI_SERVER_DIR/server.sock`, private to this user: a mode 0600 Unix
/// socket, or on Windows the current-user named pipe named by that path.
#[derive(Debug)]
pub struct UnixSocketListener {
    inner: LocalListener,
}

impl UnixSocketListener {
    /// Binds `path`, replacing a stale socket file. The caller holds the
    /// single-instance lock, so nothing else is serving it.
    pub fn bind(path: &Path) -> std::io::Result<Self> {
        Ok(Self { inner: LocalListener::bind_replacing(Endpoint::new(path))? })
    }

    pub fn path(&self) -> &Path {
        self.inner.endpoint().path()
    }
}

impl Listener for UnixSocketListener {
    type Io = LocalStream;

    async fn accept(&mut self) -> std::io::Result<(Self::Io, PeerIdentity)> {
        let stream = self.inner.accept().await?;
        let peer = noli_platform::ipc::peer(&stream)?;
        let description = match peer.pid {
            Some(pid) => format!("local pid {pid} {}", peer.user),
            None => format!("local {}", peer.user),
        };
        Ok((
            stream,
            PeerIdentity {
                transport: Transport::UnixSocket,
                user: Some(peer.user),
                description,
            },
        ))
    }

    fn describe(&self) -> String {
        self.inner.endpoint().to_string()
    }
}

/// Adapts a [`Listener`] to axum's accept loop, keeping the identity as
/// the connection's address.
#[derive(Debug)]
pub(crate) struct Axum<L>(pub L);

impl<L: Listener> axum::serve::Listener for Axum<L> {
    type Io = L::Io;
    type Addr = PeerIdentity;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok(accepted) => return accepted,
                Err(e) => {
                    tracing::debug!(error = %e, "connection could not be accepted");
                    // Out of descriptors and similar: don't spin.
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(PeerIdentity {
            transport: Transport::UnixSocket,
            user: None,
            description: self.0.describe(),
        })
    }
}

impl<L> axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, Axum<L>>>
    for PeerIdentity
where
    L: Listener,
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, Axum<L>>) -> Self {
        stream.remote_addr().clone()
    }
}
