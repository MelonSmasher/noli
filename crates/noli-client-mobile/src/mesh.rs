//! The part of the Mesh Core mobile C ABI (`noli_mesh.h`, noli-mesh-core#2,
//! #3) the client uses, and the [`Transport`] over it.
//!
//! The host (Swift/Kotlin) opens the node with `noli_mesh_open` (with its
//! platform key protector) and hands the opaque handle to
//! [`crate::NoliClient`]. The facade never opens, closes or resets the node:
//! it calls only `noli_mesh_abi_version`, `noli_mesh_wait_ready` and
//! `noli_mesh_dial`, and Rust calls `noli_mesh_dial` itself for every
//! connection attempt. Swift and Kotlin are never in the data path, and no Go
//! pointer crosses the boundary.
//!
//! The required ABI is declared once, in `MOBILE_C_ABI` next to this
//! crate's manifest: [`ABI_VERSION`] reads it at compile time, the client
//! refuses a linked core with another version at runtime, and the release
//! provenance records it as `mobile_c_abi`.
//!
//! Descriptor contract:
//! - On success the core returns an owned `AF_UNIX`/`SOCK_STREAM` descriptor,
//!   close-on-exec, `SO_NOSIGPIPE` on Darwin, in blocking mode. The core makes
//!   a socket pair and bridges its end to the authenticated tunnel.
//! - Ownership moves to Rust at once ([`OwnedFd`]). The client switches it to
//!   non-blocking, wraps it as a `tokio::net::UnixStream`, and closes it
//!   exactly once when the connection ends or is shut down; the core then
//!   closes the tunnel.
//! - When the core ends the tunnel (revoke, forget, offline, reset, close),
//!   the client reads EOF and the supervised connection reconnects or fails.
//!   A server that refuses the phone (revoked there) makes the next dial
//!   return `NOLI_MESH_E_DENIED`: the machine stops in `failed` with
//!   `mesh.denied` and is not redialled by itself.
//! - Before each attempt the transport waits (bounded) with
//!   `noli_mesh_wait_ready` for the paired server to be in the node's network
//!   map: right after a cold start the node is online before its peers are.
//! - `noli_mesh_wait_ready` and `noli_mesh_dial` block (up to about 10 s).
//!   They run on Tokio's blocking pool, never on a reactor worker or the
//!   host's UI/JS thread. A connection shut down during a dial drops the
//!   descriptor when the dial returns.
//! - The core links exactly once per app process (one Go runtime): never next
//!   to libtailscale, TailscaleKit or a gomobile library.

// The C ABI is the one place this crate uses `unsafe`.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char};
#[cfg(unix)]
use std::os::fd::{FromRawFd, OwnedFd};

use async_trait::async_trait;
use noli_client::transport::StageFn;
use noli_client::{ByteStream, ConnectError, ConnectRetry, ConnectStage, Transport};

/// The Mesh Core `mobile_c_abi` version this crate is written against
/// (`NOLI_MESH_ABI_VERSION`), from `MOBILE_C_ABI`.
pub const ABI_VERSION: u32 = parse_abi(include_str!("../MOBILE_C_ABI"));

/// A positive decimal on the file's first line; anything else fails the build.
const fn parse_abi(text: &str) -> u32 {
    let bytes = text.as_bytes();
    let mut value: u32 = 0;
    let mut index = 0;
    while index < bytes.len() && bytes[index] != b'\n' {
        let digit = bytes[index];
        assert!(digit.is_ascii_digit(), "MOBILE_C_ABI must hold one decimal ABI version");
        value = value * 10 + (digit - b'0') as u32;
        index += 1;
    }
    assert!(value > 0 && index > 0 && index + 1 >= bytes.len(), "MOBILE_C_ABI must hold one decimal ABI version");
    value
}

/// Room for the core's NUL-terminated error message.
const ERROR_LEN: usize = 256;
/// How long one connection attempt waits for its server to come into view.
pub const READY_TIMEOUT_MS: u32 = 10_000;

unsafe extern "C" {
    fn noli_mesh_abi_version() -> u32;
    fn noli_mesh_wait_ready(
        handle: u64,
        instance_id: *const c_char,
        timeout_ms: u32,
        err: *mut c_char,
        err_len: usize,
    ) -> i32;
    fn noli_mesh_dial(
        handle: u64,
        instance_id: *const c_char,
        out_fd: *mut i32,
        err: *mut c_char,
        err_len: usize,
    ) -> i32;
}

/// The linked core's ABI version.
pub fn linked_abi_version() -> u32 {
    // SAFETY: takes no arguments and only returns a constant.
    unsafe { noli_mesh_abi_version() }
}

/// A failed core call, with its (negative) `NOLI_MESH_E_*` status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreError {
    pub status: i32,
    pub message: String,
}

impl CoreError {
    /// The connection error the supervisor acts on. Conditions that can pass
    /// on their own are retried on the backoff ladder; a stopped node waits
    /// for the app's wake (`ConnectRetry::Wake`); a missing grant, a refusal,
    /// a closed handle or an unsupported request stop in `failed` until the
    /// user's `reconnect` or a new server list, and no wake redials them.
    pub fn connect_error(&self) -> ConnectError {
        use ConnectRetry::{Backoff, Reconnect, Wake};
        let (code, retry) = match self.status {
            -1 => ("mesh.invalid_argument", Reconnect),
            -2 => ("mesh.handle", Reconnect),
            -3 => ("mesh.busy", Backoff),
            // The node isn't running: suspended while the app is in the
            // background, or turned off. Only the app changes that (resume on
            // foreground, enable), and it then wakes the machines waiting, so
            // this waits for that wakeup instead of retrying on a timer.
            -4 => ("mesh.offline", Wake),
            -5 => ("mesh.not_paired", Reconnect),
            // Unreachable, offline, stopping, changed key or timed out; as on
            // desktop, retry.
            -6 => ("mesh.unavailable", Backoff),
            -7 => ("mesh.unsupported", Reconnect),
            -8 => ("mesh.storage", Reconnect),
            -9 => ("mesh.internal", Backoff),
            // The platform key is locked (device locked) or the keystore
            // failed; the core says to retry after unlock or later.
            -10 => ("mesh.key_locked", Backoff),
            -11 => ("mesh.key_unavailable", Backoff),
            // Stored state failed validation, or a reset is unfinished: the
            // host must act (discard state, retry the reset) first.
            -12 => ("mesh.state_unreadable", Reconnect),
            -13 => ("mesh.reset_incomplete", Reconnect),
            // The server itself refused this phone: it was revoked there.
            // Redialling cannot help, so the machine stays `failed` and the
            // app offers pairing again. A new pairing relists the server (or
            // the host calls `reconnect`), which starts a fresh connection.
            -14 => ("mesh.denied", Reconnect),
            _ => ("mesh.protocol", Reconnect),
        };
        let reason = if self.message.is_empty() {
            format!("Mesh Core call failed ({}).", self.status)
        } else {
            self.message.clone()
        };
        ConnectError::with(code, reason, retry)
    }

    fn invalid_instance() -> Self {
        Self { status: -1, message: "The server instance id contains a NUL byte.".into() }
    }

    /// The error for `status`, with the message the core wrote into `err`.
    fn from_call(status: i32, err: &mut [c_char; ERROR_LEN]) -> Self {
        // Bound the read even if the core forgot the terminator.
        err[ERROR_LEN - 1] = 0;
        // SAFETY: `err` is NUL-terminated within its length.
        let message = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
        Self { status, message }
    }
}

/// Waits up to `timeout_ms` until the paired server `instance_id` is in the
/// node's network map. A hint, not a reachability proof: the dial still
/// authenticates. Blocks; call only from a blocking-pool thread.
pub fn wait_ready(handle: u64, instance_id: &str, timeout_ms: u32) -> Result<(), CoreError> {
    let instance = CString::new(instance_id).map_err(|_| CoreError::invalid_instance())?;
    let mut err = [0 as c_char; ERROR_LEN];
    // SAFETY: `instance` is NUL-terminated and outlives the call; `err` is
    // valid for writes of `err.len()` bytes.
    let status = unsafe { noli_mesh_wait_ready(handle, instance.as_ptr(), timeout_ms, err.as_mut_ptr(), err.len()) };
    if status == 0 { Ok(()) } else { Err(CoreError::from_call(status, &mut err)) }
}

/// Opens one authenticated byte stream to the paired server `instance_id`.
/// Blocks; call only from a blocking-pool thread. Unix only: Mesh Core hands
/// out a socket descriptor, and the mobile targets are iOS and Android.
#[cfg(unix)]
pub fn dial(handle: u64, instance_id: &str) -> Result<OwnedFd, CoreError> {
    let instance = CString::new(instance_id).map_err(|_| CoreError::invalid_instance())?;
    let mut fd: i32 = -1;
    let mut err = [0 as c_char; ERROR_LEN];
    // SAFETY: `instance` is NUL-terminated and outlives the call; `fd` and
    // `err` are valid for writes of their sizes, and `err.len()` bounds what
    // the core writes.
    let status = unsafe {
        noli_mesh_dial(handle, instance.as_ptr(), &mut fd, err.as_mut_ptr(), err.len())
    };
    if status == 0 && fd >= 0 {
        // SAFETY: on success the core transfers sole ownership of a fresh
        // descriptor to the caller.
        return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
    }
    if fd >= 0 {
        // The contract says `-1` on failure. Never leak a descriptor the core
        // handed out anyway: take it and close it.
        // SAFETY: as above, a descriptor returned to us is ours to close.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    }
    if status == 0 {
        return Err(CoreError { status: -9, message: "Mesh Core reported success without a descriptor.".into() });
    }
    Err(CoreError::from_call(status, &mut err))
}

/// A paired server reached through Mesh Core descriptors of node `handle`.
/// Each [`Transport::connect`] is one fresh dial, as on desktop.
#[derive(Debug)]
pub struct MeshTransport {
    handle: u64,
    instance_id: String,
}

impl MeshTransport {
    pub fn new(handle: u64, instance_id: String) -> Self {
        Self { handle, instance_id }
    }
}

#[async_trait]
impl Transport for MeshTransport {
    fn describe(&self) -> String {
        format!("paired mesh server {}", self.instance_id)
    }

    async fn prepare(&self, stage: StageFn<'_>) -> Result<(), ConnectError> {
        stage(ConnectStage::Mesh);
        let (handle, instance_id) = (self.handle, self.instance_id.clone());
        tokio::task::spawn_blocking(move || wait_ready(handle, &instance_id, READY_TIMEOUT_MS))
            .await
            .map_err(|error| ConnectError::transient("mesh.internal", error.to_string()))?
            .map_err(|error| error.connect_error())
    }

    #[cfg(unix)]
    async fn connect(&self) -> Result<Box<dyn ByteStream>, ConnectError> {
        let (handle, instance_id) = (self.handle, self.instance_id.clone());
        // A cancelled connect leaves this task running to completion; the
        // descriptor it returns is then dropped (closed) with the result.
        let fd = tokio::task::spawn_blocking(move || dial(handle, &instance_id))
            .await
            .map_err(|error| ConnectError::transient("mesh.internal", error.to_string()))?
            .map_err(|error| error.connect_error())?;
        let stream = std::os::unix::net::UnixStream::from(fd);
        stream
            .set_nonblocking(true)
            .map_err(|error| ConnectError::transient("mesh.internal", error.to_string()))?;
        let stream = tokio::net::UnixStream::from_std(stream)
            .map_err(|error| ConnectError::transient("mesh.internal", error.to_string()))?;
        Ok(Box::new(stream))
    }

    /// The mobile facade targets iOS and Android; a Windows workspace build
    /// compiles it but never dials.
    #[cfg(windows)]
    async fn connect(&self) -> Result<Box<dyn ByteStream>, ConnectError> {
        Err(ConnectError::fatal("mesh.unsupported_platform", "The mobile mesh transport runs only on iOS and Android."))
    }

    // The connection owns and closes its descriptors; the node belongs to
    // the host and outlives any one server.
    async fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_declared_abi_is_the_one_in_mobile_c_abi() {
        assert_eq!(ABI_VERSION.to_string(), include_str!("../MOBILE_C_ABI").trim());
        assert_eq!(parse_abi("12\n"), 12);
        assert_eq!(parse_abi("3"), 3);
    }

    /// Every `NOLI_MESH_E_*` code of `noli_mesh.h` ABI 4 has its own error,
    /// and only conditions that pass without the host or the app acting are retried on a timer.
    /// A stopped node (`-4`, suspended in the background) waits for the app's wakeup.
    #[test]
    fn every_core_status_maps_to_a_distinct_error() {
        let retried = [-3, -6, -9, -10, -11];
        let woken = [-4];
        let mut codes = std::collections::BTreeSet::new();
        for status in -14..=-1 {
            let error = CoreError { status, message: String::new() }.connect_error();
            assert!(codes.insert(error.code.clone()), "{status} shares {}", error.code);
            let expected = if retried.contains(&status) {
                ConnectRetry::Backoff
            } else if woken.contains(&status) {
                ConnectRetry::Wake
            } else {
                ConnectRetry::Reconnect
            };
            assert_eq!(error.retry, expected, "{status} ({})", error.code);
            assert!(error.reason.contains(&status.to_string()), "{}", error.reason);
        }
        let unknown = CoreError { status: -15, message: "new".into() }.connect_error();
        assert_eq!((unknown.code.as_str(), unknown.retry, unknown.reason.as_str()), ("mesh.protocol", ConnectRetry::Reconnect, "new"));
    }

    /// A server's refusal is terminal and named; an offline server stays a
    /// retried `mesh.unavailable` (noli-mobile#35).
    #[test]
    fn a_refusal_is_terminal_and_an_offline_server_is_retried() {
        let denied = CoreError { status: -14, message: "refused".into() }.connect_error();
        assert_eq!((denied.code.as_str(), denied.retry, denied.reason.as_str()), ("mesh.denied", ConnectRetry::Reconnect, "refused"));
        let offline = CoreError { status: -6, message: "offline".into() }.connect_error();
        assert_eq!((offline.code.as_str(), offline.retry), ("mesh.unavailable", ConnectRetry::Backoff));
    }
}
