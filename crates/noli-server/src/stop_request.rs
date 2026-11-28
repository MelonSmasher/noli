//! `noli-server stop` on Windows. A server started detached
//! (`DETACHED_PROCESS`) has no console, so no console event can reach it,
//! and Windows has no SIGTERM. It listens on a private local endpoint
//! instead, `server-stop.sock` in the server directory: a named pipe owned by
//! and granting only this user, whose name only the key file publishes (see
//! `noli_platform::ipc`). A client that sends [`REQUEST`] there asks the
//! server to shut down gracefully, as SIGTERM does on Unix.

use std::io;
use std::time::Duration;

use noli_platform::ipc::{Endpoint, LocalListener};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::paths::ServerPaths;

/// What a client sends to ask for a stop.
const REQUEST: &[u8] = b"stop\n";
/// How long a connected client has to send it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

fn endpoint(paths: &ServerPaths) -> Endpoint {
    Endpoint::new(paths.dir.join("server-stop.sock"))
}

/// The server's end. Bind it while holding the instance lock: it replaces
/// the key file a server that died left behind.
#[derive(Debug)]
pub struct StopListener(LocalListener);

impl StopListener {
    pub fn bind(paths: &ServerPaths) -> io::Result<Self> {
        LocalListener::bind_replacing(endpoint(paths)).map(Self)
    }

    /// Resolves when this user asks the server to stop. Connections that
    /// don't send the request in time are dropped; only this user can
    /// connect at all.
    pub async fn requested(mut self) {
        loop {
            let Ok(mut stream) = self.0.accept().await else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let mut request = [0u8; REQUEST.len()];
            let read = tokio::time::timeout(REQUEST_TIMEOUT, stream.read_exact(&mut request)).await;
            if matches!(read, Ok(Ok(_))) && request == REQUEST {
                let _ = stream.write_all(b"ok\n").await;
                return;
            }
        }
    }
}

/// Asks the server at `paths` to stop and waits, at most `within`, for it
/// to accept the request (not for it to finish stopping). `NotFound` while
/// no server listens; `TimedOut` when one connects but doesn't answer.
pub async fn request(paths: &ServerPaths, within: Duration) -> io::Result<()> {
    let exchange = async {
        let mut stream = noli_platform::ipc::connect(&endpoint(paths)).await?;
        stream.write_all(REQUEST).await?;
        stream.flush().await?;
        let mut reply = [0u8; 3];
        stream.read_exact(&mut reply).await?;
        if &reply != b"ok\n" {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the server didn't accept the stop request"));
        }
        Ok(())
    };
    tokio::time::timeout(within, exchange)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the server didn't answer the stop request in time"))?
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_stop_request_resolves_the_listener_and_junk_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        assert_eq!(request(&paths, Duration::from_secs(5)).await.unwrap_err().kind(), io::ErrorKind::NotFound);
        let listener = StopListener::bind(&paths).unwrap();
        let mut stopped = tokio::spawn(listener.requested());
        let mut junk = noli_platform::ipc::connect(&endpoint(&paths)).await.unwrap();
        junk.write_all(b"halt\n").await.unwrap();
        drop(junk);
        assert!(tokio::time::timeout(Duration::from_millis(300), &mut stopped).await.is_err(), "junk must not stop the server");
        request(&paths, Duration::from_secs(5)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), stopped).await.unwrap().unwrap();
    }

    /// A listener that accepts and never answers can't hold `stop` past
    /// its deadline.
    #[tokio::test]
    async fn a_silent_listener_times_the_request_out() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        let mut listener = LocalListener::bind_replacing(endpoint(&paths)).unwrap();
        let held = tokio::spawn(async move {
            let stream = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
            drop(stream);
        });
        let started = std::time::Instant::now();
        let error = request(&paths, Duration::from_millis(500)).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        assert!(started.elapsed() < Duration::from_secs(5));
        held.abort();
    }
}
