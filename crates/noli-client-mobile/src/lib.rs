//! Noli's mobile native facade (noli#24).
//!
//! The phone is a controller only. It reaches paired Noli servers through
//! the app-owned Mesh Core node: Rust calls the core's C ABI `noli_mesh_dial`
//! for each connection and runs the transport-neutral `noli-client` core
//! (framing, request correlation, mutation classification, revisions,
//! receipts, credit, reconnects) over the descriptor, the same code desktop
//! runs. Swift and Kotlin get a small UniFFI API ([`NoliClient`]); they
//! supply the node handle and the paired-server list, never bytes.
//!
//! - [`mesh`]: the C ABI and the descriptor [`noli_client::Transport`].
//! - [`hub`]: paired machines, calls, streams and per-consumer outboxes.
//! - [`js`]: the lossless JSON dialect (64-bit integers as strings).
//! - [`schema`]: the mobile schema root and its codec.
//! - `ffi`: the exported UniFFI object.

uniffi::setup_scaffolding!();

mod ffi;
pub mod hub;
pub mod js;
pub mod mesh;
pub mod schema;
#[cfg(test)]
mod test_core;

pub use ffi::{ClientConfig, NoliClient, NoliClientError, PairedServer};
