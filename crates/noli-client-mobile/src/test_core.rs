//! The Mesh Core symbols for this crate's unit tests, which link without the
//! core. They answer like a node that is offline. Integration tests define
//! their own (tests/support/core.rs) that bridge to a real server.

#![allow(unsafe_code)]

use std::ffi::c_char;

#[unsafe(no_mangle)]
extern "C" fn noli_mesh_abi_version() -> u32 {
    crate::mesh::ABI_VERSION
}

/// Always `-4` (STATE): the node is not online.
#[unsafe(no_mangle)]
extern "C" fn noli_mesh_wait_ready(
    _handle: u64,
    _instance_id: *const c_char,
    _timeout_ms: u32,
    _err: *mut c_char,
    _err_len: usize,
) -> i32 {
    -4
}

/// Always `-4` (STATE): the node is not online.
#[unsafe(no_mangle)]
extern "C" fn noli_mesh_dial(
    _handle: u64,
    _instance_id: *const c_char,
    out_fd: *mut i32,
    _err: *mut c_char,
    _err_len: usize,
) -> i32 {
    if !out_fd.is_null() {
        // SAFETY: the caller passes a valid pointer for the result.
        unsafe { *out_fd = -1 };
    }
    -4
}
