//! Deterministic loopback servers shared by `noli-gateway` integration tests.
//!
//! [`mock_upstream::MockUpstream`] scripts provider HTTP, SSE and WebSocket
//! replies with faults and records connection lifetime.
//! [`auth_client::MockNative`] supplies a synthetic credential boundary for
//! lifecycle/mesh tests; it does not emulate official-client or OAuth wire behavior.
//! All upstream servers bind `127.0.0.1:0` and never touch an external network.
//!
//! Recorded traffic can hold credentials. Nothing here logs it, and every
//! `Debug` impl prints only names and lengths.
//!
//! Import with `mod support;`. A test target that uses only part of this API
//! marks that `mod` item `#[allow(dead_code)]`.

pub mod account_settings;
pub mod auth_client;
pub mod mock_upstream;

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Upper bound for every harness wait, so a broken test fails instead of hanging.
pub const WAIT: Duration = Duration::from_secs(5);

/// Accept-order index of a TCP connection on one [`LoopbackServer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConnectionId(pub usize);

/// Lifetime of one accepted TCP connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Connection {
    /// Accept-order index.
    pub id: ConnectionId,
    /// Client address; always loopback.
    pub peer: SocketAddr,
    /// When the server accepted the socket.
    pub opened_at: Instant,
    /// When the server released the socket; `None` while it is still open.
    pub closed_at: Option<Instant>,
}

/// Polls `probe` after every state change until it yields a value or [`WAIT`]
/// elapses.
async fn wait_until<T>(changed: &Notify, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + WAIT;
    loop {
        let mut notified = pin!(changed.notified());
        // Register before probing so a change between the two is not missed.
        notified.as_mut().enable();
        if let Some(value) = probe() {
            return Some(value);
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            return None;
        }
    }
}

#[derive(Default)]
struct Tracker {
    connections: Mutex<Vec<Connection>>,
    changed: Notify,
}

impl Tracker {
    fn open(&self, peer: SocketAddr) -> ConnectionId {
        let id = {
            let mut connections = self.connections.lock();
            let id = ConnectionId(connections.len());
            connections.push(Connection {
                id,
                peer,
                opened_at: Instant::now(),
                closed_at: None,
            });
            id
        };
        self.changed.notify_waiters();
        id
    }

    fn close(&self, id: ConnectionId) {
        if let Some(connection) = self.connections.lock().get_mut(id.0) {
            connection.closed_at.get_or_insert_with(Instant::now);
        }
        self.changed.notify_waiters();
    }
}

/// Accepted socket that records its close instant when the server drops it.
struct TrackedStream {
    inner: TcpStream,
    id: ConnectionId,
    tracker: Arc<Tracker>,
}

impl Drop for TrackedStream {
    fn drop(&mut self) {
        self.tracker.close(self.id);
    }
}

impl AsyncRead for TrackedStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for TrackedStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

struct TrackingListener {
    inner: TcpListener,
    tracker: Arc<Tracker>,
}

impl Listener for TrackingListener {
    type Io = TrackedStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((inner, peer)) => {
                    let id = self.tracker.open(peer);
                    let stream = TrackedStream {
                        inner,
                        id,
                        tracker: Arc::clone(&self.tracker),
                    };
                    return (stream, peer);
                }
                // Transient accept errors (for example EMFILE) are retried, as axum does.
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }
}

/// Per-request extension naming the connection a request arrived on.
#[derive(Clone, Copy)]
struct ConnectionInfo(ConnectionId);

impl Connected<IncomingStream<'_, TrackingListener>> for ConnectionInfo {
    fn connect_info(stream: IncomingStream<'_, TrackingListener>) -> Self {
        Self(stream.io().id)
    }
}

/// An axum server on `127.0.0.1:<ephemeral>` with per-connection lifetimes.
///
/// Dropping it cancels the shutdown token: scripted waits end, the listener
/// closes and connection tasks wind down on their own. [`Self::shutdown`] does
/// the same and also waits until every task and socket is gone.
pub struct LoopbackServer {
    addr: SocketAddr,
    tracker: Arc<Tracker>,
    shutdown: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl LoopbackServer {
    /// Binds `127.0.0.1:0` and serves the router `build` makes for the bound
    /// address. Handlers that wait must also observe `shutdown`.
    async fn start(shutdown: CancellationToken, build: impl FnOnce(SocketAddr) -> Router) -> Self {
        let inner = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind 127.0.0.1:0");
        let addr = inner.local_addr().expect("loopback listener address");
        let tracker = Arc::new(Tracker::default());
        let listener = TrackingListener {
            inner,
            tracker: Arc::clone(&tracker),
        };
        let app = build(addr).into_make_service_with_connect_info::<ConnectionInfo>();
        let serve =
            axum::serve(listener, app).with_graceful_shutdown(shutdown.clone().cancelled_owned());
        let task = tokio::spawn(async move {
            // axum documents this future as never failing; it resolves after
            // shutdown once every connection task has finished.
            let _ = serve.await;
        });
        Self {
            addr,
            tracker,
            shutdown,
            task: Mutex::new(Some(task)),
        }
    }

    /// Bound loopback address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://` URL for `path` (which starts with `/` and may carry a query).
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// `ws://` URL for `path`.
    pub fn ws_url(&self, path: &str) -> String {
        format!("ws://{}{path}", self.addr)
    }

    /// Every connection accepted so far, in accept order.
    pub fn connections(&self) -> Vec<Connection> {
        self.tracker.connections.lock().clone()
    }

    /// Number of accepted connections the server still holds.
    pub fn open_connections(&self) -> usize {
        self.tracker
            .connections
            .lock()
            .iter()
            .filter(|connection| connection.closed_at.is_none())
            .count()
    }

    /// Waits until the server has released connection `id` and returns when.
    ///
    /// # Panics
    /// If the connection is still open after [`WAIT`].
    pub async fn wait_connection_closed(&self, id: ConnectionId) -> Instant {
        wait_until(&self.tracker.changed, || {
            self.tracker
                .connections
                .lock()
                .get(id.0)
                .and_then(|connection| connection.closed_at)
        })
        .await
        .unwrap_or_else(|| panic!("connection {id:?} still open after {WAIT:?}"))
    }

    /// Stops accepting, ends scripted waits, and waits for the serve task and
    /// every connection (including upgraded WebSockets) to finish.
    ///
    /// # Panics
    /// If anything is still running after [`WAIT`].
    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        let task = self.task.lock().take();
        if let Some(task) = task {
            tokio::time::timeout(WAIT, task)
                .await
                .unwrap_or_else(|_| panic!("loopback server still serving after {WAIT:?}"))
                .expect("loopback server task");
        }
        let drained = wait_until(&self.tracker.changed, || {
            (self.open_connections() == 0).then_some(())
        })
        .await;
        assert!(
            drained.is_some(),
            "{} connections still open after shutdown",
            self.open_connections()
        );
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl std::fmt::Debug for LoopbackServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopbackServer")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}
