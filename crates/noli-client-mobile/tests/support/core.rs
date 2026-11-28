//! Plays Mesh Core behind its C ABI (`noli_mesh.h`, the version in
//! `MOBILE_C_ABI`) for these tests.
//!
//! `noli_mesh_dial` does what the core does after a granted CONNECT: it makes
//! a socket pair, connects to the server's mesh ingress with the paired
//! application preface, bridges its end of the pair to that connection on two
//! threads, and returns the other end (blocking mode, close-on-exec) with
//! ownership. Revoking closes live bridges, so the client reads EOF, and
//! refuses further dials with `NOLI_MESH_E_DENIED`, as the core does when the
//! server answers 403; a server taken offline closes them too and answers
//! `NOLI_MESH_E_UNAVAILABLE`. The server, its ingress authentication and
//! every protocol byte are real.

#![allow(unsafe_code, dead_code)]

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char};
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

struct Node {
    ingress: PathBuf,
    controller_id: String,
    paired: HashSet<String>,
    revoked: HashSet<String>,
    offline: HashSet<String>,
    slow: HashMap<String, Duration>,
    dials: usize,
    ready_checks: usize,
    bridges: Vec<(String, UnixStream, UnixStream)>,
    live: Arc<AtomicUsize>,
    /// While set, bytes from servers wait in the core instead of reaching
    /// the client: a request is delivered and runs, its result doesn't.
    held: Arc<AtomicBool>,
}

static NODES: LazyLock<Mutex<HashMap<u64, Node>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn nodes() -> std::sync::MutexGuard<'static, HashMap<u64, Node>> {
    NODES.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A node `handle` whose outgoing grants are `paired`, reaching every
/// server through `ingress`.
pub fn register(handle: u64, ingress: PathBuf, paired: &[&str]) {
    nodes().insert(
        handle,
        Node {
            ingress,
            controller_id: format!("{handle:064x}"),
            paired: paired.iter().map(|id| (*id).to_owned()).collect(),
            revoked: HashSet::new(),
            offline: HashSet::new(),
            slow: HashMap::new(),
            dials: 0,
            ready_checks: 0,
            bridges: Vec::new(),
            live: Arc::new(AtomicUsize::new(0)),
            held: Arc::new(AtomicBool::new(false)),
        },
    );
}

/// Dials to `instance` block for `delay` before connecting.
pub fn slow(handle: u64, instance: &str, delay: Duration) {
    if let Some(node) = nodes().get_mut(&handle) {
        node.slow.insert(instance.to_owned(), delay);
    }
}

fn close_bridges(node: &mut Node, instance: &str) {
    for (_, host_side, server_side) in node.bridges.iter().filter(|(id, _, _)| id == instance) {
        let _ = host_side.shutdown(Shutdown::Both);
        let _ = server_side.shutdown(Shutdown::Both);
    }
    node.bridges.retain(|(id, _, _)| id != instance);
}

/// The server revoked this controller: live tunnels close, dials are denied.
pub fn revoke(handle: u64, instance: &str) {
    if let Some(node) = nodes().get_mut(&handle) {
        node.revoked.insert(instance.to_owned());
        close_bridges(node, instance);
    }
}

/// The phone paired with the server again: dials are accepted.
pub fn restore(handle: u64, instance: &str) {
    if let Some(node) = nodes().get_mut(&handle) {
        node.revoked.remove(instance);
    }
}

/// The server goes offline (`true`: live tunnels close, the node waits for
/// it and dials fail as unreachable) or comes back (`false`).
pub fn offline(handle: u64, instance: &str, gone: bool) {
    if let Some(node) = nodes().get_mut(&handle) {
        if gone {
            node.offline.insert(instance.to_owned());
            close_bridges(node, instance);
        } else {
            node.offline.remove(instance);
        }
    }
}

/// Holds (`true`) or releases every server-to-client byte on this node's
/// tunnels, old and new.
pub fn hold(handle: u64, on: bool) {
    if let Some(node) = nodes().get(&handle) {
        node.held.store(on, Ordering::SeqCst);
    }
}

pub fn dials(handle: u64) -> usize {
    nodes().get(&handle).map_or(0, |node| node.dials)
}

pub fn ready_checks(handle: u64) -> usize {
    nodes().get(&handle).map_or(0, |node| node.ready_checks)
}

/// Tunnels whose bridge threads are still running.
pub fn live_tunnels(handle: u64) -> usize {
    nodes().get(&handle).map_or(0, |node| node.live.load(Ordering::SeqCst))
}

fn fail(err: *mut c_char, err_len: usize, status: i32, message: &str) -> i32 {
    if !err.is_null() && err_len > 0 {
        let bytes = message.as_bytes();
        let n = bytes.len().min(err_len - 1);
        // SAFETY: the caller provides `err_len` writable bytes at `err`.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), err, n);
            *err.add(n) = 0;
        }
    }
    status
}

fn pump(mut from: UnixStream, mut to: UnixStream, held: Option<Arc<AtomicBool>>) {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                while held.as_ref().is_some_and(|held| held.load(Ordering::SeqCst)) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if to.write_all(&buffer[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

/// The ABI version the stand-in reports; tests change it to check refusal.
static ABI: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(noli_client_mobile::mesh::ABI_VERSION);

/// Reports `version` from `noli_mesh_abi_version` until set back.
pub fn report_abi(version: u32) {
    ABI.store(version, Ordering::SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn noli_mesh_abi_version() -> u32 {
    ABI.load(Ordering::SeqCst)
}

/// Ready unless offline, not paired, or the handle is unknown. A revoked
/// phone is ready: readiness reads the network map, and the server's node is
/// still in it; only the dial learns of the refusal.
#[unsafe(no_mangle)]
extern "C" fn noli_mesh_wait_ready(
    handle: u64,
    instance_id: *const c_char,
    _timeout_ms: u32,
    err: *mut c_char,
    err_len: usize,
) -> i32 {
    if instance_id.is_null() {
        return fail(err, err_len, -1, "invalid argument");
    }
    // SAFETY: the caller passes a NUL-terminated string.
    let instance = unsafe { CStr::from_ptr(instance_id) }.to_string_lossy().into_owned();
    let mut nodes = nodes();
    let Some(node) = nodes.get_mut(&handle) else {
        return fail(err, err_len, -2, "unknown or closed handle");
    };
    node.ready_checks += 1;
    if !node.paired.contains(&instance) {
        return fail(err, err_len, -5, "outgoing paired server required");
    }
    if node.offline.contains(&instance) {
        return fail(err, err_len, -6, "paired server is not reachable yet");
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn noli_mesh_dial(
    handle: u64,
    instance_id: *const c_char,
    out_fd: *mut i32,
    err: *mut c_char,
    err_len: usize,
) -> i32 {
    if out_fd.is_null() || instance_id.is_null() {
        return fail(err, err_len, -1, "invalid argument");
    }
    // SAFETY: valid pointer checked above.
    unsafe { *out_fd = -1 };
    // SAFETY: the caller passes a NUL-terminated string.
    let instance = unsafe { CStr::from_ptr(instance_id) }.to_string_lossy().into_owned();
    let (ingress, controller, delay, live, held) = {
        let mut nodes = nodes();
        let Some(node) = nodes.get_mut(&handle) else {
            return fail(err, err_len, -2, "unknown or closed handle");
        };
        node.dials += 1;
        if !node.paired.contains(&instance) {
            return fail(err, err_len, -5, "outgoing paired server required");
        }
        if node.offline.contains(&instance) {
            return fail(err, err_len, -6, "peer did not open the RPC connection or is offline");
        }
        if node.revoked.contains(&instance) {
            return fail(err, err_len, -14, "the paired server refused this device; pair with it again");
        }
        let delay = node.slow.get(&instance).copied();
        (node.ingress.clone(), node.controller_id.clone(), delay, Arc::clone(&node.live), Arc::clone(&node.held))
    };
    if let Some(delay) = delay {
        std::thread::sleep(delay);
    }
    let Ok((host_end, core_end)) = UnixStream::pair() else {
        return fail(err, err_len, -9, "socketpair failed");
    };
    let Ok(mut upstream) = UnixStream::connect(&ingress) else {
        return fail(err, err_len, -6, "peer is offline");
    };
    if upstream.write_all(format!("{{\"version\":1,\"controller_id\":\"{controller}\"}}\n").as_bytes()).is_err() {
        return fail(err, err_len, -6, "peer closed the tunnel");
    }
    let clones = (core_end.try_clone(), upstream.try_clone(), core_end.try_clone(), upstream.try_clone());
    let (Ok(core_read), Ok(upstream_write), Ok(core_keep), Ok(upstream_keep)) = clones else {
        return fail(err, err_len, -9, "descriptor clone failed");
    };
    if let Some(node) = nodes().get_mut(&handle) {
        node.bridges.push((instance, core_keep, upstream_keep));
    }
    live.fetch_add(1, Ordering::SeqCst);
    let done = Arc::new(AtomicUsize::new(0));
    for (from, to, held) in [(core_read, upstream_write, None), (upstream, core_end, Some(held))] {
        let (live, done) = (Arc::clone(&live), Arc::clone(&done));
        std::thread::spawn(move || {
            pump(from, to, held);
            if done.fetch_add(1, Ordering::SeqCst) == 1 {
                live.fetch_sub(1, Ordering::SeqCst);
            }
        });
    }
    // SAFETY: valid pointer checked above; ownership of the descriptor moves
    // to the caller.
    unsafe { *out_fd = host_end.into_raw_fd() };
    0
}
