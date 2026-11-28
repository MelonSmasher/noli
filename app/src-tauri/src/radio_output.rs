//! Diagnose a stalled Linux media start without loading FFI or waiting on a
//! subprocess. This is a one-shot failure probe, never an idle polling loop.
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};

pub async fn unavailable() -> bool {
    #[cfg(target_os = "linux")]
    {
        let server = std::env::var("PULSE_SERVER").ok();
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        // A configured remote/unknown transport is not evidence of failed output.
        tokio::time::timeout(std::time::Duration::from_secs(2), pulse_unavailable(server.as_deref(), runtime.as_deref())).await.unwrap_or(true)
    }
    #[cfg(not(target_os = "linux"))]
    { false }
}

#[cfg(target_os = "linux")]
async fn pulse_unavailable(server: Option<&str>, runtime: Option<&Path>) -> bool {
    if let Some(server) = server {
        let mut attempted = false;
        for address in server.split_whitespace() {
            let path = address.strip_prefix("unix:").or_else(|| address.starts_with('/').then_some(address));
            let Some(path) = path.filter(|path| path.starts_with('/')) else { return false; };
            attempted = true;
            if tokio::net::UnixStream::connect(path).await.is_ok() { return false; }
        }
        attempted
    } else if let Some(runtime) = runtime {
        tokio::net::UnixStream::connect(runtime.join("pulse/native")).await.is_err()
    } else { false }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_output_connection_is_detected_and_retry_observes_a_new_server() {
        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("audio.sock");
        let server = format!("unix:{}", socket.display());
        assert!(pulse_unavailable(Some(&server), None).await);
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        assert!(!pulse_unavailable(Some(&server), None).await);
        drop(listener);
        assert!(pulse_unavailable(Some(&server), None).await);
    }

    #[tokio::test]
    async fn default_pulse_socket_is_checked_without_guessing_other_transports() {
        let root = tempfile::tempdir().unwrap();
        assert!(pulse_unavailable(None, Some(root.path())).await);
        assert!(!pulse_unavailable(Some("tcp:audio.example"), Some(root.path())).await);
        assert!(!pulse_unavailable(None, None).await);
    }
}
