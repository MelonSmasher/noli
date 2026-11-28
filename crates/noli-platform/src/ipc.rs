//! Local IPC between Noli's own processes (the server socket, the OMP bridge,
//! the Mesh helper's control and ingress connections), behind one transport
//! trait, [`LocalTransport`]:
//!
//! - Unix: a Unix domain socket at the endpoint path, mode `0600`, inside a
//!   private (`0700`) directory.
//! - Windows: a byte-mode named pipe owned by and granting only the current
//!   user, that rejects remote clients and refuses to start if the name is
//!   already taken. A client requires the pipe object's owner to be the
//!   current user's SID before it sends anything (a server's PID can be
//!   reused; the owner can't be forged), so another account can't serve it.
//!
//! # Endpoint names
//!
//! Every endpoint is named by the socket path the Unix build uses, so
//! configuration stays the same on both. On Windows a listener claims that
//! path the way a Unix socket file does: it creates a private file there
//! (refused if one exists) holding a fresh random key, 32 lowercase hex
//! digits. The pipe is `\\.\pipe\noli-<hex>-<key>`, where `<hex>` is the
//! lowercase hex SHA-256 of the path's UTF-8 bytes exactly as given (no
//! normalisation). Clients read the key from the file, which only the
//! user can read, so other accounts can't predict the name and squat it. The
//! helper processes on the other end (Mesh Core's `noli-mesh`, OMP's bridge
//! extension) follow the same contract.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncRead, AsyncWrite};

use crate::user::UserId;

/// A local endpoint, named by its Unix socket path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Endpoint {
    path: PathBuf,
}

impl Endpoint {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The socket path (Unix), and the name the pipe is derived from
    /// (Windows).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The Windows pipe name for this endpoint and its listener's `key` (see
    /// the module docs). Pure, so it can be checked on any platform.
    pub fn pipe_name(&self, key: &str) -> OsString {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(self.path.to_string_lossy().as_bytes());
        let mut name = String::from(r"\\.\pipe\noli-");
        for byte in digest {
            name.push_str(&format!("{byte:02x}"));
        }
        name.push('-');
        name.push_str(key);
        name.into()
    }

    /// The pipe name of the listener bound now: `NotFound` when no key file
    /// exists (no listener) or it is still empty (one is starting).
    #[cfg(windows)]
    fn current_pipe_name(&self) -> io::Result<OsString> {
        use std::io::Read;
        // Bounded, and identification-only should the path name a pipe.
        let mut text = String::with_capacity(33);
        crate::windows::open_options().read(true).open(&self.path)?.take(64).read_to_string(&mut text)?;
        let key = text.trim_ascii();
        if key.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{self} is not listening yet")));
        }
        if !is_key(key) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{self} has a malformed pipe key")));
        }
        Ok(self.pipe_name(key))
    }

    /// Whether something is bound at the endpoint, without connecting: the
    /// socket file exists (Unix), or the pipe its key file names exists
    /// (Windows). A cheap hint for polling; only a connection proves a live
    /// listener.
    pub fn exists(&self) -> bool {
        #[cfg(unix)]
        {
            self.path.exists()
        }
        #[cfg(windows)]
        {
            self.current_pipe_name().is_ok_and(|name| crate::windows::pipe_exists(&name))
        }
    }

    /// Whether a listener accepts connections at the endpoint now, without
    /// blocking: a nonblocking connect (Unix; one in progress counts, so a
    /// full backlog can't hold the caller up), or a pipe instance existing,
    /// free or busy (Windows). For synchronous liveness probes.
    pub fn accepting(&self) -> bool {
        #[cfg(unix)]
        {
            use nix::errno::Errno;
            use nix::fcntl::{FcntlArg, OFlag, fcntl};
            use nix::sys::socket::{AddressFamily, SockFlag, SockType, UnixAddr, connect, socket};
            use std::os::fd::AsRawFd;
            let Ok(fd) = socket(AddressFamily::Unix, SockType::Stream, SockFlag::empty(), None) else {
                return false;
            };
            let nonblocking = fcntl(&fd, FcntlArg::F_GETFL)
                .and_then(|flags| fcntl(&fd, FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK)));
            let Ok(address) = UnixAddr::new(&self.path) else { return false };
            nonblocking.is_ok()
                && matches!(connect(fd.as_raw_fd(), &address), Ok(()) | Err(Errno::EINPROGRESS | Errno::EAGAIN))
        }
        #[cfg(windows)]
        {
            self.exists()
        }
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(unix)]
        {
            write!(f, "unix:{}", self.path.display())
        }
        #[cfg(windows)]
        {
            write!(f, "pipe:{}", self.path.display())
        }
    }
}

/// Whether `key` is a pipe key: 32 lowercase hex digits.
#[cfg(windows)]
fn is_key(key: &str) -> bool {
    key.len() == 32 && key.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// A fresh random pipe key.
#[cfg(windows)]
fn new_key() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    crate::windows::random(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The process at the other end of a local connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerCredentials {
    pub user: UserId,
    pub pid: Option<u32>,
}

/// A local, same-machine stream transport.
pub trait LocalTransport {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static;
    type Listener: Send + Sync + 'static;
    type ReadHalf: AsyncRead + Unpin + Send + 'static;
    type WriteHalf: AsyncWrite + Unpin + Send + 'static;

    /// Starts listening, restricted to the current user. Fails if the
    /// endpoint is in use.
    fn bind(endpoint: &Endpoint) -> io::Result<Self::Listener>;

    /// The next connection.
    fn accept(listener: &mut Self::Listener) -> impl Future<Output = io::Result<Self::Stream>> + Send;

    /// Connects to a listener. `NotFound` or `ConnectionRefused` when
    /// nothing listens.
    fn connect(endpoint: &Endpoint) -> impl Future<Output = io::Result<Self::Stream>> + Send;

    /// Who is at the other end.
    fn peer(stream: &Self::Stream) -> io::Result<PeerCredentials>;

    /// Splits a stream into independently owned halves.
    fn split(stream: Self::Stream) -> (Self::ReadHalf, Self::WriteHalf);
}

/// The transport of this platform.
#[cfg(unix)]
pub type Native = UnixSockets;
/// The transport of this platform.
#[cfg(windows)]
pub type Native = NamedPipes;

/// A connected local stream.
pub type LocalStream = <Native as LocalTransport>::Stream;
pub type LocalReadHalf = <Native as LocalTransport>::ReadHalf;
pub type LocalWriteHalf = <Native as LocalTransport>::WriteHalf;

/// Connects to `endpoint` with the native transport.
pub async fn connect(endpoint: &Endpoint) -> io::Result<LocalStream> {
    Native::connect(endpoint).await
}

/// Who is at the other end of `stream`.
pub fn peer(stream: &LocalStream) -> io::Result<PeerCredentials> {
    Native::peer(stream)
}

/// Splits `stream` into owned halves.
pub fn split(stream: LocalStream) -> (LocalReadHalf, LocalWriteHalf) {
    Native::split(stream)
}

/// Two connected streams through a short-lived listener at `endpoint`, the
/// way `socketpair` gives them on Unix.
pub async fn pair(endpoint: &Endpoint) -> io::Result<(LocalStream, LocalStream)> {
    let mut listener = LocalListener::bind(endpoint.clone())?;
    let (client, server) = tokio::join!(connect(endpoint), listener.accept());
    Ok((client?, server?))
}

/// A listening endpoint of the native transport.
#[derive(Debug)]
pub struct LocalListener {
    inner: <Native as LocalTransport>::Listener,
    endpoint: Endpoint,
}

impl LocalListener {
    /// Listens on `endpoint`; fails if it is in use.
    pub fn bind(endpoint: Endpoint) -> io::Result<Self> {
        Ok(Self { inner: Native::bind(&endpoint)?, endpoint })
    }

    /// Listens on `endpoint`, first removing what a dead process left behind:
    /// a stale socket file (Unix) or pipe key file (Windows). The caller must
    /// hold the lock that makes it the endpoint's only owner.
    pub fn bind_replacing(endpoint: Endpoint) -> io::Result<Self> {
        match std::fs::remove_file(endpoint.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Self::bind(endpoint)
    }

    pub async fn accept(&mut self) -> io::Result<LocalStream> {
        Native::accept(&mut self.inner).await
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }
}

/// Unix domain sockets.
#[cfg(unix)]
#[derive(Debug)]
pub struct UnixSockets;

#[cfg(unix)]
impl LocalTransport for UnixSockets {
    type Stream = tokio::net::UnixStream;
    type Listener = tokio::net::UnixListener;
    type ReadHalf = tokio::net::unix::OwnedReadHalf;
    type WriteHalf = tokio::net::unix::OwnedWriteHalf;

    fn bind(endpoint: &Endpoint) -> io::Result<Self::Listener> {
        use std::os::unix::fs::PermissionsExt;
        let listener = tokio::net::UnixListener::bind(endpoint.path())?;
        std::fs::set_permissions(endpoint.path(), std::fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    async fn accept(listener: &mut Self::Listener) -> io::Result<Self::Stream> {
        listener.accept().await.map(|(stream, _)| stream)
    }

    async fn connect(endpoint: &Endpoint) -> io::Result<Self::Stream> {
        tokio::net::UnixStream::connect(endpoint.path()).await
    }

    fn peer(stream: &Self::Stream) -> io::Result<PeerCredentials> {
        let credentials = stream.peer_cred()?;
        Ok(PeerCredentials {
            user: UserId::from_uid(credentials.uid()),
            pid: credentials.pid().and_then(|pid| u32::try_from(pid).ok()),
        })
    }

    fn split(stream: Self::Stream) -> (Self::ReadHalf, Self::WriteHalf) {
        stream.into_split()
    }
}

#[cfg(windows)]
pub use self::pipes::{NamedPipes, PipeListener, PipeStream};

#[cfg(windows)]
mod pipes {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::Duration;

    use tokio::io::ReadBuf;
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer};

    use crate::windows::SecurityDescriptor;

    /// Named pipes restricted to the current user.
    #[derive(Debug)]
    pub struct NamedPipes;

    /// One end of a named pipe connection.
    ///
    /// Named pipes have no half-close. `shutdown` ends this end's writes
    /// (later writes fail with `BrokenPipe`, as after a Unix half-close), and
    /// the peer reads end of stream once this end is dropped. It never calls
    /// `DisconnectNamedPipe`, which would discard data the peer hasn't read.
    #[derive(Debug)]
    pub struct PipeStream {
        pipe: Pipe,
        write_shut: bool,
    }

    #[derive(Debug)]
    enum Pipe {
        Client(NamedPipeClient),
        Server(NamedPipeServer),
    }

    impl PipeStream {
        fn new(pipe: Pipe) -> Self {
            PipeStream { pipe, write_shut: false }
        }

        fn raw(&self) -> RawHandle {
            match &self.pipe {
                Pipe::Client(pipe) => pipe.as_raw_handle(),
                Pipe::Server(pipe) => pipe.as_raw_handle(),
            }
        }

        fn writable(&self) -> io::Result<()> {
            if self.write_shut {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the pipe was shut down for writing"));
            }
            Ok(())
        }
    }

    impl AsyncRead for PipeStream {
        fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            match &mut self.get_mut().pipe {
                Pipe::Client(pipe) => Pin::new(pipe).poll_read(cx, buf),
                Pipe::Server(pipe) => Pin::new(pipe).poll_read(cx, buf),
            }
        }
    }

    impl AsyncWrite for PipeStream {
        fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            this.writable()?;
            match &mut this.pipe {
                Pipe::Client(pipe) => Pin::new(pipe).poll_write(cx, buf),
                Pipe::Server(pipe) => Pin::new(pipe).poll_write(cx, buf),
            }
        }

        fn poll_write_vectored(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            bufs: &[io::IoSlice<'_>],
        ) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            this.writable()?;
            match &mut this.pipe {
                Pipe::Client(pipe) => Pin::new(pipe).poll_write_vectored(cx, bufs),
                Pipe::Server(pipe) => Pin::new(pipe).poll_write_vectored(cx, bufs),
            }
        }

        fn is_write_vectored(&self) -> bool {
            match &self.pipe {
                Pipe::Client(pipe) => pipe.is_write_vectored(),
                Pipe::Server(pipe) => pipe.is_write_vectored(),
            }
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            match &mut self.get_mut().pipe {
                Pipe::Client(pipe) => Pin::new(pipe).poll_flush(cx),
                Pipe::Server(pipe) => Pin::new(pipe).poll_flush(cx),
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            let flushed = match &mut this.pipe {
                Pipe::Client(pipe) => Pin::new(pipe).poll_flush(cx),
                Pipe::Server(pipe) => Pin::new(pipe).poll_flush(cx),
            };
            if flushed.is_ready() {
                this.write_shut = true;
            }
            flushed
        }
    }

    /// A pipe name with the next instance waiting for a client, and the key
    /// file that publishes the name.
    #[derive(Debug)]
    pub struct PipeListener {
        name: OsString,
        descriptor: SecurityDescriptor,
        next: NamedPipeServer,
        key_file: PathBuf,
        key: String,
    }

    impl Drop for PipeListener {
        /// Removes the key file, unless a replacement listener has already
        /// published its own key there.
        fn drop(&mut self) {
            let _ = remove_key_file(&self.key_file, &self.key, || {});
        }
    }

    /// Deletes the key file at `path` if it holds `key`, comparing and
    /// deleting through one handle: a replacement listener that removes
    /// this file and publishes its own in between (`between`, for tests)
    /// keeps its file. A path-based delete after the read would remove it.
    pub(super) fn remove_key_file(path: &Path, key: &str, between: impl FnOnce()) -> io::Result<bool> {
        use std::io::Read;
        use std::os::windows::fs::OpenOptionsExt;
        const DELETE: u32 = 0x0001_0000;
        const GENERIC_READ: u32 = 0x8000_0000;
        // FILE_FLAG_OPEN_REPARSE_POINT: the file itself, never a link's target.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let file = crate::windows::open_options()
            .access_mode(GENERIC_READ | DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let mut text = String::with_capacity(key.len() + 1);
        (&file).take(key.len() as u64 + 1).read_to_string(&mut text)?;
        between();
        if text.trim_ascii() != key {
            return Ok(false);
        }
        crate::windows::delete_by_handle(file.as_raw_handle())?;
        Ok(true)
    }

    /// How long a client waits for a busy listener to offer its next instance.
    const BUSY_WAIT: Duration = Duration::from_secs(2);

    /// Opens the client end of pipe `name` and requires that the pipe object
    /// is owned by the current user's SID. Unlike the server's PID, which
    /// can be reused, the owner of an existing pipe can't be changed to
    /// another account's SID.
    pub(super) async fn open_verified(name: &OsStr, what: impl fmt::Display) -> io::Result<PipeStream> {
        let deadline = tokio::time::Instant::now() + BUSY_WAIT;
        let client = loop {
            match ClientOptions::new().open(name) {
                Ok(client) => break client,
                Err(error)
                    if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_PIPE_BUSY as i32)
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => return Err(error),
            }
        };
        let stream = PipeStream::new(Pipe::Client(client));
        let owner = crate::windows::handle_owner(stream.raw())?;
        if owner != crate::windows::current_user_sid()? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{what} is served by another user (pipe owner {owner})"),
            ));
        }
        Ok(stream)
    }

    impl LocalTransport for NamedPipes {
        type Stream = PipeStream;
        type Listener = PipeListener;
        type ReadHalf = tokio::io::ReadHalf<PipeStream>;
        type WriteHalf = tokio::io::WriteHalf<PipeStream>;

        fn bind(endpoint: &Endpoint) -> io::Result<Self::Listener> {
            use std::io::Write;
            let key = new_key()?;
            let name = endpoint.pipe_name(&key);
            let descriptor = SecurityDescriptor::kernel_owner_only()?;
            // The key file claims the endpoint like a Unix socket file: one
            // that exists means it is in use (bind_replacing removes a stale
            // one). Clients read it as empty until the pipe exists.
            let mut file = crate::fs::PrivateOpenOptions::new()
                .write(true)
                .create_new(true)
                .open(endpoint.path())
                .map_err(|error| {
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        io::Error::new(io::ErrorKind::AddrInUse, format!("{endpoint} is in use"))
                    } else {
                        error
                    }
                })?;
            let published = crate::windows::create_pipe_instance(&name, &descriptor, true)
                .and_then(|next| file.write_all(key.as_bytes()).and_then(|()| file.sync_all()).map(|()| next));
            drop(file);
            match published {
                Ok(next) => Ok(PipeListener { name, descriptor, next, key_file: endpoint.path().to_owned(), key }),
                Err(error) => {
                    let _ = std::fs::remove_file(endpoint.path());
                    Err(error)
                }
            }
        }

        async fn accept(listener: &mut Self::Listener) -> io::Result<Self::Stream> {
            let connected = listener.next.connect().await;
            // Offer the next instance before handing this one out, so clients
            // never find the name missing.
            let next = crate::windows::create_pipe_instance(&listener.name, &listener.descriptor, false)?;
            let current = std::mem::replace(&mut listener.next, next);
            connected?;
            Ok(PipeStream::new(Pipe::Server(current)))
        }

        async fn connect(endpoint: &Endpoint) -> io::Result<Self::Stream> {
            open_verified(&endpoint.current_pipe_name()?, endpoint).await
        }

        /// The client's user and PID on the server side; on the client side
        /// the pipe owner (the server's user, as `connect` verified) and the
        /// server's PID, which is informational only.
        fn peer(stream: &Self::Stream) -> io::Result<PeerCredentials> {
            match stream.pipe {
                Pipe::Server(_) => {
                    let pid = crate::windows::pipe_peer_pid(stream.raw(), true)?;
                    Ok(PeerCredentials { user: UserId::of_process(pid)?, pid: Some(pid) })
                }
                Pipe::Client(_) => {
                    let pid = crate::windows::pipe_peer_pid(stream.raw(), false)?;
                    Ok(PeerCredentials { user: UserId::from_sid(crate::windows::handle_owner(stream.raw())?), pid: Some(pid) })
                }
            }
        }

        fn split(stream: Self::Stream) -> (Self::ReadHalf, Self::WriteHalf) {
            tokio::io::split(stream)
        }
    }

    /// The DACL grants on a pipe instance, for tests.
    #[cfg(test)]
    pub(super) fn grants(stream: &PipeStream) -> io::Result<crate::windows::Grants> {
        crate::windows::handle_grants(stream.raw())
    }

    /// The pipe object's owner, for tests.
    #[cfg(test)]
    pub(super) fn owner(stream: &PipeStream) -> io::Result<String> {
        crate::windows::handle_owner(stream.raw())
    }

    /// The impersonation level the client granted, read on the server end
    /// after it has read the client's data. For tests.
    #[cfg(test)]
    pub(super) fn client_impersonation_level(server: &PipeStream) -> io::Result<i32> {
        crate::windows::client_impersonation_level(server.raw())
    }

    /// The listener's pipe name, for tests.
    #[cfg(test)]
    pub(super) fn listener_name(listener: &super::LocalListener) -> OsString {
        listener.inner.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn endpoint(dir: &tempfile::TempDir) -> Endpoint {
        Endpoint::new(dir.path().join("test.sock"))
    }

    #[test]
    fn pipe_names_are_stable_distinct_and_bounded() {
        // Contract vectors for the other implementations of the derivation
        // (SHA-256 of the UTF-8 path, from `shasum -a 256`, then the key).
        const KEY: &str = "0123456789abcdef0123456789abcdef";
        let first = Endpoint::new("/run/noli/mesh.sock");
        assert_eq!(
            first.pipe_name(KEY),
            r"\\.\pipe\noli-c6a80d7a67c301c35f98375c0e769d2175b9ac1ddc0f502550b01f59673277dc-0123456789abcdef0123456789abcdef"
        );
        assert_eq!(
            Endpoint::new(r"C:\Users\noli\AppData\Local\Noli\server\mesh.sock").pipe_name(KEY),
            r"\\.\pipe\noli-aa491d7e7cb33185c7ba27c4cf846df3fb832b441e526ad9d052d223b3483248-0123456789abcdef0123456789abcdef"
        );
        assert_eq!(first.pipe_name(KEY), Endpoint::new("/run/noli/mesh.sock").pipe_name(KEY));
        assert_ne!(first.pipe_name(KEY), Endpoint::new("/run/noli/server.sock").pipe_name(KEY));
        assert_ne!(first.pipe_name(KEY), first.pipe_name("fedcba9876543210fedcba9876543210"));
        let name = Endpoint::new("x".repeat(4096)).pipe_name(KEY);
        assert_eq!(name.len(), r"\\.\pipe\noli-".len() + 64 + 1 + 32);
    }

    #[tokio::test]
    async fn a_listener_echoes_and_identifies_the_current_user() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir);
        let mut listener = LocalListener::bind(endpoint.clone()).unwrap();
        let server = tokio::spawn(async move {
            let mut stream = listener.accept().await.unwrap();
            let credentials = peer(&stream).unwrap();
            let mut buf = [0u8; 5];
            stream.read_exact(&mut buf).await.unwrap();
            stream.write_all(&buf).await.unwrap();
            // Shutting down never discards what the client hasn't read yet,
            // and ends this end's writes.
            stream.shutdown().await.unwrap();
            assert_eq!(stream.write_all(b"late").await.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
            credentials
        });
        let mut client = connect(&endpoint).await.unwrap();
        // Ask while the server end is still connected.
        let server_seen_by_client = peer(&client).unwrap();
        client.write_all(b"hello").await.unwrap();
        let mut echoed = Vec::new();
        client.read_to_end(&mut echoed).await.unwrap();
        assert_eq!(echoed, b"hello");
        let client_seen_by_server = server.await.unwrap();
        assert_eq!(client_seen_by_server.user, UserId::current().unwrap());
        assert_eq!(client_seen_by_server.pid, Some(std::process::id()));
        assert_eq!(server_seen_by_client.user, UserId::current().unwrap());
    }

    #[tokio::test]
    async fn a_listener_serves_several_clients_with_split_halves() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir);
        let mut listener = LocalListener::bind(endpoint.clone()).unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let stream = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let (mut reader, mut writer) = split(stream);
                    tokio::io::copy(&mut reader, &mut writer).await.unwrap();
                });
            }
        });
        for index in 0..3u8 {
            let stream = connect(&endpoint).await.unwrap();
            let (mut reader, mut writer) = split(stream);
            writer.write_all(&[index; 4]).await.unwrap();
            let mut buf = [0u8; 4];
            reader.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf, [index; 4]);
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn an_endpoint_in_use_cannot_be_bound_twice() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir);
        let _first = LocalListener::bind(endpoint.clone()).unwrap();
        assert!(LocalListener::bind(endpoint.clone()).is_err(), "a second listener must not share or squat the name");
    }

    #[tokio::test]
    async fn connecting_without_a_listener_fails() {
        let dir = tempfile::tempdir().unwrap();
        let error = connect(&endpoint(&dir)).await.unwrap_err();
        assert!(matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused), "{error:?}");
    }

    #[tokio::test]
    async fn a_dropped_listener_frees_the_endpoint_for_its_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir);
        drop(LocalListener::bind(endpoint.clone()).unwrap());
        let mut replacement = LocalListener::bind_replacing(endpoint.clone()).unwrap();
        let accepted = tokio::spawn(async move { replacement.accept().await.map(|_| ()) });
        connect(&endpoint).await.unwrap();
        accepted.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn exists_reports_a_bound_endpoint_without_consuming_it() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir);
        assert!(!endpoint.exists());
        let mut listener = LocalListener::bind(endpoint.clone()).unwrap();
        assert!(endpoint.exists());
        assert!(endpoint.exists(), "checking leaves the listener's instance free");
        let accepted = tokio::spawn(async move { listener.accept().await.map(|_| ()) });
        connect(&endpoint).await.unwrap();
        accepted.await.unwrap().unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_socket_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir);
        let _listener = LocalListener::bind(endpoint.clone()).unwrap();
        assert_eq!(std::fs::metadata(endpoint.path()).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn the_pipe_grants_only_the_current_user() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir);
        let mut listener = LocalListener::bind(endpoint.clone()).unwrap();
        let accepted = tokio::spawn(async move { listener.accept().await.unwrap() });
        let client = connect(&endpoint).await.unwrap();
        let server = accepted.await.unwrap();
        let grants = pipes::grants(&server).unwrap();
        assert!(!grants.null_dacl && !grants.opaque);
        assert_eq!(grants.allowed, vec![crate::windows::current_user_sid().unwrap().to_owned()]);
        assert!(grants.owner_only().unwrap());
        // Owned by the user's SID even when the token's default owner is
        // Administrators (an elevated token).
        assert_eq!(pipes::owner(&client).unwrap(), crate::windows::current_user_sid().unwrap());
        assert_eq!(peer(&client).unwrap().user, UserId::current().unwrap());
    }

    /// A pipe owned by another SID is refused before anything is sent, even
    /// when its server process would pass a PID check. The control never
    /// skips: a token that may own objects as Administrators (SYSTEM, or an
    /// elevated administrator) creates its own pipe owned by `O:BA`. A
    /// standard user can't (`ERROR_INVALID_OWNER`) but then isn't SYSTEM, so
    /// LSA's pipe, which every Windows machine has, open to clients and owned
    /// by Administrators or SYSTEM, is the control instead.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_pipe_owned_by_another_sid_is_refused() {
        use windows_sys::Win32::Foundation::ERROR_INVALID_OWNER;
        let user = crate::windows::current_user_sid().unwrap();
        let mut key = [0u8; 16];
        crate::windows::random(&mut key).unwrap();
        let ours = format!(r"\\.\pipe\noli-test-{}", key.iter().map(|byte| format!("{byte:02x}")).collect::<String>());
        let administrators = crate::windows::SecurityDescriptor::from_sddl(&format!("O:BAD:P(A;;GA;;;{user})")).unwrap();
        let (name, label, _server) = match crate::windows::create_pipe_instance(std::ffi::OsStr::new(&ours), &administrators, true) {
            Ok(server) => (ours.as_str(), "a pipe owned by Administrators", Some(server)),
            Err(error) if error.raw_os_error() == Some(ERROR_INVALID_OWNER as i32) => {
                assert_ne!(user, "S-1-5-18", "SYSTEM may own objects as Administrators");
                (r"\\.\pipe\lsass", "the LSA pipe", None)
            }
            Err(error) => panic!("creating a pipe owned by Administrators: {error}"),
        };
        let error = pipes::open_verified(std::ffi::OsStr::new(name), label).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{label}: {error}");
        assert!(error.to_string().contains("served by another user"), "{label}: {error}");
    }

    /// Pipe names carry a fresh random key published in a private file, so
    /// another account can neither predict nor squat them.
    #[cfg(windows)]
    #[tokio::test]
    async fn pipe_names_are_unpredictable_and_fresh_per_listener() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir);
        // A squatter on the keyless name doesn't block a listener.
        let keyless = endpoint.pipe_name("");
        let descriptor = crate::windows::SecurityDescriptor::kernel_owner_only().unwrap();
        let _squatter = crate::windows::create_pipe_instance(&keyless, &descriptor, true).unwrap();
        let first = LocalListener::bind(endpoint.clone()).unwrap();
        let key = std::fs::read_to_string(endpoint.path()).unwrap();
        assert!(is_key(&key), "{key}");
        assert!(crate::fs::is_private(endpoint.path()).unwrap());
        let first_name = pipes::listener_name(&first);
        assert_eq!(first_name, endpoint.pipe_name(&key));
        assert!(LocalListener::bind(endpoint.clone()).is_err(), "the key file claims the endpoint");
        drop(first);
        assert!(!endpoint.path().exists(), "the listener removes its key file");
        // A squatter on the previous name doesn't block the next listener,
        // which picks a new one.
        let _old = crate::windows::create_pipe_instance(&first_name, &descriptor, true).unwrap();
        let mut second = LocalListener::bind(endpoint.clone()).unwrap();
        assert_ne!(pipes::listener_name(&second), first_name);
        let accepted = tokio::spawn(async move { second.accept().await.map(|_| ()) });
        connect(&endpoint).await.unwrap();
        accepted.await.unwrap().unwrap();
        // A stale key file is in use until replaced, as a stale socket is.
        std::fs::write(endpoint.path(), "0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(LocalListener::bind(endpoint.clone()).unwrap_err().kind(), io::ErrorKind::AddrInUse);
        assert_eq!(connect(&endpoint).await.unwrap_err().kind(), io::ErrorKind::NotFound);
        LocalListener::bind_replacing(endpoint.clone()).unwrap();
    }

    /// A pipe path opened through the private file API only lets the server
    /// identify this process, never impersonate it.
    #[cfg(windows)]
    #[tokio::test]
    async fn files_opened_on_a_pipe_only_identify_the_client() {
        use std::io::Write;
        use windows_sys::Win32::Security::SecurityIdentification;
        let dir = tempfile::tempdir().unwrap();
        let mut listener = LocalListener::bind(endpoint(&dir)).unwrap();
        let name = pipes::listener_name(&listener);
        let accepted = tokio::spawn(async move { listener.accept().await.unwrap() });
        let mut file = crate::fs::PrivateOpenOptions::new().read(true).write(true).open(std::path::Path::new(&name)).unwrap();
        file.write_all(b"x").unwrap();
        let mut server = accepted.await.unwrap();
        let mut byte = [0u8; 1];
        server.read_exact(&mut byte).await.unwrap();
        assert_eq!(pipes::client_impersonation_level(&server).unwrap(), SecurityIdentification);
    }

    /// A listener going away leaves a replacement's key file alone, even
    /// when the replacement publishes it between the old listener's read
    /// and its delete.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_dropped_listener_never_removes_its_replacements_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir);
        let old = LocalListener::bind(endpoint.clone()).unwrap();
        let old_key = std::fs::read_to_string(endpoint.path()).unwrap();
        let mut replacement = None;
        let _ = pipes::remove_key_file(endpoint.path(), &old_key, || {
            replacement = Some(LocalListener::bind_replacing(endpoint.clone()).unwrap());
        });
        let mut replacement = replacement.unwrap();
        let new_key = std::fs::read_to_string(endpoint.path()).expect("the replacement's key file survives");
        assert_ne!(new_key, old_key);
        drop(old);
        assert_eq!(std::fs::read_to_string(endpoint.path()).unwrap(), new_key, "the old listener's drop leaves it too");
        let accepted = tokio::spawn(async move { replacement.accept().await.map(|_| ()) });
        connect(&endpoint).await.unwrap();
        accepted.await.unwrap().unwrap();
    }
}
